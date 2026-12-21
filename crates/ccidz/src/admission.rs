//! A bounded worker admission check, not a scheduler or a swap-occupancy rule.
use super::*;
use std::{path::PathBuf, thread};

/// How often a job held back by resource pressure checks again.
const ADMISSION_POLL: Duration = Duration::from_secs(10);

/// Transient resource pressure, worth waiting for; configuration errors are not.
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

fn refused(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    Box::new(Refused(message.into()))
}

/// Reclaimable ZFS ARC in MiB: `size - c_min` from a `arcstats` kstat dump. The
/// kernel counts ARC as used, but the shrinker releases it under pressure down
/// to `c_min`. Missing, malformed or inverted values add nothing.
pub(crate) fn reclaimable_arc_mb(arcstats: &str) -> u64 {
    let field = |name: &str| {
        arcstats.lines().find_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next() == Some(name))
                .then(|| fields.nth(1)?.parse::<u64>().ok())
                .flatten()
        })
    };
    match (field("size"), field("c_min")) {
        (Some(size), Some(min)) if min > 0 && size > min => (size - min) / (1024 * 1024),
        _ => 0,
    }
}

/// A `/proc/meminfo` field in MiB.
fn meminfo_mb(meminfo: &str, name: &str) -> Option<u64> {
    meminfo
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next() == Some(name))
                .then(|| fields.next()?.parse::<u64>().ok())
                .flatten()
        })
        .map(|kib| kib / 1024)
}

const ARCSTATS: &str = "/proc/spl/kstat/zfs/arcstats";

fn available_mb(
    meminfo: &str,
    arcstats: &str,
    limit: Option<u64>,
    current: Option<u64>,
) -> Result<u64> {
    let available = meminfo_mb(meminfo, "MemAvailable:")
        .ok_or_else(|| failure("Cannot read MemAvailable for configured memory admission"))?
        + reclaimable_arc_mb(arcstats);
    Ok(match (limit, current) {
        (Some(limit), Some(current)) => {
            available.min(limit.saturating_sub(current) / (1024 * 1024))
        }
        _ => available,
    })
}

fn apply(env: &mut Environment, available: u64, reserve: u64, ceiling: Option<u64>) -> Result<()> {
    if available <= reserve {
        return Err(refused(format!(
            "Memory admission refused: {available} MiB available, {reserve} MiB reserve required"
        )));
    }
    let usable = available - reserve;
    let requested = value(env, "CI_MEMORY_MB")
        .map(|v| positive(&v, "CI_MEMORY_MB"))
        .transpose()?;
    let minimum = value(env, "CI_MEMORY_PER_JOB_MB")
        .map(|v| positive(&v, "CI_MEMORY_PER_JOB_MB"))
        .transpose()?;
    let bound = ceiling.map_or(usable, |ceiling| usable.min(ceiling));
    let allocation = requested.map_or(bound, |requested| requested.min(bound));
    // A job that cannot get one job's share waits; a request below one job is a
    // configuration error that the budget reports.
    if let Some(minimum) = minimum {
        if allocation < minimum && requested.is_none_or(|requested| requested >= minimum) {
            return Err(refused(format!(
                "Memory admission refused: {allocation} MiB allocatable ({usable} MiB free, {} MiB unreserved), {minimum} MiB per job required",
                ceiling.map_or_else(|| "n/a".to_owned(), |c| c.to_string())
            )));
        }
    }
    set(env, "CI_MEMORY_MB", allocation.to_string());
    event(
        json!({"event":"memory-admission", "available_mb":available, "reserve_mb":reserve, "unreserved_mb":ceiling, "allocation_mb":allocation}),
    );
    Ok(())
}

/// Memory promised to running jobs of one cgroup. Every admitted process holds
/// an exclusively locked `<pid>.job` file with its allocation in MiB for as long
/// as it lives; the kernel drops the lock when it dies, so a crashed job never
/// leaves a reservation behind. A short-lived `.gate` lock serialises the
/// check-and-reserve step so concurrent starts cannot all pass the same check.
const LEDGER_HELD_ENV: &str = "CCID_ADMISSION_HELD";
static HELD: std::sync::Mutex<Option<fs::File>> = std::sync::Mutex::new(None);

fn ledger_dir(env: &Environment) -> PathBuf {
    value(env, "CI_ADMISSION_DIR").map_or_else(
        || std::env::temp_dir().join("ccid-admission"),
        PathBuf::from,
    )
}

fn is_live(path: &Path) -> bool {
    // The holder keeps the file exclusively locked; a lock we can take is stale.
    fs::File::open(path)
        .is_ok_and(|f| matches!(f.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
}

/// Sum of the allocations whose holders are alive; stale entries are removed.
fn outstanding_mb(dir: &Path) -> io::Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != "job") {
            continue;
        }
        if is_live(&path) {
            total += fs::read_to_string(&path)
                .ok()
                .and_then(|text| text.trim().parse::<u64>().ok())
                .unwrap_or(0);
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(total)
}

/// An enclosing ccid process (or this one) already reserves memory for the job.
fn holds_reservation(env: &Environment, dir: &Path) -> bool {
    HELD.lock().is_ok_and(|held| held.is_some())
        || value(env, LEDGER_HELD_ENV).is_some_and(|pid| {
            pid.bytes().all(|b| b.is_ascii_digit()) && is_live(&dir.join(format!("{pid}.job")))
        })
}

/// Check and reserve in one step: the entry `<name>.job` stays locked while the
/// returned file lives. Without a usable ledger directory the check degrades to
/// the state-only rule (no entry) instead of failing the job.
fn reserve_in(
    env: &mut Environment,
    dir: &Path,
    name: &str,
    available: u64,
    reserve: u64,
    capacity: u64,
) -> Result<Option<fs::File>> {
    let Ok(gate) = fs::create_dir_all(dir).and_then(|()| {
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(".gate"))
    }) else {
        apply(env, available, reserve, None)?;
        return Ok(None);
    };
    gate.lock()?;
    let Ok(outstanding) = outstanding_mb(dir) else {
        apply(env, available, reserve, None)?;
        return Ok(None);
    };
    let unreserved = capacity.saturating_sub(reserve).saturating_sub(outstanding);
    apply(env, available, reserve, Some(unreserved))?;
    let path = dir.join(format!("{name}.job"));
    let allocation = value(env, "CI_MEMORY_MB").unwrap_or_default();
    let entry = fs::write(&path, allocation)
        .and_then(|()| fs::File::open(&path))
        .and_then(|file| file.lock().map(|()| file));
    drop(gate);
    match entry {
        Ok(file) => Ok(Some(file)),
        Err(error) => {
            event(json!({"event":"admission-ledger-unavailable","error":error.to_string()}));
            Ok(None)
        }
    }
}

fn admit_memory(env: &mut Environment, available: u64, reserve: u64, capacity: u64) -> Result<()> {
    let dir = ledger_dir(env);
    if holds_reservation(env, &dir) {
        return apply(env, available, reserve, None);
    }
    let id = std::process::id();
    if let Some(file) = reserve_in(env, &dir, &id.to_string(), available, reserve, capacity)? {
        if let Ok(mut held) = HELD.lock() {
            *held = Some(file);
        }
        set(env, LEDGER_HELD_ENV, id.to_string());
    }
    Ok(())
}

/// Admit a job, holding it for up to `CI_ADMISSION_WAIT_SECONDS` (default 0)
/// while I/O or memory pressure refuses it, so a busy host delays work
/// instead of failing it. The memory-pressure gate comes first and never
/// refuses; the I/O gate and the reservation share the rest of the wait.
pub fn admit(env: &mut Environment) -> Result<()> {
    let wait = value(env, "CI_ADMISSION_WAIT_SECONDS")
        .map(|v| {
            v.parse::<u64>()
                .map_err(|_| failure("CI_ADMISSION_WAIT_SECONDS must be a non-negative integer"))
        })
        .transpose()?
        .unwrap_or(0);
    let deadline = Instant::now() + Duration::from_secs(wait);
    if cida_gate_requested(env)? {
        #[cfg(target_os = "linux")]
        cida_memory_gate(env, deadline)?;
        #[cfg(not(target_os = "linux"))]
        return Err(failure(
            "Configured memory pressure admission requires Linux",
        ));
    } else if let Some(limit) = value(env, MEMORY_PSI_ENV) {
        let limit = pressure_limit_of(MEMORY_PSI_ENV, &limit)?;
        let gate = memory_gate_file(env);
        let outcome = memory_gate(limit, deadline, gate.as_deref(), &MEMORY_PACE, &mut || {
            memory_pressure(&fs::read_to_string(MEMORY_PSI).map_err(|_| {
                failure("Configured memory pressure admission requires readable Linux PSI")
            })?)
        })?;
        event(outcome.event(limit, gate.is_some()));
    }
    loop {
        match admit_once(env) {
            Err(error)
                if error.is::<Refused>()
                    && Instant::now() < deadline
                    && !INTERRUPTED.load(Ordering::SeqCst) =>
            {
                event(json!({"event":"admission-wait","reason":error.to_string()}));
                let remaining = deadline.saturating_duration_since(Instant::now());
                thread::sleep(ADMISSION_POLL.min(remaining));
            }
            outcome => return outcome,
        }
    }
}

fn admit_once(env: &mut Environment) -> Result<()> {
    if let Some(maximum) = value(env, "CI_MAX_IO_PSI_AVG10") {
        let maximum = pressure_limit(&maximum)?;
        let pressure = fs::read_to_string("/proc/pressure/io").map_err(|_| {
            failure("Configured I/O pressure admission requires readable Linux PSI")
        })?;
        let observed = io_pressure(&pressure, maximum)?;
        event(json!({"event":"io-admission","full_avg10":observed,"maximum":maximum}));
    }
    let Some(reserve) = value(env, "CI_MIN_AVAILABLE_MB") else {
        return Ok(());
    };
    let reserve = positive(&reserve, "CI_MIN_AVAILABLE_MB")?;
    #[cfg(not(target_os = "linux"))]
    {
        let _ = reserve;
        return Err(failure(
            "Configured runtime memory admission currently requires Linux",
        ));
    }
    #[cfg(target_os = "linux")]
    {
        let mount = Path::new("/sys/fs/cgroup");
        let group = fs::read_to_string("/proc/self/cgroup")?
            .lines()
            .find_map(|line| line.strip_prefix("0::"))
            .map(str::to_owned);
        let candidate = group
            .as_deref()
            .map(|path| mount.join(path.trim_start_matches('/')));
        let group = candidate
            .filter(|path| path.join("memory.max").exists())
            .unwrap_or_else(|| mount.into());
        let limit = match fs::read_to_string(group.join("memory.max")) {
            Ok(text) if text.trim() == "max" => None,
            Ok(text) => Some(text.trim().parse::<u64>()?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let current = if limit.is_some() {
            Some(
                fs::read_to_string(group.join("memory.current"))?
                    .trim()
                    .parse::<u64>()?,
            )
        } else {
            None
        };
        let meminfo = fs::read_to_string("/proc/meminfo")?;
        let available = available_mb(
            &meminfo,
            &fs::read_to_string(ARCSTATS).unwrap_or_default(),
            limit,
            current,
        )?;
        let capacity = limit
            .map(|bytes| bytes / (1024 * 1024))
            .or_else(|| meminfo_mb(&meminfo, "MemTotal:"));
        match capacity {
            Some(capacity) => admit_memory(env, available, reserve, capacity),
            None => apply(env, available, reserve, None),
        }
    }
}

fn pressure_limit(text: &str) -> Result<f64> {
    pressure_limit_of("CI_MAX_IO_PSI_AVG10", text)
}

fn pressure_limit_of(name: &str, text: &str) -> Result<f64> {
    let maximum: f64 = text.parse()?;
    if !maximum.is_finite() || maximum <= 0.0 || maximum > 100.0 {
        return Err(failure(format!(
            "{name} must be greater than zero and at most 100"
        )));
    }
    Ok(maximum)
}

/// The memory-pressure gate (PROPOSAL: the variable's name). Before a check's commands start, the
/// host's `some avg10` of `/proc/pressure/memory` (the share of the last ten seconds in which at
/// least one task stalled on memory: reclaim, refaults, swap-in) must be below the limit. While it
/// is not, the check waits, reading again every [`ADMISSION_POLL`], up to `CI_ADMISSION_WAIT_SECONDS`;
/// then it starts anyway (the hard side under memory pressure is the host's OOM policy, not a red
/// check). `some`, not `full`: on a many-core host `full` (every task stalled at once) stays near
/// zero until the host already thrashes. Swap that is merely occupied stalls nobody, so it never
/// holds a check back. Independent of the reservation (`CI_MIN_AVAILABLE_MB`): it neither reserves
/// memory nor lowers a check's threads.
const MEMORY_PSI_ENV: &str = "CI_MAX_MEMORY_PSI_AVG10";
const MEMORY_PSI: &str = "/proc/pressure/memory";

/// Waiting and releasing pace of the memory-pressure gate.
struct Pace {
    /// How often a waiting check reads the pressure again.
    poll: Duration,
    /// How long a check released after a wait keeps the release gate, so the next waiting check
    /// is released on a reading that already contains this one's start: the averaging window of
    /// the reading the decision is taken on (avg10).
    settle: Duration,
}

const MEMORY_PACE: Pace = Pace {
    poll: ADMISSION_POLL,
    settle: Duration::from_secs(10),
};

/// `some avg10` of a `/proc/pressure/memory` text. Unreadable or invalid data fails at once (a
/// configured gate never passes on data it cannot read).
fn memory_pressure(text: &str) -> Result<f64> {
    text.lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next() == Some("some"))
                .then(|| fields.find_map(|field| field.strip_prefix("avg10=")?.parse::<f64>().ok()))
                .flatten()
        })
        .filter(|value| value.is_finite() && (0.0..=100.0).contains(value))
        .ok_or_else(|| failure("Cannot establish some memory pressure for configured admission"))
}

/// The release gate of waiting checks: one file all jobs of the host share (beside the reservation
/// ledger, in `CI_ADMISSION_DIR`). `None` when it cannot be created: then waiting checks are released
/// without pacing.
fn memory_gate_file(env: &Environment) -> Option<PathBuf> {
    let dir = ledger_dir(env);
    fs::create_dir_all(&dir).ok()?;
    let path = dir.join(".memory-gate");
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .ok()?;
    Some(path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Passage {
    /// Below the limit at the first reading: started at once.
    Clear,
    /// Waited, then released one at a time once the pressure was below the limit.
    Released,
    /// The wait ran out above the limit (or the job was interrupted): started anyway.
    Expired,
}

#[derive(Debug)]
struct MemoryGate {
    passage: Passage,
    first: f64,
    last: f64,
    waited: Duration,
}

impl MemoryGate {
    fn event(&self, limit: f64, paced: bool) -> serde_json::Value {
        let passage = match self.passage {
            Passage::Clear => "clear",
            Passage::Released => "released",
            Passage::Expired => "expired",
        };
        json!({"event":"memory-pressure","limit":limit,"some_avg10":self.first,"last_some_avg10":self.last,
            "waited_seconds":(self.waited.as_secs_f64() * 10.0).round() / 10.0,"passage":passage,"paced":paced})
    }
}

/// Pass the memory-pressure gate: start at once below the limit; otherwise wait, and once a reading
/// is below the limit, take the release gate (non-blocking: while another released check holds it,
/// wait another round), read again inside it and hold it for `settle` after starting. So checks that
/// waited are released one at a time instead of all at the instant the pressure dips. Never refuses:
/// when `until` passes, the check starts anyway.
fn memory_gate(
    limit: f64,
    until: Instant,
    gate: Option<&Path>,
    pace: &Pace,
    read: &mut dyn FnMut() -> Result<f64>,
) -> Result<MemoryGate> {
    let started = Instant::now();
    let first = read()?;
    if first < limit {
        return Ok(MemoryGate {
            passage: Passage::Clear,
            first,
            last: first,
            waited: Duration::ZERO,
        });
    }
    event(json!({"event":"memory-pressure-wait","limit":limit,"some_avg10":first}));
    let mut last = first;
    loop {
        let now = Instant::now();
        if now >= until || INTERRUPTED.load(Ordering::SeqCst) {
            return Ok(MemoryGate {
                passage: Passage::Expired,
                first,
                last,
                waited: started.elapsed(),
            });
        }
        thread::sleep(pace.poll.min(until - now));
        last = read()?;
        if last >= limit {
            continue;
        }
        let Some(path) = gate else {
            return Ok(MemoryGate {
                passage: Passage::Released,
                first,
                last,
                waited: started.elapsed(),
            });
        };
        let Ok(file) = fs::OpenOptions::new().write(true).open(path) else {
            continue;
        };
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => continue,
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        last = read()?;
        if last >= limit {
            continue;
        }
        // Keep the gate for the settle time while this check already starts; the lock goes with the
        // thread (or with the process, whichever ends first).
        let settle = pace.settle;
        thread::spawn(move || {
            thread::sleep(settle);
            drop(file);
        });
        return Ok(MemoryGate {
            passage: Passage::Released,
            first,
            last,
            waited: started.elapsed(),
        });
    }
}

/// Whether the `cida` memory gate is asked for: `CI_MEMORY_GATE` accepts only
/// `"cida"` (any other non-empty value is a configuration error that fails
/// closed at once); `CI_MAX_MEMORY_PSI_AVG60` or either `CIDA_ADMIT_*` pressure
/// gate variable in `env` also activates it. A lone `CI_MAX_MEMORY_PSI_AVG10`
/// keeps the legacy single-threshold gate.
fn cida_gate_requested(env: &Environment) -> Result<bool> {
    if let Some(gate) = value(env, "CI_MEMORY_GATE") {
        if gate == "cida" {
            return Ok(true);
        }
        return Err(failure(format!(
            "CI_MEMORY_GATE must be \"cida\", not {gate:?}"
        )));
    }
    Ok(value(env, MEMORY_PSI_AVG60_ENV).is_some()
        || value(env, "CIDA_ADMIT_PRESSURE_AVG60_GATE").is_some()
        || value(env, "CIDA_ADMIT_PRESSURE_AVG10_GATE").is_some())
}

const MEMORY_PSI_AVG60_ENV: &str = "CI_MAX_MEMORY_PSI_AVG60";

/// The outcome of the `cida` memory gate: the passage plus the first and last
/// readings and the last decision's reasons, for the completion event.
#[cfg(target_os = "linux")]
struct CidaGate {
    passage: Passage,
    first: cida::admit::probe::Snapshot,
    last: cida::admit::probe::Snapshot,
    reasons: Vec<String>,
    waited: Duration,
}

#[cfg(target_os = "linux")]
impl CidaGate {
    fn event(&self, settings: &cida::admit::Settings, paced: bool) -> serde_json::Value {
        let passage = match self.passage {
            Passage::Clear => "clear",
            Passage::Released => "released",
            Passage::Expired => "expired",
        };
        json!({"event":"memory-pressure","gate":"cida",
            "avg10_limit":settings.pressure_avg10_gate,"avg60_limit":settings.pressure_avg60_gate,
            "some_avg10":self.first.psi_some_avg10,"last_some_avg10":self.last.psi_some_avg10,
            "some_avg60":self.first.psi_some_avg60,"last_some_avg60":self.last.psi_some_avg60,
            "reasons":self.reasons,
            "waited_seconds":(self.waited.as_secs_f64() * 10.0).round() / 10.0,
            "passage":passage,"paced":paced})
    }
}

/// Build `cida::admit::Settings` from `env` (never the process environment):
/// `Settings::default()` overlaid with every `CIDA_ADMIT_*` variable present,
/// then the `CI_MAX_MEMORY_PSI_AVG60` / `CI_MAX_MEMORY_PSI_AVG10` overrides on
/// top of the pressure gates. Invalid or out-of-range values are hard
/// configuration errors. `cida`'s own `validate` is private, so the ranges it
/// enforces are re-checked here against the values (the defaults themselves
/// stay `cida`'s; no gate constant is duplicated).
#[cfg(target_os = "linux")]
fn cida_settings(env: &Environment) -> Result<cida::admit::Settings> {
    use cida::admit::Settings;
    let mut settings = Settings::default();
    let take_u64 = |name: &str, slot: &mut u64| -> Result<()> {
        if let Some(text) = value(env, name) {
            *slot = text
                .trim()
                .parse::<u64>()
                .map_err(|_| failure(format!("{name} value '{text}' is not a number")))?;
        }
        Ok(())
    };
    let take_f64 = |name: &str, slot: &mut f64| -> Result<()> {
        if let Some(text) = value(env, name) {
            *slot = text
                .trim()
                .parse::<f64>()
                .map_err(|_| failure(format!("{name} value '{text}' is not a number")))?;
        }
        Ok(())
    };
    take_u64("CIDA_ADMIT_RESERVE_MIB", &mut settings.reserve_mib)?;
    take_u64(
        "CIDA_ADMIT_ARC_CREDIT_PERCENT",
        &mut settings.arc_credit_percent,
    )?;
    take_f64(
        "CIDA_ADMIT_PRESSURE_AVG60_GATE",
        &mut settings.pressure_avg60_gate,
    )?;
    take_f64(
        "CIDA_ADMIT_PRESSURE_AVG10_GATE",
        &mut settings.pressure_avg10_gate,
    )?;
    take_f64(
        "CIDA_ADMIT_REFAULT_GATE_PER_S",
        &mut settings.refault_gate_per_s,
    )?;
    take_f64(
        "CIDA_ADMIT_SWAPOUT_GATE_PER_S",
        &mut settings.swapout_gate_per_s,
    )?;
    take_u64(
        "CIDA_ADMIT_REFAULT_WINDOW_MS",
        &mut settings.refault_window_ms,
    )?;
    take_u64(
        "CIDA_ADMIT_DEFAULT_PEAK_MIB",
        &mut settings.default_peak_mib,
    )?;
    take_u64(
        "CIDA_ADMIT_UNMEASURED_PEAK_MIB",
        &mut settings.unmeasured_peak_mib,
    )?;
    take_u64(
        "CIDA_ADMIT_PEAK_MARGIN_PERCENT",
        &mut settings.peak_margin_percent,
    )?;
    if let Some(text) = value(env, "CIDA_ADMIT_PEAK_WINDOW") {
        settings.peak_window = text.trim().parse::<usize>().map_err(|_| {
            failure(format!(
                "CIDA_ADMIT_PEAK_WINDOW value '{text}' is not a number"
            ))
        })?;
    }
    take_u64(
        "CIDA_ADMIT_RESERVATION_TTL_S",
        &mut settings.reservation_ttl_s,
    )?;
    take_u64(
        "CIDA_ADMIT_STOP_FACTOR_PERCENT",
        &mut settings.stop_factor_percent,
    )?;
    if let Some(text) = value(env, "CIDA_ADMIT_STOP_SAMPLES") {
        settings.stop_samples = text.trim().parse::<u32>().map_err(|_| {
            failure(format!(
                "CIDA_ADMIT_STOP_SAMPLES value '{text}' is not a number"
            ))
        })?;
    }
    take_u64("CIDA_ADMIT_GROWTH_WINDOW_S", &mut settings.growth_window_s)?;
    take_u64(
        "CIDA_ADMIT_CONFIRM_INTERVAL_MS",
        &mut settings.confirm_interval_ms,
    )?;
    if let Some(text) = value(env, "CIDA_ADMIT_STOPS_FILE") {
        settings.stops_file = Some(text);
    }
    take_u64("CIDA_ADMIT_GRACE_S", &mut settings.grace_s)?;
    if let Some(text) = value(env, "CIDA_ADMIT_STOPPABLE_CLASSES") {
        settings.stoppable_classes = text
            .split(',')
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect();
    }
    if let Some(text) = value(env, "CIDA_ADMIT_NOTIFY_CMD") {
        settings.notify_cmd = Some(text);
    }
    if let Some(text) = value(env, MEMORY_PSI_AVG60_ENV) {
        settings.pressure_avg60_gate = pressure_limit_of(MEMORY_PSI_AVG60_ENV, &text)?;
    }
    if let Some(text) = value(env, MEMORY_PSI_ENV) {
        settings.pressure_avg10_gate = pressure_limit_of(MEMORY_PSI_ENV, &text)?;
    }
    validate_cida_settings(&settings)?;
    Ok(settings)
}

/// The range rules `cida::Settings::validate` enforces; repeated here because
/// that method is private, so an out-of-range overlay still fails closed as a
/// configuration error instead of silently deciding with it.
#[cfg(target_os = "linux")]
fn validate_cida_settings(settings: &cida::admit::Settings) -> Result<()> {
    let bad = |what: &str| failure(format!("{what} is out of range"));
    if settings.arc_credit_percent > 100 {
        return Err(bad("arc_credit_percent"));
    }
    if !settings.pressure_avg60_gate.is_finite() || settings.pressure_avg60_gate < 0.0 {
        return Err(bad("pressure_avg60_gate"));
    }
    if !settings.pressure_avg10_gate.is_finite() || settings.pressure_avg10_gate < 0.0 {
        return Err(bad("pressure_avg10_gate"));
    }
    if !settings.refault_gate_per_s.is_finite() || settings.refault_gate_per_s < 0.0 {
        return Err(bad("refault_gate_per_s"));
    }
    if !settings.swapout_gate_per_s.is_finite() || settings.swapout_gate_per_s < 0.0 {
        return Err(bad("swapout_gate_per_s"));
    }
    if settings.peak_margin_percent == 0 {
        return Err(bad("peak_margin_percent"));
    }
    if settings.peak_window == 0 {
        return Err(bad("peak_window"));
    }
    if settings.stop_factor_percent < 100 {
        return Err(bad("stop_factor_percent"));
    }
    if settings.stop_samples == 0 {
        return Err(bad("stop_samples"));
    }
    if settings.confirm_interval_ms == 0 {
        return Err(bad("confirm_interval_ms"));
    }
    if settings.grace_s == 0 {
        return Err(bad("grace_s"));
    }
    Ok(())
}

/// The `cida` request and peak for one ccid check: class `CI_MEMORY_CLASS`
/// (default `"ci"`), one start wanted, no floor, and the peak from
/// `CI_MEMORY_PEAK_MIB`, else the `CIDA_ADMIT_STATE` peaks file the `cida` CLI
/// maintains, else `cida`'s default peak for the class. Reserved KiB is read
/// from the same state directory only when `CIDA_ADMIT_STATE` is set.
#[cfg(target_os = "linux")]
fn cida_request(
    env: &Environment,
    settings: &cida::admit::Settings,
) -> Result<(cida::admit::Request, cida::admit::PeakSource)> {
    use cida::admit::{peaks, PeakSource, Request};
    let class = value(env, "CI_MEMORY_CLASS").unwrap_or_else(|| "ci".to_string());
    let peak_mib = value(env, "CI_MEMORY_PEAK_MIB")
        .map(|text| positive(&text, "CI_MEMORY_PEAK_MIB"))
        .transpose()?;
    let state_dir = value(env, "CIDA_ADMIT_STATE").map(std::path::PathBuf::from);
    let reserved_kib = state_dir.as_deref().map_or(0, |dir| {
        cida::admit::reserved_now_count(dir, settings, None, None)
    });
    let request = Request {
        class,
        peak_mib,
        want: 1,
        floor_slots: 0,
        running_slots: 0,
        cgroup: None,
        state_dir: state_dir
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from("")),
        json: false,
        reserved_kib,
    };
    let peak = if peak_mib.is_some() {
        PeakSource::Declared(peak_mib.unwrap_or(0).saturating_mul(1024))
    } else if let Some(dir) = &state_dir {
        cida::admit::resolve_peak(&request, settings, &peaks::load(dir))
    } else {
        PeakSource::Default(settings.default_peak_mib.saturating_mul(1024))
    };
    Ok((request, peak))
}

/// Pass the `cida` memory gate: allow at once on the first reading without the
/// release gate; otherwise report the wait, poll every `pace.poll` until
/// `until`, and once allowed take `.memory-gate` non-blocking, re-read and
/// re-decide inside it, holding it for `pace.settle` in a background thread.
/// Never refuses on pressure: when the wait runs out the check starts anyway.
/// A probe error fails closed at once.
#[cfg(target_os = "linux")]
fn cida_gate<P: cida::admit::probe::Probe + ?Sized>(
    probe: &P,
    settings: &cida::admit::Settings,
    request: &cida::admit::Request,
    peak: cida::admit::PeakSource,
    until: Instant,
    gate: Option<&Path>,
    pace: &Pace,
) -> Result<CidaGate> {
    let started = Instant::now();
    let decide = |snapshot: &cida::admit::probe::Snapshot| {
        cida::admit::decide_with_reserved(snapshot, settings, request, peak, request.reserved_kib)
    };
    let first = probe.snapshot(Duration::ZERO).map_err(|e| {
        failure(format!(
            "cannot read memory pressure for cida admission: {e}"
        ))
    })?;
    let first_decision = decide(&first);
    if first_decision.allow {
        return Ok(CidaGate {
            passage: Passage::Clear,
            first: first.clone(),
            last: first,
            reasons: first_decision.reasons,
            waited: Duration::ZERO,
        });
    }
    event(json!({"event":"memory-pressure-wait","gate":"cida",
        "avg10_limit":settings.pressure_avg10_gate,"avg60_limit":settings.pressure_avg60_gate,
        "some_avg10":first.psi_some_avg10,"some_avg60":first.psi_some_avg60,
        "reasons":first_decision.reasons}));
    let mut last = first.clone();
    let mut reasons = first_decision.reasons.clone();
    loop {
        let now = Instant::now();
        if now >= until || INTERRUPTED.load(Ordering::SeqCst) {
            return Ok(CidaGate {
                passage: Passage::Expired,
                first,
                last,
                reasons,
                waited: started.elapsed(),
            });
        }
        thread::sleep(pace.poll.min(until - now));
        last = probe.snapshot(Duration::ZERO).map_err(|e| {
            failure(format!(
                "cannot read memory pressure for cida admission: {e}"
            ))
        })?;
        let decision = decide(&last);
        reasons = decision.reasons.clone();
        if !decision.allow {
            continue;
        }
        let Some(path) = gate else {
            return Ok(CidaGate {
                passage: Passage::Released,
                first,
                last,
                reasons,
                waited: started.elapsed(),
            });
        };
        let Ok(file) = fs::OpenOptions::new().write(true).open(path) else {
            continue;
        };
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => continue,
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        last = probe.snapshot(Duration::ZERO).map_err(|e| {
            failure(format!(
                "cannot read memory pressure for cida admission: {e}"
            ))
        })?;
        let decision = decide(&last);
        reasons = decision.reasons.clone();
        if !decision.allow {
            continue;
        }
        let settle = pace.settle;
        thread::spawn(move || {
            thread::sleep(settle);
            drop(file);
        });
        return Ok(CidaGate {
            passage: Passage::Released,
            first,
            last,
            reasons,
            waited: started.elapsed(),
        });
    }
}

#[cfg(target_os = "linux")]
fn cida_memory_gate(env: &Environment, deadline: Instant) -> Result<()> {
    let settings = cida_settings(env)?;
    let (request, peak) = cida_request(env, &settings)?;
    let gate = memory_gate_file(env);
    let probe = cida::admit::probe::RollingProbe::new("/proc", "/sys/fs/cgroup");
    let outcome = cida_gate(
        &probe,
        &settings,
        &request,
        peak,
        deadline,
        gate.as_deref(),
        &MEMORY_PACE,
    )?;
    event(outcome.event(&settings, gate.is_some()));
    Ok(())
}

fn io_pressure(text: &str, maximum: f64) -> Result<f64> {
    let observed = text
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next() == Some("full"))
                .then(|| fields.find_map(|field| field.strip_prefix("avg10=")?.parse::<f64>().ok()))
                .flatten()
        })
        .filter(|value| value.is_finite() && (0.0..=100.0).contains(value))
        .ok_or_else(|| failure("Cannot establish full I/O pressure for configured admission"))?;
    if observed >= maximum {
        return Err(refused(format!("I/O admission refused: full avg10={observed}%, limit={maximum}%; retry when pressure subsides")));
    }
    Ok(observed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Readings in order; the last one repeats.
    fn readings(values: &[f64]) -> impl FnMut() -> Result<f64> + '_ {
        let mut next = 0;
        move || {
            let value = values[next.min(values.len() - 1)];
            next += 1;
            Ok(value)
        }
    }

    fn quick() -> Pace {
        Pace {
            poll: Duration::from_millis(10),
            settle: Duration::from_millis(300),
        }
    }

    fn gate_file(name: &str) -> PathBuf {
        let dir = scratch(name);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".memory-gate");
        fs::write(&path, "").unwrap();
        path
    }

    #[test]
    fn memory_pressure_is_some_avg10_and_fails_closed() {
        assert_eq!(
            memory_pressure("some avg10=12.50 avg60=3.00 avg300=1.00 total=1\nfull avg10=0.40 avg60=0 avg300=0 total=1").unwrap(),
            12.5
        );
        for text in [
            "",
            "full avg10=3",
            "some avg10=NaN",
            "some avg10=-1",
            "some avg10=101",
        ] {
            assert!(memory_pressure(text).is_err(), "{text:?}");
        }
        for limit in ["0", "-1", "101", "NaN", "inf", ""] {
            assert!(pressure_limit_of(MEMORY_PSI_ENV, limit).is_err());
        }
        assert!(pressure_limit_of(MEMORY_PSI_ENV, "0")
            .unwrap_err()
            .to_string()
            .contains(MEMORY_PSI_ENV));
    }

    #[test]
    fn below_the_limit_a_check_starts_at_once_without_the_gate() {
        let mut read = readings(&[9.9]);
        let gate = gate_file("memory-clear");
        let started = Instant::now();
        let passed = memory_gate(
            10.0,
            Instant::now() + Duration::from_secs(60),
            Some(&gate),
            &quick(),
            &mut read,
        )
        .unwrap();
        assert_eq!(passed.passage, Passage::Clear);
        assert_eq!(passed.waited, Duration::ZERO);
        assert!(started.elapsed() < Duration::from_secs(1));
        // The release gate was not taken.
        let other = fs::OpenOptions::new().write(true).open(&gate).unwrap();
        other.try_lock().unwrap();
    }

    #[test]
    fn above_the_limit_a_check_waits_and_is_released_below_it() {
        // 20, 15 wait; 5 outside the gate, 5 inside it: released.
        let mut read = readings(&[20.0, 15.0, 5.0, 5.0]);
        let gate = gate_file("memory-wait");
        let passed = memory_gate(
            10.0,
            Instant::now() + Duration::from_secs(60),
            Some(&gate),
            &quick(),
            &mut read,
        )
        .unwrap();
        assert_eq!(passed.passage, Passage::Released);
        assert_eq!((passed.first, passed.last), (20.0, 5.0));
        assert!(
            passed.waited >= Duration::from_millis(20),
            "{:?}",
            passed.waited
        );
        let event = passed.event(10.0, true);
        assert_eq!(event["passage"], "released");
        assert_eq!(event["event"], "memory-pressure");
    }

    #[test]
    fn a_wait_that_runs_out_starts_the_check_anyway() {
        let mut read = readings(&[50.0]);
        let gate = gate_file("memory-expired");
        let started = Instant::now();
        let passed = memory_gate(
            10.0,
            Instant::now() + Duration::from_millis(80),
            Some(&gate),
            &quick(),
            &mut read,
        )
        .unwrap();
        assert_eq!(passed.passage, Passage::Expired);
        assert!(started.elapsed() >= Duration::from_millis(80));
        assert!(started.elapsed() < Duration::from_secs(5));
        // No wait at all (CI_ADMISSION_WAIT_SECONDS unset): above the limit it starts at once.
        let mut read = readings(&[50.0]);
        let passed = memory_gate(10.0, Instant::now(), Some(&gate), &quick(), &mut read).unwrap();
        assert_eq!(passed.passage, Passage::Expired);
    }

    #[test]
    fn a_reading_above_the_limit_inside_the_gate_keeps_the_check_waiting() {
        // Below outside the gate, above again inside it: back to waiting; released on the next dip.
        let mut read = readings(&[20.0, 5.0, 30.0, 30.0, 5.0, 5.0]);
        let gate = gate_file("memory-recheck");
        let passed = memory_gate(
            10.0,
            Instant::now() + Duration::from_secs(60),
            Some(&gate),
            &quick(),
            &mut read,
        )
        .unwrap();
        assert_eq!(passed.passage, Passage::Released);
        assert_eq!(passed.last, 5.0);
    }

    #[test]
    fn waiting_checks_are_released_one_at_a_time() {
        let gate = gate_file("memory-one-at-a-time");
        // The first waiting check is released and keeps the gate for the settle time.
        let mut first = readings(&[20.0, 5.0]);
        let passed = memory_gate(
            10.0,
            Instant::now() + Duration::from_secs(60),
            Some(&gate),
            &quick(),
            &mut first,
        )
        .unwrap();
        assert_eq!(passed.passage, Passage::Released);
        let released = Instant::now();
        // A second one that sees the same dip waits until the settle time is over.
        let mut second = readings(&[20.0, 5.0]);
        let passed = memory_gate(
            10.0,
            Instant::now() + Duration::from_secs(60),
            Some(&gate),
            &quick(),
            &mut second,
        )
        .unwrap();
        assert_eq!(passed.passage, Passage::Released);
        assert!(
            released.elapsed() >= quick().settle - Duration::from_millis(20),
            "released {:?} after the first",
            released.elapsed()
        );
        // Without a usable gate file, a waiting check is released without pacing.
        let mut third = readings(&[20.0, 5.0]);
        let passed = memory_gate(
            10.0,
            Instant::now() + Duration::from_secs(60),
            None,
            &quick(),
            &mut third,
        )
        .unwrap();
        assert_eq!(passed.passage, Passage::Released);
    }

    #[test]
    fn unreadable_pressure_fails_instead_of_passing() {
        let mut read = || -> Result<f64> { Err(failure("no PSI")) };
        assert!(memory_gate(
            10.0,
            Instant::now() + Duration::from_secs(60),
            None,
            &quick(),
            &mut read
        )
        .is_err());
    }
    #[test]
    fn io_pressure_is_explicit_bounded_and_fails_closed() {
        for limit in ["0", "-1", "101", "NaN", "inf", ""] {
            assert!(pressure_limit(limit).is_err());
        }
        assert_eq!(pressure_limit("2.5").unwrap(), 2.5);
        assert_eq!(
            io_pressure("some avg10=99.0\nfull avg10=2.4 avg60=1", 2.5).unwrap(),
            2.4
        );
        for text in [
            "full avg10=2.5",
            "full avg10=99",
            "some avg10=0",
            "full avg10=NaN",
            "full avg10=-1",
        ] {
            assert!(io_pressure(text, 2.5).is_err());
        }
        // Only real pressure waits; unreadable or invalid data fails at once.
        assert!(io_pressure("full avg10=99", 2.5)
            .unwrap_err()
            .is::<Refused>());
        assert!(!io_pressure("full avg10=NaN", 2.5)
            .unwrap_err()
            .is::<Refused>());
        assert!(!pressure_limit("0").unwrap_err().is::<Refused>());
    }
    #[test]
    fn cgroup_headroom_caps_host_memory_without_consulting_swap() {
        let mib = 1024 * 1024;
        assert_eq!(
            available_mb(
                "MemAvailable: 65536000 kB\nSwapFree: 0 kB",
                "",
                Some(16384 * mib),
                Some(12288 * mib)
            )
            .unwrap(),
            4096
        );
        assert_eq!(
            available_mb(
                "MemAvailable: 2097152 kB",
                "",
                Some(16384 * mib),
                Some(12288 * mib)
            )
            .unwrap(),
            2048
        );
    }
    const ARC: &str = "13 1 0x01 98 4704 1 2\nname type data\nc_min 4 1073741824\nc_max 4 68719476736\nsize 4 11811160064\n";
    #[test]
    fn reclaimable_arc_is_size_above_c_min_and_degrades_to_zero() {
        assert_eq!(reclaimable_arc_mb(ARC), 10240);
        assert_eq!(reclaimable_arc_mb(""), 0);
        assert_eq!(reclaimable_arc_mb("size 4 100\nc_min 4 200\n"), 0);
        assert_eq!(reclaimable_arc_mb("size 4 9999999999\n"), 0);
        assert_eq!(reclaimable_arc_mb("size 4 x\nc_min 4 1\n"), 0);
        assert_eq!(reclaimable_arc_mb("size 4 5\nc_min 4 0\n"), 0);
    }
    #[test]
    fn arc_adds_to_available_memory_and_cgroup_headroom_still_caps() {
        let mib = 1024 * 1024;
        // 481 MiB MemAvailable plus 10240 MiB reclaimable ARC.
        assert_eq!(
            available_mb("MemAvailable: 492544 kB\n", ARC, None, None).unwrap(),
            10721
        );
        assert_eq!(
            available_mb("MemAvailable: 492544 kB\n", "", None, None).unwrap(),
            481
        );
        assert_eq!(
            available_mb(
                "MemAvailable: 492544 kB\n",
                ARC,
                Some(16384 * mib),
                Some(12288 * mib)
            )
            .unwrap(),
            4096
        );
    }
    #[test]
    fn low_headroom_refuses_and_remaining_memory_bounds_jobs() {
        let mut env = Environment::from([
            ("CI_MEMORY_MB".into(), "16384".into()),
            ("CI_MEMORY_PER_JOB_MB".into(), "2048".into()),
            ("CI_JOBS".into(), "8".into()),
        ]);
        assert!(apply(&mut env, 8192, 8192, None)
            .unwrap_err()
            .is::<Refused>());
        apply(&mut env, 12288, 8192, None).unwrap();
        assert_eq!(budget(&env).unwrap().jobs, 2);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ccid-admission-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }
    fn job_env() -> Environment {
        Environment::from([
            ("CI_MEMORY_MB".into(), "8192".into()),
            ("CI_MEMORY_PER_JOB_MB".into(), "2048".into()),
        ])
    }
    #[test]
    fn concurrent_starts_reserve_instead_of_all_passing_the_same_check() {
        let dir = scratch("reserve");
        // 40 GiB cgroup, 8 GiB reserve, everything free: room for exactly four 8 GiB jobs.
        let mut held = Vec::new();
        for n in 0..4 {
            let mut env = job_env();
            let file = reserve_in(&mut env, &dir, &format!("job{n}"), 40960, 8192, 40960)
                .unwrap()
                .unwrap();
            assert_eq!(value(&env, "CI_MEMORY_MB").unwrap(), "8192");
            held.push(file);
        }
        assert_eq!(outstanding_mb(&dir).unwrap(), 4 * 8192);
        // The fifth waits (Refused), not fails and not a silent overcommit.
        let mut env = job_env();
        let error = reserve_in(&mut env, &dir, "job4", 40960, 8192, 40960).unwrap_err();
        assert!(error.is::<Refused>());
        // A job ending releases its share: the fifth is admitted. Another test thread may have forked a child between our open and its exec, and
        // that child holds a copy of the lock descriptor for that instant: wait for the release instead of probing once.
        held.pop();
        let started = Instant::now();
        let admitted = loop {
            let mut env = job_env();
            match reserve_in(&mut env, &dir, "job4", 40960, 8192, 40960) {
                Ok(file) => break file,
                Err(error)
                    if error.is::<Refused>() && started.elapsed() < Duration::from_secs(5) =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => panic!("{error}"),
            }
        };
        assert!(admitted.is_some());
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn remaining_unreserved_share_bounds_the_allocation_down_to_one_job() {
        let dir = scratch("share");
        let mut first = job_env();
        let _a = reserve_in(&mut first, &dir, "a", 40960, 8192, 40960)
            .unwrap()
            .unwrap();
        // 32768 usable, 8192 held: the next request of 30000 is cut to 24576.
        let mut env = job_env();
        env.insert("CI_MEMORY_MB".into(), "30000".into());
        let _b = reserve_in(&mut env, &dir, "b", 40960, 8192, 40960)
            .unwrap()
            .unwrap();
        assert_eq!(value(&env, "CI_MEMORY_MB").unwrap(), "24576");
        // 0 MiB left: below one job's 2048, so it waits.
        let mut env = job_env();
        assert!(reserve_in(&mut env, &dir, "c", 40960, 8192, 40960)
            .unwrap_err()
            .is::<Refused>());
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn dead_holders_leave_no_reservation() {
        let dir = scratch("stale");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("999999.job"), "30000").unwrap(); // no process holds its lock
        assert_eq!(outstanding_mb(&dir).unwrap(), 0);
        assert!(!dir.join("999999.job").exists());
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn enclosing_reservation_is_not_counted_twice() {
        let dir = scratch("nested");
        let mut parent = job_env();
        let _held = reserve_in(&mut parent, &dir, "4242", 40960, 8192, 40960)
            .unwrap()
            .unwrap();
        let mut child = job_env();
        child.insert(LEDGER_HELD_ENV.into(), "4242".into());
        assert!(holds_reservation(&child, &dir));
        child.insert(LEDGER_HELD_ENV.into(), "../4242".into());
        assert!(!holds_reservation(&child, &dir));
        child.insert(LEDGER_HELD_ENV.into(), "4243".into());
        assert!(!holds_reservation(&child, &dir));
        let _ = fs::remove_dir_all(&dir);
    }
    #[cfg(all(test, target_os = "linux"))]
    mod cida_tests {
        use super::*;
        use cida::admit::probe::{Probe, Snapshot};
        use std::sync::atomic::{AtomicUsize, Ordering};

        /// A fake `cida` probe handing back stored snapshots in order; the last repeats.
        struct SeqProbe {
            snapshots: Vec<Snapshot>,
            next: AtomicUsize,
        }

        impl SeqProbe {
            fn new(snapshots: Vec<Snapshot>) -> Self {
                SeqProbe {
                    snapshots,
                    next: AtomicUsize::new(0),
                }
            }
        }

        impl Probe for SeqProbe {
            fn snapshot(&self, _window: Duration) -> std::result::Result<Snapshot, String> {
                let index = self.next.fetch_add(1, Ordering::SeqCst);
                Ok(self.snapshots[index.min(self.snapshots.len() - 1)].clone())
            }
        }

        struct FailProbe;

        impl Probe for FailProbe {
            fn snapshot(&self, _window: Duration) -> std::result::Result<Snapshot, String> {
                Err("unreadable: memory pressure".to_string())
            }
        }

        fn snapshot(avg10: f64, avg60: f64) -> Snapshot {
            Snapshot {
                mem_available: 64 * 1024 * 1024,
                arc_size: None,
                arc_c_min: None,
                psi_some_avg10: avg10,
                psi_some_avg60: avg60,
                refaults_per_s: None,
                swapout_per_s: None,
                caller_current: None,
                caller_limit: None,
                caller_cgroup_path: None,
            }
        }

        fn gate(
            probe: &dyn Probe,
            settings: &cida::admit::Settings,
            until: Instant,
            gate: Option<&Path>,
        ) -> Result<CidaGate> {
            let request = cida::admit::Request {
                class: "ci".to_string(),
                peak_mib: None,
                want: 1,
                floor_slots: 0,
                running_slots: 0,
                cgroup: None,
                state_dir: PathBuf::new(),
                json: false,
                reserved_kib: 0,
            };
            let peak =
                cida::admit::PeakSource::Default(settings.default_peak_mib.saturating_mul(1024));
            cida_gate(probe, settings, &request, peak, until, gate, &quick())
        }

        #[test]
        fn clear_on_first_reading_needs_no_gate() {
            let settings = cida::admit::Settings::default();
            let probe = SeqProbe::new(vec![snapshot(0.5, 0.5)]);
            let gate_path = gate_file("cida-clear");
            let passed = gate(
                &probe,
                &settings,
                Instant::now() + Duration::from_secs(60),
                Some(&gate_path),
            )
            .unwrap();
            assert_eq!(passed.passage, Passage::Clear);
            assert_eq!(passed.waited, Duration::ZERO);
            let other = fs::OpenOptions::new().write(true).open(&gate_path).unwrap();
            other.try_lock().unwrap();
            let event = passed.event(&settings, true);
            assert_eq!(event["gate"], "cida");
            assert_eq!(event["avg60_limit"], 1.0);
            assert_eq!(event["avg10_limit"], 5.0);
            assert_eq!(event["some_avg60"], 0.5);
            assert_eq!(event["some_avg10"], 0.5);
        }

        #[test]
        fn avg60_refusal_waits_and_releases_below_it() {
            let settings = cida::admit::Settings::default();
            // avg60 at the gate refuses even with avg10 below its gate; then drops.
            let probe = SeqProbe::new(vec![
                snapshot(0.0, 2.0),
                snapshot(0.0, 2.0),
                snapshot(0.0, 0.5),
                snapshot(0.0, 0.5),
            ]);
            let gate_path = gate_file("cida-avg60-wait");
            let passed = gate(
                &probe,
                &settings,
                Instant::now() + Duration::from_secs(60),
                Some(&gate_path),
            )
            .unwrap();
            assert_eq!(passed.passage, Passage::Released);
            // The refusal that released the check is over, so `reasons` is
            // empty at release; the first reading still refused on pressure.
            assert!(passed.reasons.is_empty(), "{:?}", passed.reasons);
            assert_eq!(passed.first.psi_some_avg60, 2.0);
            assert!(
                passed.waited >= Duration::from_millis(20),
                "{:?}",
                passed.waited
            );
        }

        #[test]
        fn recheck_inside_the_gate_keeps_waiting_when_refused_again() {
            let settings = cida::admit::Settings::default();
            let mut swapping = snapshot(6.0, 0.0);
            swapping.refaults_per_s = Some(900.0);
            swapping.swapout_per_s = Some(2000.0);
            // Refused on avg10 (with refaults/swapping), allowed outside the
            // gate, refused again inside it, then allowed for good.
            let probe = SeqProbe::new(vec![
                swapping.clone(),
                snapshot(0.0, 0.0),
                swapping.clone(),
                snapshot(0.0, 0.0),
                snapshot(0.0, 0.0),
            ]);
            let gate_path = gate_file("cida-recheck");
            let passed = gate(
                &probe,
                &settings,
                Instant::now() + Duration::from_secs(60),
                Some(&gate_path),
            )
            .unwrap();
            assert_eq!(passed.passage, Passage::Released);
            assert_eq!(passed.last.psi_some_avg10, 0.0);
        }

        #[test]
        fn wait_expiry_starts_anyway() {
            let settings = cida::admit::Settings::default();
            let probe = SeqProbe::new(vec![snapshot(9.0, 9.0)]);
            let gate_path = gate_file("cida-expired");
            let passed = gate(
                &probe,
                &settings,
                Instant::now() + Duration::from_millis(80),
                Some(&gate_path),
            )
            .unwrap();
            assert_eq!(passed.passage, Passage::Expired);
            assert!(passed.reasons.contains(&"pressure".to_string()));
        }

        #[test]
        fn probe_error_fails_closed() {
            let settings = cida::admit::Settings::default();
            let probe = FailProbe;
            assert!(gate(
                &probe,
                &settings,
                Instant::now() + Duration::from_secs(60),
                None,
            )
            .is_err());
        }

        #[test]
        fn activation_and_settings_errors_fail_closed() {
            let bogus = Environment::from([("CI_MEMORY_GATE".into(), "bogus".into())]);
            assert!(cida_gate_requested(&bogus).is_err());
            let cida_only = Environment::from([("CI_MEMORY_GATE".into(), "cida".into())]);
            assert!(cida_gate_requested(&cida_only).unwrap());
            let avg60 = Environment::from([(MEMORY_PSI_AVG60_ENV.into(), "2".into())]);
            assert!(cida_gate_requested(&avg60).unwrap());
            let legacy = Environment::from([(MEMORY_PSI_ENV.into(), "5".into())]);
            assert!(!cida_gate_requested(&legacy).unwrap());
            let none_env = Environment::default();
            assert!(!cida_gate_requested(&none_env).unwrap());

            let bad_number =
                Environment::from([("CIDA_ADMIT_PRESSURE_AVG60_GATE".into(), "soon".into())]);
            assert!(cida_settings(&bad_number).is_err());
            let out_of_range =
                Environment::from([("CIDA_ADMIT_ARC_CREDIT_PERCENT".into(), "101".into())]);
            assert!(cida_settings(&out_of_range).is_err());
            let overridden = Environment::from([
                (MEMORY_PSI_AVG60_ENV.into(), "2.5".into()),
                (MEMORY_PSI_ENV.into(), "7.5".into()),
            ]);
            let settings = cida_settings(&overridden).unwrap();
            assert_eq!(settings.pressure_avg60_gate, 2.5);
            assert_eq!(settings.pressure_avg10_gate, 7.5);
            // `cida_request` without state resolves to the default peak.
            let (request, peak) = cida_request(&Environment::default(), &settings).unwrap();
            assert_eq!(request.class, "ci");
            assert!(matches!(peak, cida::admit::PeakSource::Default(_)));
        }
    }

    #[test]
    fn unusable_ledger_degrades_to_the_state_check() {
        let blocked = scratch("blocked");
        fs::write(&blocked, "a file, not a directory").unwrap();
        let mut env = job_env();
        assert!(reserve_in(&mut env, &blocked, "x", 40960, 8192, 40960)
            .unwrap()
            .is_none());
        assert_eq!(value(&env, "CI_MEMORY_MB").unwrap(), "8192");
        let _ = fs::remove_file(&blocked);
    }
}
