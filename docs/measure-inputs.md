# Measured check inputs (`ccid measure-inputs`)

A check whose key covers the whole tree reruns for every commit: a change to a README, a licence or
a CI file reruns the test battery. `cache_inputs` narrows a check's key to the files it depends
on. A guessed list is a false skip waiting to happen (a test that asserts a directory exists, a
build script probing for an optional file, a linter that looks for its configuration), and a false
skip is worse than a slow run. So the list is measured:

```
ccid measure-inputs --check verify [--repo .] [--depth 1] [--strace strace] [--no-verify]
```

## Method

1. **Trace.** The check runs uncached (`ccid check`, without `CCID_RESULT_CACHE`) under
   `strace -ff -y -v`, with compile-cache wrappers removed from the environment (a cache hit would
   hide the compiler's reads). The check must pass on the full tree.
2. **Only the check's processes.** A process counts from the `execve` whose environment carries
   `CCID_TARGET_LOCK_HELD` (set by `ccid check` for every command it runs), and so do its
   descendants. ccid's own work around the check (keying, staging the tree, the float) is not an
   input of the check. Paths in the staged copy `ccid check` may run in
   (`$CCID_TARGET_LOCK_HELD/.ccid/source-v1`) map back to the checkout.
3. **Observations.** Every path inside the checkout that such a process opened, stat'ed, listed,
   executed, read as a link, changed into, or probed and did not find. `-y` names each descriptor's
   path, including the working directory of a relative call, so relative paths resolve exactly.
   Tool state (`.git`, `.ccid`, `.moon`) and the check's declared `cache_outputs` are not inputs,
   and neither is a missed linker/loader probe (`-l…`, a `lib*.so` soname, `glibc-hwcaps` or
   `tmpfs` looked up at the top level): those depend on the machine's toolchain, not on the check,
   whereas a missed configuration file is kept, since its creation can change the build.
4. **Generalisation** (`--depth 1`): each observation becomes the top-level entry it lies under. A
   top-level file is itself, anything below a directory is `<dir>/**` (so a new file in a directory
   the check already reads is covered), and a top-level name looked for and not found is both
   `<name>` and `<name>/**`. A check that lists the repository root (a package manager looking for
   its workspaces does) sees every top-level name and its kind, but no content: the provenance then
   carries `root_listed = true`, and its `layout` binds every top-level name together with its kind
   (directory, file, executable, link, submodule), so a name or kind that changes keys the whole
   tree. What the check stats, probes, opens or reads after the listing is observed on its own and
   is an input like any other read. `.ci/**` is always included.
5. **Verification.** The check runs again in a copy of the checkout that holds only the files the
   globs select (git's own pathspec matcher, the one the key uses). A failure there means the trace
   missed something (for example a read by a daemon that was already running) and the result is
   refused (exit 1).

The command prints one JSON line with the `cache_inputs` line to put on the check, followed by the
provenance that lets the verdict key narrow to it; it writes nothing to the repository:

```
cache_inputs = ["src/**", "Cargo.toml", ".ci/**"]
cache_inputs_measured = { tool = "<ccid source revision>", commands = "<sha256>", inputs = "<sha256>", layout = "<sha256>", date = "2026-11-13" }
```

* `tool`: the full source revision of the ccid that measured (a local `unversioned` build prints
  its provenance but the key refuses it);
* `commands`: the digest of the check's definition as measured (everything the check declares
  except `cache_inputs` and `cache_inputs_measured`), so an edited check is keyed on the whole
  tree until it is measured again;
* `inputs`: the digest of the `cache_inputs` list printed above (sorted, de-duplicated), so a
  list edited by hand afterwards is not taken for the measured one;
* `layout`: the digest of the committed tree's top-level entry names, so a top-level entry the
  measurement never saw invalidates the narrowing;
* `date`: provenance for a reader; it never expires.

Measure on a clean checkout of the commit (the layout is the committed tree's). The key mechanism
adds every lock and ecosystem manifest, and everything under `.ci/`, to a narrowed declaration on
its own.

## What no list of paths covers

One kind of check is measured as the whole tree, and nothing narrows:

- **A check that opens an object or a pack of git's, or a file of git's own that this rule does not know.** `git show`,
  `git describe` and `cargo package` do. Such a check may have read any tracked file. What opening a repository reads
  (`HEAD`, `config`, `info/exclude`), the index (`git ls-files`; cargo, for a package with a build script) and the
  references do not count: [the names of all files](verdicts.md#the-names-of-all-files) are in every narrowed key, and the
  commit id a reference holds is in no key at all. A pack that was only stat'ed was not read; cargo looks at the packs
  that way when it takes the index. The directories asked about are the checkout's, a worktree's own and common one, the
  staged copy's, and those of the repositories whose objects this one borrows (`clone --shared`).

What a program does through an `io_uring` makes no system call, so no trace shows it. The tracer therefore refuses a ring
(`ENOSYS`, as a system without one does), and a program that can do without, as Node can, makes system calls instead. A
check with a program that cannot fails here, and the message names the ring: it has no measured read-set and keys the whole
tree. When the verdict store measures by itself, such a failure decides nothing, the check runs once more without the tracer.

## Limits

- `cache_inputs` alone narrows nothing. The shared verdict store keys the measured
  read-set only for a check that also carries `cache_inputs_measured` and whose provenance still
  holds (see [narrowed keys](verdicts.md#narrowed-keys)); any other check keys the whole tree.
- The measurement holds for the tree it was taken on, and a verdict never inherits it: the run
  that stores a narrowed verdict executes the check in a copy of the tree that holds only the
  read-set, and a failure there (a check that started reading a file the measurement never saw)
  keys the pass on the whole tree and reports `remeasure`. The verdict store then
  [measures the read-set again](verdicts.md#re-measuring-a-stale-read-set) by itself: one traced
  run of the check (the tracer of this command, `--seccomp-bpf`) whose read-set the next proof
  confirms; nothing is written to the repository. Measure by hand after a structural change
  (a new top-level entry changes `layout`, and keys the whole tree), an edit of the check, or a
  measurement the store refused.
- A `kind = "nix"` check keys every file anyway.
- strace slows the check down considerably: measure on a workstation, not in a job.
