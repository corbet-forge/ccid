# Shared verdicts: the interface between a land gate and CI

`ccid cached` answers one question before it runs anything: **did this check already pass on this
exact content?** Its answer is a *verdict* in the store named by `CCID_RESULT_CACHE` (the
`verdicts/` namespace). A land gate and CI both write to and read from that one store, so CI's
verification of a pushed commit is a lookup for work the land already did instead of a second
build. This document is the interface; the code is `crates/ccidmain/src/cached_verdict.rs`.

## The key

A verdict is keyed by content only. The key is the SHA-256 of the canonical JSON of these
components, in this order:

| Component | Meaning |
|---|---|
| `schema` | Key schema (`3`). Unknown schemas are refused. A schema change misses every verdict once, so it ships with a channel bump. |
| `tree` | SHA-256 of the tree's content: path, kind (regular/executable/symlink/submodule) and bytes of every committed file. A `git archive` export of a commit and a checkout of the same commit produce the same value (unless submodules are checked out there); generated directories (`.git`, `.moon`, `.ccid`, `target`, `node_modules`) are not part of it. A **narrowed** key digests only the check's measured read-set (see [Narrowed keys](#narrowed-keys)). |
| `git_dependencies` | Every git-sourced package of every `Cargo.lock` (root and nested), keyed `<lock path>:<package>:<url>`, mapped to the commit the build resolves it to: the float's commit map when the run floated (see below), so it is the resolved commit, not the committed pin. |
| `toolchain` | Stable role → SHA-256 of the tool's **semantic identity** (its release and target), never its installed bytes. See [Tool identity](#tool-identity). |
| `profile` | SHA-256 of the shared build profile (`profiles/dev.toml`) compiled into the producing binary. |
| `epoch` | `VERDICT_EPOCH`: what a verdict *means*. A release that checks the same things the same way keeps every verdict; only a semantic change raises it (`4`: a pass covers the names of all files, and no replay for an older tree). |
| `check` | The selected check's name. |
| `check_identity` | SHA-256 of the check declaration plus the **declared** environment: the values of `SEMANTIC_ENV` and the check's `cache_env`, with producer-local path entries normalised away (see [Declared environment](#declared-environment)). An absent variable and an empty one differ. The [runner markers](#on-a-runner-and-elsewhere) are always among them. No other ambient variable enters the key. |
| `read_set` | Present **only** on a narrowed key (`{inputs, layout, commands}`, three SHA-256 digests, and `names`, see [the names of all files](#the-names-of-all-files)); absent otherwise, so a whole-tree key has exactly the components above. See [Narrowed keys](#narrowed-keys). |

No path, URL, commit id, run id, timestamp or host name is part of the key. Two producers on
different hosts therefore compute the same key for the same content. A check whose result depends on its own commit id
(it prints it, or compares it) is therefore covered by no key: declare it as not cached (`cache = false`).

### Narrowed keys

A key over the whole tree reruns a check for every commit, including one that only touches a
README. [`ccid measure-inputs`](measure-inputs.md) derives the files a check actually touches; a
check that carries that measurement is keyed on those files only, so a commit outside its
read-set reuses the verdict. A false skip is worse than a slow run, so the narrowing is
**fail-closed**: the whole-tree key is used (and `verdict-narrowing` reports why) unless all of
this holds.

| Condition | Otherwise |
|---|---|
| the check declares `cache_inputs` **and** `cache_inputs_measured` (the provenance `ccid measure-inputs` prints: `tool`, `commands`, `inputs`, `layout`, `date`) | a guessed list never narrows a verdict |
| the provenance is well formed: `tool` is the full source revision of a released ccid (a local `unversioned` build is refused), the digests are SHA-256, the date is `YYYY-MM-DD` | refused when the check is selected |
| `commands` equals the digest of the check's definition now (everything the check declares except `cache_inputs`, `cache_inputs_measured` and the float's resolution variable) | an edited check is keyed on the whole tree until it is measured again |
| `inputs` equals the digest of the `cache_inputs` list now (sorted, de-duplicated) | a list edited by hand since the measurement is not the measured list |
| `layout` equals the digest of the tree's top-level entry names now | a top-level entry the measurement never saw is an input outside the measured set: it invalidates the narrowing |
| the kind is not `nix` | a nix check keys every file |
| the declared inputs select at least one file | |
| the run that stores the verdict **proves the read-set on that run** (below) | the pass is stored under the whole-tree key, `verdict-narrowing` carries `remeasure`, and the store [measures the read-set again](#re-measuring-a-stale-read-set) |

The narrowed `tree` is the digest (same construction as the whole-tree digest) of the committed
files that the `cache_inputs` globs select, matched by git's own pathspec matcher with `:(glob)`
magic, the matcher `measure-inputs` verifies with, **plus**
files no narrow declaration may leave out: everything under `.ci/` (the commands' own scripts and
the manifest) and the locks and ecosystem manifests of the check's kind, anywhere in the tree
(`Cargo.toml`, `Cargo.lock`, `.cargo/**`, `rust-toolchain*`; for `commands` checks also the Go,
JavaScript, Python, Nix, CMake, Docker, proto and Terraform lock and manifest files), and every
`.gitignore`, `.gitattributes` and `.gitmodules`. A negative glob (`!pattern`) narrows further but never
removes one of those; declared `cache_outputs` are never inputs. A tracked file is never left out by its
name, also below a folder called `target` or `node_modules`. The key still names the check's commands (`check_identity`), the
toolchain, the profile and the dependencies exactly as before, and `read_set` records the digests
of the inputs, layout and commands it was narrowed from (equal to the provenance, or the key would be whole-tree)
and the `proof` that backs the key (`watched-copy-1`).

#### The names of all files

`git ls-files` shows the name of every tracked file and touches none of them: it reads git's index. A check over file
names therefore has a read-set that says nothing about a new file, and it passes in the proving copy, which holds every
name. So a narrowed key also binds, in `read_set.names`, the digest of the **path and mode of every file of the commit**
(from the commit's tree, sorted by path; never from the working folder's index), and **what every link names**: a
read-set holds the files behind a link and not always the link itself, and a link on the way to a file is in none. A
submodule counts with its commit, and a file with whether it is empty. A file that is added, removed, renamed, emptied
or gets another mode, a link that points elsewhere and a submodule that moves make the check run once; a changed content
outside the read-set does not. The read-set of a repository with a checked-out submodule is not proven: the copy does not
hold the submodule's files.

Limit: the index also holds the object id of every file (`git ls-files --stage`), and the key does not. Such a check
depends on every content; declare it without `cache_inputs`.

A list of names does not cover a check that opens git's objects or packs, which hold every file's content: such a check is
[measured as the whole tree](measure-inputs.md#what-no-list-of-paths-covers). That holds for measurements made since the
rule exists; an older one is not told apart.

A verdict is stored only for a clean checkout, so the index a check reads there holds the commit's names. The one tracked
change that is allowed, a `Cargo.lock` with other content, moves no name; one that was added, removed or renamed
without a commit gets no verdict. The proving copy's index holds the same names, ignored and left-out files included.

A submodule that is checked out and one that is not are different in every key, the whole tree's too: the check finds
its files or it does not. One that holds other files than those of its commit gets no verdict.

#### The executor's cache

The whole-tree run goes through the executor, which has a result cache of its own. What it answers is stored under the
whole-tree key, so it keys every file and never gets `cache_inputs`: by a list that is stale, refused, measured before
the check was edited, or only guessed, it would answer with the pass of a tree that differs elsewhere. Only the verdict
key narrows, and only by a read-set that is proven.

The executor finds the files itself and leaves some out by name (`target`, `node_modules`, `.moon`, `.ccid`, `moon.yml`).
So every one of its keys also holds a digest of everything git tracks: the committed tree, the index with its modes, links
and submodule commits, and each tracked file as it is where it differs from the index; the same for a submodule that is
checked out, with the commit it stands on. A commit that changes nothing keeps the key. Untracked files are keyed by the
executor alone, ignored ones too.

#### The proof, on the run that stores the verdict

A narrowed key is a claim made from an earlier measurement, and a source change can make a check
start reading a file that measurement never saw. A stale read-set is the false skip this store
must never produce, so a verdict is stored under a narrowed key only by a run that has just shown,
on that run, that the read-set suffices:

1. A lookup asks the narrowed key, and then the whole-tree key (where an unproven run's pass is
   stored). Either hit answers; nothing runs.
2. On a miss the check executes **in a proving copy** of the tree (`verdict-proof` reports its
   size): a repository of its own in which every committed file is present, so a probe for a file
   that exists finds it and a probe for one that does not still fails, but only the read-set,
   `.ci/**`, the locks and manifests, and git's own plumbing (`.gitignore`, `.gitattributes`,
   `.gitmodules`) keep their content, and an empty file stays empty (the key says which files are). Every
   other file holds placeholder bytes (not valid UTF-8, never empty) and its original mode, so a check that reads one fails instead of passing on
   content it did not have. The run is forced past the moon result cache: a replayed result
   executes nothing and would prove nothing on this run.
   The run gets the variables a cached run gets and no others, as the traced run does. A check that passed only because
   of a variable it does not declare fails here, and in the cached run after it; the message names that cause too.
   The files outside the read-set are watched while it runs, see [what the run opened](#what-the-proving-run-opened).
3. **Pass, and none of them was opened:** the read-set suffices for this tree. The declared outputs and the receipt are moved
   into the checkout, and the verdict is stored under the narrowed key with a `proof`
   (`{method, files, of}`) that the record must carry; a narrowed record without it, or a
   whole-tree record with one, is refused as a record and never answers a lookup.
4. **Fail, or one was opened:** the measurement is stale (or the check is red, which only the next step can tell).
   `verdict-narrowing` is emitted with `scope = tree`, `remeasure = true` and the failure, or the
   first file that was opened and how many others were. The
   check then runs on the whole tree as it always did; its pass is stored under the **whole-tree**
   key, and a red check stays red. A pass there shows that the read-set was stale and not the
   check red, and the store then [measures the read-set again](#re-measuring-a-stale-read-set),
   once; a person can also run `ccid measure-inputs` and put the new lines on the check.

#### What the proving run opened

A check that refuses a content (`! grep -q refused docs/guide.md`) or ignores a file it cannot parse passes on a
placeholder. So the run does not only have to pass: every file outside the read-set is watched with inotify, and an
opening of one means the run has proven nothing.

* **The file is watched, not its name.** An `io_uring`, a hard link, a link, a bind mount, `/proc/self/fd` and a folder opened before
  the watch stood all lead to the same file. A file that the check makes is not one that was left out; to make a copy of
  one that was, it has to open it. A read counts too, for a descriptor the caller opened before the run.
* **Watched are** the copy, the staged copy of a floated run, git's object with the placeholder content (`git show`
  opens no file of the tree), and the same files in the checkout itself, which a script may name by an absolute path. An
  environment variable that names the checkout names the copy in this run.
* **ccid's own copying does not count.** It is over before the watches are set: the run announces itself right before
  its first command and waits until all of them stand. They are read when every process of the run has ended. What a
  staged run records after the check, so that the next one builds only what changed, opens no watched file; such a file
  gets a new time in the next run, so what was built from it is built again.
* **No compile cache runs in it**, as in the traced run (`RUSTC_WRAPPER` is removed). A cache would keep what was
  compiled from a placeholder and give it to the next run, and one that hashes every file of the repository for its own
  key cannot be told from a check that reads them. A run on the whole tree keeps the cache.
* **A compiler wrapper that cannot be taken away** means no proving run and no traced run: one that the check names in
  its `cache_env`, while it is set (it can be a lint, and its value is in the key), or a `rustc-wrapper` or
  `rustc-workspace-wrapper` in Cargo's configuration: in its home, in a folder of the repository or above it, above the
  temporary or the target directory, or in a file one of these includes. A `build-dir` there has the same effect: what
  is built in it could not be removed after a failed proof. So has a file that is named and cannot be read. The check
  runs on the whole tree, and `verdict-narrowing` says `the check declares a compiler wrapper`, or `Cargo's
  configuration` and what it names. A wrapper that a script of the check sets itself is not seen.
* **The build folder has to be warm.** Without the cache an empty one costs a full build: seven times the processor
  time of a run with the cache, for 368 crates. So where git tracks a `Cargo.toml`, a proving run is made only in a
  target directory that holds a build and in which a run with the same `rustc -vV` has passed. That is asked of the
  repository's own target directory for every check, also for one that builds elsewhere. Otherwise the check runs on
  the whole tree, with the cache, and fills the folder; `verdict-narrowing` says `the build folder is empty`, and the
  read-set is not marked stale. A traced run is made in an empty folder too, once for each stale read-set.
* **What it built is not used when it proved nothing.** The run leaves a mark in the target directory
  (`.ccid/unproven/`), which goes only when no watched file was opened. Whoever takes the directory next finds the mark
  and first removes every file that changed since then (`target-unproven`); after a killed run too. Where a link leads
  out of the directory, everything is set aside instead.
* **Not covered: a folder outside the target directory in which a check keeps what it built** (`--target-dir` in its
  command, an output folder of `make`). The run on the whole tree that follows can use what the proving run built there
  from a placeholder: with `make`, or any tool that compares the times of files, in an ordinary check; with Cargo where
  a macro read the file silently ([below](#macros-that-read-files)). A commit that should fail passes, and its pass is
  stored. Give such a check no `cache_inputs`, or let it build below the target directory, or make the folder afresh in
  every run. Nor is a clock covered that is set back while the proving run builds.
* **What is not known is no proof:** an event the system lost, a process that outlives the check, a run that did not
  say how it ended. The check runs on the whole tree and the read-set counts as stale, as after an opening. Where no
  watch can be set (no inotify: macOS, Windows; or the limit `fs.inotify.max_user_watches` is reached half way) no
  command is started in the copy and the check runs on the whole tree; that says nothing about the read-set, so it is
  not marked stale.
* **The cost**, measured on a busy machine: 50,000 watches take 0.2 to 0.3 seconds to set and about one second to remove. A
  run sets two for each file outside the read-set, in the copy and in the checkout. They belong to the process that set
  them, so the system removes them when it is killed; the folders `ccid-proof-*` and `ccid-watch-*` then stay in the
  temporary directory.
* **A file opened only in the checkout** may have been opened by an editor or a search that works there. The run proves
  nothing and the read-set is measured again, but one that was just measured is not refused for it.
* **A program that opens every file** (`grep -r`, a formatter, `tar`, a container build context) is never proven with a
  smaller read-set. The read-set measured next holds what it opens.

Not seen: a size. A check that only stats a file outside its read-set gets the placeholder's size and is not told apart.
Neither is git asked about the checkout by an absolute path written into the script, nor a process that already ran
before the check, reads for it (a daemon, a container service) and opens the file only after the run or has read it before.

#### Macros that read files

A procedural macro, often one of another repository, can read a file and not tell the compiler. Neither Cargo nor a
compile cache then knows the file, and both reuse what was compiled from its old content. That is so without ccid too.

* **When it happens.** Only the content of such a file changes, and the crate that uses the macro does not.
  * In a warm target directory Cargo does not build the crate again. The check passes, also where the file is in the
    read-set, and also in a proving run.
  * The run on the whole tree has the compile cache, which can answer with the old build, in an empty directory and in a
    warm one.
  * If the crate was already built when the check was measured, nobody opened the file, so it is missing in the
    read-set and the verdict is reused without a run.

  When the crate is built again in a proving run, the macro opens the file. If it is not in the read-set, the run proves
  nothing, as it should.
* **How to find out.** Look for macros that read files in `Cargo.toml`: templates (`askama`), queries (`sqlx`), embedded
  folders (`rust-embed`, `include_dir`), application settings (`tauri`) and the like. Some do report what they read, for
  example by an `include_bytes!` in the code they make. To see it, change only the file and build again: Cargo compiles
  the crate if the file was reported. Measure such a check with an empty `CARGO_TARGET_DIR`, so that the macro runs.
* **The way out.** Name the file in the crate beside the macro, `const _: &[u8] = include_bytes!("../queries/all.sql");`.
  The compiler reports it then, Cargo and the cache watch it, and it is in the read-set. A **new** file in a folder that
  a macro lists stays open: no line names it yet, and no `cache_inputs` helps there.

#### Re-measuring a stale read-set

A failed proof means the measurement the key was narrowed from is stale. The run cannot correct
the manifest (CI never commits), and proving a stale read-set on every miss would run every
executing check twice, so the verdict store keeps the finding and the check measures itself
again, **once per staleness event**, driven by events only (no timer, no schedule). The state is
three small files per check definition below `verdicts/measured/` (the slot: a digest of the
repository, the check's name, the digest of its declaration and the digest of its *definition*,
everything its verdict key says except the tree: see [a refusal ends with its definition](#a-refusal-ends-with-its-definition)):

| File | Meaning |
|---|---|
| `<slot>.stale.json` | The marker: *the read-set with these `inputs` is stale for this check definition since this commit.* `state` is `stale`, or `refused` |
| `<slot>.candidate.json` | The read-set one traced run measured after the marker was set. Not trusted: it keys nothing until a run proves it |
| `<slot>.proven.json` | A read-set a proving run passed with (`proof`): the check's current measured set |

1. **Set.** A failed proof **followed by a passing whole-tree run** writes the marker. (A red
   check fails both runs and says nothing about the read-set, so it never sets one.) The marker
   names the digest of the read-set that failed, the digest of the check's definition and the
   commit; `read-set-stale` reports it.
2. **Skip.** While the marker applies to a key's read-set, a miss does **not** attempt the proof:
   the check runs once on the whole tree, never twice (`read-set-skip`).
3. **Trace once.** The next executing run of that check runs once on the whole tree under the `ccid
   measure-inputs` tracer (`strace --seccomp-bpf`: it stops only at the traced system calls) with
   every compile cache off, instead of in the cached executor. That run is the check's run and its
   pass is stored under the whole-tree key like any whole-tree pass. The read-set it touched becomes
   the check's **candidate** in the store, with its provenance (the same `tool`, `commands`,
   `inputs`, `layout` and `date` a manifest carries, plus the commit, the producer and the producing
   binary). Nothing is written to the repository. Cost: one traced run per staleness event. The
   candidate is stored only after the run's pass is: a run with a skipped test, or one that moved
   its inputs, leaves no verdict and no candidate, and counts as an attempt. A check that fails
   under the tracer leaves no candidate and runs once more without it, and that run decides: red,
   the check is red and the marker stays; green, the check cannot be traced and its read-set is
   `refused`. An attempt is counted in the marker before the trace, so a traced run that is killed
   has counted; after two of them the read-set is `refused`. One run traces a check at a time;
   another run that comes meanwhile is an ordinary one. When the tracer cannot run here (no `strace`
   on `PATH`, ptrace refused, a local build, a run inside a `ccid check`) the run is the ordinary
   one, `read-set-measure` reports `unavailable`, and the next executing run tries again.
4. **Prove and clear.** The next miss proves the candidate exactly as a manifest's read-set is
   proven. A pass stores the verdict under its narrowed key with the proof, and then, only when it
   was stored, makes the candidate the check's proven set and clears the marker: **the passing proof
   is the clearing rule** (`read-set-proven`). A failure refuses the measurement (`refused`,
   `read-set-refused`): the tracer missed a read it cannot see, so measuring it again would only
   repeat itself, and neither a proof nor a trace is attempted for that read-set again; a person
   measures the check with `ccid measure-inputs`, whose new `inputs` digest ends the refusal. A
   traced check that lists the repository root narrows like any other; its set says `root_listed`,
   and its key binds the top-level names with their kinds (see `measure-inputs.md`). A traced run
   whose set is empty stores the whole tree as its measured set, which ends the staleness.
5. **Lookup.** A key's read-set is the newest proven set in the store for the check's definition,
   else the manifest's own. A stored set applies only while the manifest still carries the
   measurement it descends from (`base`), only to a check that declares both `cache_inputs` and
   their provenance, and only while it validates as a manifest's would (the definition's digest, the
   list's digest, the layout). A new measurement a person puts on the check, a hand edit of the list
   and an edited check each start over. `verdict-narrowing` reports which set keyed the check
   (`measured`: `manifest` or `store`).

##### A refusal ends with its definition

A check refused into whole-tree mode (its traced candidate failed its proof) is not stuck for good.
The slot names the check's **definition**: its name and identity (declaration and the values of the
declared environment), the git dependency commits of its locks, its toolchain, the build profile
and the verdict epoch, that is every component of the key that is not a tree input. When any of
them changes, the new definition has a slot of its own: the old refusal, candidate and stored set
no longer apply, and the check starts over from the manifest's measured set, proven on its next
miss or found stale again on its own. Nobody has to do anything, and the cost is the one proving
attempt every narrowed miss costs. A person running `ccid measure-inputs` and putting the new
lines on the check remains the other way out (the new `inputs` digest ends the refusal at once).
`read-set-stale` and `read-set-refused` carry the `definition` digest. The files of an old
definition stay in the store, a few hundred bytes each.

Two runs may work on one slot at the same time. Each change is made under the slot's lock and only while the slot
still holds what the run read: the marker that asked for the trace, or the candidate that was tried. A run that ends
later than another one drops its finding (`read-set-superseded`); the verdict it stored stands on its own proof.

The files are read with the verdict record's discipline: a symlink, an oversized or malformed
file, a file that describes another check definition or whose list is not the measured one, and a
file written by a ccid the release channel does not name are ignored, never trusted. Ignoring a
file costs a whole-tree key or a new measurement and cannot make a verdict answer for a tree that
no run proved. Not staleness events, and so measured by a person as before: an edit of the check
(its definition digest changes) and a new top-level entry (the layout changes).

Why a copy and not a tracer: proving the read-set by tracing the run (`strace`, as
`measure-inputs` does) sees the reads that make a system call, but it costs a tenth of the run's CPU and between
one and a half and two times its wall clock, and it needs the compile caches switched off (a
cache hit executes nothing to trace), which on a cold target multiplies the CPU several times.
Building the copy is a few files and one `git commit`: tens of milliseconds, and the compile
caches work as usual.

The optional files a measurement probed for and did not find are part of the read-set: they are in
`cache_inputs` as the path and everything below it, so such a file appearing in a later commit
changes the key (a new top-level entry changes `layout`, and keys the whole tree).

What stays whole-tree even for a narrowed key:

* **The preconditions.** A working tree that differs from the commit, or holds an untracked
  file, outside the read-set is still refused: the check could read it and the key cannot name it.
* **The commit is the one checked out.** The key takes the names of the files from the commit it is
  told (`CI_COMMIT_SHA`, else `HEAD`), and the check sees the files that are there. If the two trees
  differ, or the checkout does not have the commit, the checks run and no stored pass is read or
  written, the executor's included (`verdict-disabled` says so). Trees are compared, not commit ids:
  a snapshot or a restacked commit with the same tree is a hit.
* **The post-run guard.** A verdict is recorded only if, after the run, the whole tree digest is
  unchanged as well as the narrowed one: a check that wrote anywhere in the tree leaves no pass.
* **The lock scan.** Git dependencies are read from every `Cargo.lock` as before.

`ccid cached --plan` and `verdict-record` report the key's `scope` (`read-set` or `tree`).

Residual limit: what the proof does not see is named in [what the run opened](#what-the-proving-run-opened). It also
knows only the run it watched: a check that opens a file on some runs only (by the time, at random) can be proven on
one that did not.

#### The standing fixture for narrowing

The `narrow` check of the operator's `cx3-lfs-test` repository is the standing fixture for verdict
narrowing; keep it as it is. It declares `cache_inputs` (`.ci/**`, `src/**`) and the
`cache_inputs_measured` provenance, next to a `hello` check that stays whole-tree, and it runs on
the same `linux` class as everything else. Its history is the end-to-end proof of each branch of
this section, one `canary:` commit per branch:

* `cache_inputs` without a measured read-set: whole-tree verdict key;
* a file touched outside `cache_inputs`: the verdict key and the moon hash change, the check runs;
* the measured provenance plus a top-level entry the measurement never saw (`layout` differs):
  whole-tree key again;
* that entry removed (`layout` equals the measured one): a new narrowed key;
* a file touched outside the read-set once more: the narrowed verdict answers and the check does
  not run.

A change to the key construction, the read-set proof or the layout rule is not done until the same
sequence has been run against the release under test: push one `canary:` commit per branch and read
the `verdict-narrowing` event of each run. The fixture is a probe, so a change to its check
definition is a change to the evidence; make it deliberately and re-measure with
`ccid measure-inputs`.

### Tool identity

The toolchain is identified by what a tool **is**, not by how it was installed:

| Tool | Identity |
|---|---|
| `rustc`, `cargo`, `rustdoc` (stable and nightly) | `<tool> -vV`: release, commit hash, commit date, host and LLVM version. |
| C/C++ compilers (`cc`, `cxx`, `clang`, `gcc`, …) | `--version` (installation-directory and configure-prefix lines removed) plus `-dumpmachine`. |
| `git`, `bash`, `python3`, `pkg-config`, `node`, `npm`, `deno`, `nix`, `cargo-llvm-cov`, other Cargo subcommands | the tool's `--version` output. |
| any other declared `cache_tools` entry | the declared argv verbatim (`cache_tools` names the version query: `["go", "version"]`, `["pdfinfo", "-v"]`). A bare program name falls back from `--version` to `-v`, so tools that only answer `-v` (poppler's `pdfinfo`, `pdftotext`) still get an identity. |
| `rustup` | **not part of the key.** It only dispatches to a selected toolchain and compiles nothing. The compiler rustup selects is keyed by its own semantic identity, so a rustup update that changes no compiler release changes nothing a build sees. A declared `rustup` probe is likewise not a build input. |

An upstream rustup install, a distribution package and a Nix package whose binaries are
patchelf'd therefore agree when they are the same release with the same target. A different
release, commit or target still changes the key.

### Declared environment

`SEMANTIC_ENV` and `cache_env` are hashed by value, except that path lists
(`LD_LIBRARY_PATH`, `LIBRARY_PATH`, `PKG_CONFIG_PATH`, `PYTHONPATH`, `NODE_PATH`, `CPATH`,
`C_INCLUDE_PATH`, `CPLUS_INCLUDE_PATH`, `CMAKE_PREFIX_PATH`) are normalised first:

* entries inside the checkout are build state; the tree digest already names the source,
* entries inside the producer's Cargo target or any `target/<profile>` directory are build
  outputs,
* entries under the selected Rust toolchain's `lib` trees are locators for libraries whose
  release the semantic toolchain identity already names.

Empty and duplicate entries are removed; order is preserved, so a genuinely different library
search path still changes the key. This is what lets a land gate that inherited its own xtask
`LD_LIBRARY_PATH` and a CI runner that did not agree when the actual build inputs are equal.

Per-run scheduler and systemd state (`FORGEJO_*`, `ACTIONS_*`, `RUNNER_*`, `GITHUB_*`, `CI_*`,
`INVOCATION_ID`, `JOURNAL_STREAM`, `SYSTEMD_EXEC_PID`, `*_PRESSURE_*`, `nix-shell` attributes)
is never keyed. `STATE_DIRECTORY` and `RUNTIME_DIRECTORY` are never keyed either, even when a
check declares them: systemd's per-unit directories name a producer's process state, so the
unit layout can never split the ledger. `GIT_CONFIG_*` `url.*.insteadOf` rewrites are forwarded to cached work as plumbing
so a land can serve unpushed commits from mirrors; they are not keyed, because the resolved
commits they lead to are. `RUSTC_WRAPPER`, a plain `CC`/`CXX` selector (its compiler's identity is
keyed through the toolchain; a selector that carries flags is keyed verbatim) and the presentation
locale (`LANG`, `LC_ALL`, `TZ`) are plumbing too — a compiler cache, a cache wrapper in front of
the same compiler, or a locale changes how a result is produced or presented, not whether the check
passes — so a runner with `kache-corbet`/`sccache-corbet cc`/`en_US.UTF-8` and a workstation with
`C.UTF-8` still share verdicts. A check that really depends on one declares it in `cache_env`.

A `commands` check gets the caller's other ordinary variables in every run, declared or not, and an undeclared one is in no
verdict key. A script that skips its slow half when `QUICK=1` is set passes on a machine that sets it, and that pass answers
where it is not set. Declare such a variable: `cache_env = ["QUICK"]`.

`fleet = true` on a check adds `CCID_FLEET_DIGEST` (the SHA-256 of the release channel's
canonical fleet data) to its `cache_env` when the manifest is loaded, so its verdict and its moon
task are keyed by the fleet data it reads and an edit of that data misses once. The data's
location (`CCID_FLEET_FILE`) and a runner's extra forge host spellings (`CCID_FORGE_HOSTS`) are
never keyed. A check without the field keys exactly as before;
see [fleet data](fleet.md).

### On a runner and elsewhere

A test can read `CI`, `ACT`, `GITHUB_ACTIONS`, `FORGEJO_ACTIONS` or `GITEA_ACTIONS` and do something
else where it is set. Every key therefore holds these five, declared or not: a pass made on a runner
and one made elsewhere never share a key.

A runner also reuses only what a runner ran. A check that computes the same in both places says so:

```toml
[checks.test]
kind = "cargo"
cache_portable = true
```

On a runner, such a check asks its own key and then the key that a run without the markers stores,
and accepts a pass from a lane. The executor's own result cache is kept apart in the same way: it is
asked for something else on a runner than elsewhere, portable or not, because it keys none of the
markers for a cargo check.

A manifest with `cache_portable` needs a ccid that knows the field, so it lands after the release
channel names one.

No check is portable unless it says so, cargo checks included. That could be the default only if the
key held everything that can change the outcome and the check provably never saw a runner, and
neither holds:

* The key holds the releases of rustc and cargo (and of `cc`, `c++` and the linker where `CC`,
  `CXX` or `CI_LINKER` name them), the check's declaration with its features and flags, the declared
  environment and `CARGO_PROFILE_*`. It holds no identity of the system the check ran on: not the
  default linker and C compiler, not system libraries and their pkg-config data, not the other
  programs a test runs, not a Cargo configuration outside the tree.
* Nothing isolates a cached check. Its environment is cleared, but it can use the network and read
  paths outside its tree, and ccid does not see that it did.
* No run ignores the stored verdicts on a schedule, and a verdict has no age limit.

The default needs cargo checks run in a declared package set or image whose identity is in the key,
with the network off and only the tree and the caches mounted, and a scheduled full run. A
repository that declares a check portable vouches for these itself. A gate that shares such a pass runs the check with none
of the five markers, or with the ones the runner sets: a pass made with only some of them (`CI=true` alone) is kept
under a key no runner asks for.

What helps without it is on one machine. A gate that runs the jobs there may keep its own record of a
pass and not run them again while everything the run rests on is unchanged. Such a record belongs to
that gate: it is no verdict, ccid neither writes nor reads it, and it counts nowhere else.

### Skipped tests

A test that finds something missing and returns early ends as passed. A stored pass would then stand
for a run that tested nothing, so **a run in which a test was skipped is never kept as a verdict**
(`verdict-skipped` says why and lists the lines, a `CCID_SKIPS` line naming its test), and the
executor cache does not answer with it: a replay whose restored receipt names a skip, or does not say, is refused
(`replay-refused`) and the check runs, in the same checkout or a fresh one. ccid
learns of a skip in two ways:

* the check is given `CCID_SKIPS`, a file to which a test appends one line, `<test>: <why>`;
* the lines of the check's output that say so are collected: a line that holds `skip`, `skipped` or
  `skipping` as a word of its own, wherever in the line (`SKIP: no key`, `CRATE_URL unset: skipping the live test`,
  `no grim: skipped`, `OK (skipped=2)`). Not a notice: the exact reports of zero (`0 skipped`, `0 tests skipped`,
  `skipped=0`, `skipped: 0`, `skipped="0"`, node's `# skipped 0`, bun's `0 skip`), a name, path or flag that holds the word, ccid's own events,
  cargo-nextest's summary and the source lines a compiler quotes; of a libtest result line only what follows the test's
  name counts. The rule leans wide: a line taken for a notice costs a run, a missed one makes a pass out of nothing. In
  a run that is recorded, libtest and cargo-nextest are told to show what passing tests print
  (`RUST_TEST_NOCAPTURE`, `NEXTEST_SUCCESS_OUTPUT`), or the line would be lost.

A caller that keeps its own record of passes (a gate that runs the jobs itself) sets `CCID_SKIPS` to a file of its own.
Its run is watched like a recorded one, the checks still get ccid's file, and every line that says a test was skipped is
added to the caller's, however the check was answered; a check that cannot say is added as such. The caller's path has
to be a plain file.

Output is watched on unix only, so a run elsewhere leaves a verdict for none of its checks.
The `check-success` event carries `skips: {known, skipped}`. A run cannot say when the file at
`CCID_SKIPS` is gone or is no plain file at its end, when a line was longer than 64 KiB, or when a
process left behind held the output open; with `known` false and nothing said it leaves no verdict
either. A replay that was refused is run again as an ordinary run of the executor, so a clean run is
stored like any other. Tests left out on purpose, `#[ignore]` or a filter, are not skips. What ccid
cannot see is a test that returns early and says nothing, an output that does not name what it
skips (`go test` without `-v`, `pytest -qq`, node's dot reporter, libtest without `--nocapture`; a
test deno or libtest calls "ignored" was left out on purpose), and a `nix` check, which prints a build's log only when it builds: a second run of the same
derivation says nothing.

A repository that wants its passes reused gives such a test what it needs, or marks it `#[ignore]`
and runs it where it has it.

## The record

One JSON file per key: `<CCID_RESULT_CACHE>/verdicts/<key>.json`.

| Field | Meaning |
|---|---|
| `schema` | Record schema (`3`). |
| `key` | The key above. |
| `components` | The exact components; they must hash to `key`, or the record is refused. |
| `commit` | The commit the tree came from (provenance only). |
| `repository` | Canonical repository path (`owner/name`), provenance only. Scheme, user, host, port and `.git` are stripped: `git.example`, `forge.example`, `forge.example.internal` and the in-cluster service name are transport aliases of the same repository, and the tree digest names the content. |
| `result` | `success` or `failure`. **Only `success` is ever accepted.** |
| `producer` | `lane` or `ci`, plus free-form identity (host, lane, pipeline URL). Provenance only. |
| `tool` | The producing ccid binary: SHA-256 of its bytes and the source revision compiled into it. |
| `started_at`, `finished_at`, `duration_seconds` | Unix seconds. |
| `proof` | Present exactly when the key is narrowed: `{method, files, of}`, the evidence that the run that stored the record passed in a copy holding `files` of the tree's `of` files. |

Records are written atomically under a per-key lock. A pass wins over a failure forever: two
producers that agree on the key agree on the result, and a later failure never erases a pass. A
**success from a different producing binary may refresh the record** (same key and components,
new `tool`/provenance/timestamps). Without that, after a channel bump the previous channel's
record would be refused as foreign and the run that recomputes could never leave a record the
new channel accepts — every later run would miss forever. New records are
group-readable/group-writable when the store is group-writable (`0660`, store mode `2775`).

A verdict does not depend on moon. A check that may be cached and runs plain because moon is missing or fails cmnp's
contract probe gets the environment its moon task would have had, and its pass is recorded like any other. Opt-outs,
`--force`, a dirty tree, and the other reasons for running uncached leave no record. A CI job says once, as a
`::warning::` line, when a cacheable check runs uncached.

## Acceptance (CI)

A lookup is a **hit** only when all of this holds:

1. the record parses, validates, and its `components` are *exactly* equal to the components
   computed now — never a partial match;
2. `result` is `success`;
3. the producing binary is on the release channel: `CCID_CHANNEL_FILE` names its
   `revision` + `sha256` (any class), or names it in `trusted`, `trusted_for` is the channel's `default`
   revision and the reading binary is that `default` release (see [Trusted earlier releases](#trusted-earlier-releases)); when no channel file
   is provisioned, CI accepts only the binary it is running — the workflow verified that binary
   against the channel before exec;
4. when the check declares `cache_outputs`, every declared output is present in the content store
   and restores byte-for-byte into its declared path (see [Outputs](#outputs)). A pass whose
   outputs cannot be restored is a **miss**, never a hit with missing artefacts.

On a runner, a record whose `producer` is a lane counts only for a check with `cache_portable`
([On a runner and elsewhere](#on-a-runner-and-elsewhere)).

A lane accepts a fully matching record from the channel release it fetched. Anything else is a
**miss** (recompute) or **invalid** (a tampered/foreign record; never a pass). The store alone
never decides what a channel runs.

## Trusted earlier releases

A channel bump would otherwise make every check of every repository recompute once, though most bumps change nothing a
verdict depends on. The channel's `trusted` member lists the earlier releases whose records the `default` release still
accepts. It is **derived, never typed**: an earlier release from the channel's `previous` list is in it when
`VERDICT_EPOCH` is the same and none of the files `verdict_sources.toml` names (the verdict key, input measurement and
narrowing, what a check sees and restores, how it runs and exits, the lock that pins the measuring crates, and cmnp's
source at the pinned revisions; a directory there counts with every file under it) changed between its revision and
`default`'s. `trusted_for` names the `default` revision the list was derived for: a binary applies the list only while
the two are equal, so a bump that kept an old list admits nothing from it, and the channel test checks the pair even in a
shallow checkout. A change that leaves every key and verdict as it was can be stated there per commit and file
(`[[unchanged]]`, with the reason the reviewer reads); without it the change counts and the earlier release recomputes.
The channel test recomputes the list from the checkout's history and fails on a difference
(`CCID_BLESS_CHANNEL_TRUST=1` writes it; `CCID_CMNP_REPO` names a cmnp clone when the pin moved); a shallow checkout
cannot decide and skips. A canary class reads only the releases the channel names now.

## Resolution before keying

A repository's lock pins its own fleet's crates on a branch (`?branch=main`), and every build
should use the newest main of them. ccid floats them once per run, before any key, and never in
the checkout: the content a verdict or a moon task is keyed on stays the committed content
(HR1), and only the selected first-party packages move (HR2). There is no in-check float any
more: a check that rewrites its own lock is exactly what makes both caches skip.

- **Selection.** Every package of every lock of the committed tree (HEAD's tree, or the files of
  an export; `fuzz/`, `target/`, `node_modules/`, `vendor/` excluded) whose source is a git URL
  with `branch=` and that the fleet data (`CCID_FLEET_FILE`, `docs/fleet.md`) classifies as
  first-party: under a canonical owner prefix or a legacy alias, with every `forge_hosts`
  spelling (and the runner's `CCID_FORGE_HOSTS`) read as the one forge. The repository's own
  URL (`CI_REPOSITORY_URL`) is never consulted, so a CI checkout through an internal host name
  and a land through the public one select the same packages. A lock that tracks a branch while
  no fleet data is available is an error (exit 2, naming `CCID_FLEET_FILE`), never a silent
  "nothing to float". A repository without a branch-tracking git package floats nothing, needs
  no fleet data, and keys and runs exactly as before.
- **Heads first.** Before anything is copied, ccid asks every distinct address and branch of the
  selected packages for its head (`git ls-remote`, side by side, in the environment Cargo gets,
  never prompting). A package whose lock pins that head has nothing to float. When that holds for
  all of them, the committed locks are the resolution: no copy, no Cargo, no package-cache lock.
  A question that gets no answer counts as a moved head, so Cargo decides and reports its own
  error. The `float-resolve` event and `ccid float` name `heads_asked` and `heads_moved`. A
  committed lock that no longer fits its manifests is repaired only when a head has moved.
- **Resolution in a copy.** The checkout's content (the files a stable source copies) is copied
  into a fresh resolution stage under ccid's scratch. There, per lock directory, ccid first
  replaces only the commit behind `#` of every moved source (in `source` lines and in dependency
  lists) — and only when every moved package of that lock was answered, never for some of them
  alone — and lets Cargo judge that lock unchanged with `cargo update --workspace --locked`: it
  refuses any lock that would need a change (a moved package whose version field or dependency
  list changed included), and downloads only index entries — `cargo metadata --locked` was
  measured to additionally download every crate file. Any failure of that judge falls back to exactly
  `cargo update -p <git+url?branch=…#name@version>` for the packages whose head moved, with the
  lock's own URL spelling: never a bare `cargo update`, never `-p` of a third-party package.
  The fallback reports a real network or access error itself, so no wording of the refusal has
  to be matched. In the fallback the committed lock is put back byte for byte before
  `cargo update -p` runs, and its result stands as Cargo wrote it — no second judgement
  and no edges are put back; Cargo may still re-choose edges of foreign packages there,
  as before. A third-party entry that differs
  at the end is listed by the `float-resolve` event (`third_party`). Cargo comes from `PATH`,
  the network and any `url.*.insteadOf` routing from the environment, as before.
- **The resolution** is the resolved bytes of every lock, the commit of every git package they
  pin (`<lock path>:<package>:<url>`), and a digest: sha256 of the canonical JSON
  `{"commits": …, "locks": {<path>: <sha256 of the bytes>}}`. It covers the lock bytes, not only
  the commits, because a forced third-party version depends on the registry at resolution time.
- **Keys.** The verdict key's `git_dependencies` is the resolution's commit map; `tree` stays the
  checkout's committed content. The digest is set as `CCID_GIT_RESOLUTION` and appended to the
  `cache_env` of every selected check (after the fleet digest), in the declaration the verdict
  identity hashes and in the one cmnp's moon task hashes alike, so both caches key the exact
  locks the checks build. Nothing floated: nothing is appended, and the keys are those of a
  repository without a float.
- **Execution in a stage.** Every check of a floated run runs in the stable staged copy of the
  checkout (`<target>/.ccid/source-v1`, one path per target, so compile fingerprints stay
  stable) with the resolved locks overlaid. When the checkout is a repository, the stage gets a
  private repository that borrows the checkout's objects (`objects/info/alternates`), HEAD
  detached at the checkout's commit and the index read from its tree: `git ls-files` lists the
  committed tree and `git rev-parse HEAD` prints the real commit. Nothing is registered in the
  checkout's `.git`. Declared `cache_outputs` are copied back to the checkout afterwards.
  Undeclared files a check writes stay in the stage and are discarded with it.
- **Hand-over to a child.** The parent writes the resolved locks into its scratch and passes
  `CCID_RESOLVED_LOCKS=<dir>` (plumbing, never a key input) with `CCID_GIT_RESOLUTION`. A child
  run (a moon task, the uncached route, a nested selection) overlays exactly those files after
  recomputing their digest; a mismatch, or a digest without its locks, is refused (exit 2). A
  child never resolves again, and a moon task keyed without a float floats nothing. Checked
  programs never inherit the two variables. cmnp forwards `CCID_RESOLVED_LOCKS` to moon tasks as
  plumbing, like `CCID_FLEET_FILE`; the digest reaches them as declared environment.
- **The uncached path** (`ccid check` without `CCID_RESULT_CACHE`) floats and stages the same
  way, so every CI job builds against the newest owned mains.
- **Lanes and fixture builders** call `ccid float [--repo .] --into DIR`: the resolution only. It
  writes the resolved locks under `DIR` at their relative paths and prints one JSON line
  `{"packages", "heads_asked", "heads_moved", "digest", "commits", "third_party"}`; it never writes the repository and refuses
  a `DIR` inside it.

When keying is impossible — missing tools, a working tree modified outside `Cargo.lock`, an
untracked file the check could read — the verdict layer is disabled for that run
(`verdict-unavailable` / `verdict-disabled`) and the check still runs. It never guesses. A
declared output left in the checkout by an earlier run is evidence the check produced, not an
input it reads: it never disables a later lookup. An undeclared untracked file still refuses the
key. A float that cannot run (no fleet data for a branch-tracking lock, Cargo failing) fails the
run (exit 2), like the in-check float before it.

After a successful check, the checkout's inputs are re-read; a check that wrote the checkout's
tree or locks writes no record, and neither does one whose run reports that it rewrote the
staged locks (`float-locks-moved` in its receipt).

## Outputs

A hit skips the ordinary cached transaction, so it also skips moon's output hydration. The
declared `cache_outputs` are therefore stored beside the verdict store:

```text
CCID_RESULT_CACHE/
  verdicts/<key>.json              the verdict record
  outputs/
    blobs/<sha256>                 file bytes, or a deterministic tar of a directory
    verdicts/<key>.json            the output index, named by the SAME verdict key
    prune.stamp                    last retention pass
```

* **Content-addressed.** Each declared output becomes one blob named by the SHA-256 of its
  bytes; identical reports across runs, checks, repositories and branches share one blob. A
  directory becomes a deterministic tar (sorted entries, zero mtime/uid/gid, explicit 0644/0755)
  so the same tree always produces the same digest.
* **Complete before the verdict.** A producer stores every blob and the index first, and writes
  the verdict record only after that transaction succeeds. A declared output that is missing,
  a symlink, a special file or larger than the store bound leaves **no verdict**: the check
  itself may still pass, but the next run recomputes instead of hitting an unrestorable pass.
* **Restore is the hit.** A hit reads the index, verifies every blob digest, and installs each
  output into its declared path (files atomically, directories by staged swap). If the index is
  absent (a record from an older release), a blob is missing or corrupt, or the restored bytes
  differ, the lookup becomes a miss and the check runs. After the restore the job sees exactly
  what a real run left: `coverage.json`, `coverage.lcov`, `coverage.txt`, ... are archived or
  uploaded unchanged.
* **Safety.** Outputs must be plain repository-relative paths, never `../`, absolute, a
  generated/operational directory (`.git`, `.ccid`, `.moon`, `target`, `node_modules`) or
  tracked source input. Directories may not contain symlinks or special files. The store is
  bounded at 64 MiB per output and 256 MiB per declared set.
* **Retention.** The newest output set per repository+branch is always kept, plus a bounded
  window of `8` older sets (nine in total). Only `outputs/` is pruned:
  unreferenced blobs are garbage-collected after a one-hour grace period so a producer cannot
  lose a blob between writing it and publishing its index. Verdict records, the moon cache and
  every other cache are never touched. A coverage set is a few megabytes, so the window is tens
  of megabytes per repository+branch.
* **Provenance only.** The branch in the index comes from `CCID_BRANCH`, otherwise the CI branch
  variables, otherwise `HEAD`; it groups retention and is never part of the verdict key.

## Coverage

Coverage is a check like any other. A repository that declares its coverage work in a check (or
in the `verify` check that contains it) gets one verdict per tree, with the same key components as
every other check: the tree content, the resolved dependency commits, the **semantic release of the nightly
compiler and `cargo-llvm-cov`** the check declares in `cache_tools`, the profile and the declared
environment. A nightly toolchain update therefore changes the key exactly once, and an unchanged
tree is never instrumented twice. The declared coverage reports are in the output store above, so
a later nightly run restores the identical reports without a second full build.

## Producing, planning, inspecting

* `ccid cached --check <name>` — look up, then run the ordinary cached transaction on a miss and
  record a success. Events: `verdict-plan`, `verdict-inspect`, `verdict-record`,
  `verdict-skipped`, `verdict-disabled`, `verdict-unavailable`, `verdict-narrowing`,
  `verdict-outputs-stored`, `verdict-outputs-restored`, `verdict-outputs-prune`. A hit restores the declared outputs and
  emits a `cache-check` with `status: cached` and `computed: 0`, and leaves the declared receipt
  (`<check>.jsonl`).
* `ccid cached --check <name> --plan` — print each check's verdict and its bypass reason (a
  declaration opt-out or a purity-scan finding such as a network tool) without running anything.
  A pass whose stored outputs are absent reports `miss` and the missing set.
* `ccid cached --check <name> --plan --require-hit` — the same plan, and the exit status is 0 only when EVERY selected
  check has a verdict hit for the checked-out tree (an uncached check, a miss or an unavailable key fails). It runs
  nothing: the land gate's "is this tree already verified" lookup, without a second ref per tree.
* `ccid job-run --local --source <dir> --sha <commit>` — run exactly CI's declared job against an
  existing export of the commit. This is the land gate's producer entry point; it uses the same
  job plan, environment, adapter check and command as `ccid job-run` on a runner.
* `CCID_VERDICT_DEBUG=1` — emit a `verdict-debug` event with the exact `check_identity` input
  (declaration and normalised declared environment) and the toolchain digests beside the key.
  Values are the declared build environment; the switch is off unless a producer asks for it.
  When two producers disagree, this prints what they disagree on instead of guessing.

## Store operation

`CCID_RESULT_CACHE` is provisioned by the runner (CI) or the operator (land gate). The
`verdicts/` and `outputs/` directories are created on first write with mode `2775`; records,
indexes and blobs are `0660` when the store is group-writable. Both producers must be in the
store's group. Records are immutable in practice; a corrupted, symlinked or oversized record or
index is refused, never parsed as a pass, and a corrupted blob is never restored. Retention is
automatic and idempotent; there is no operator step that can delete another cache.
