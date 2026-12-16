# Changelog

## Unreleased

- Forgejo jobs can declare read-only ssh fetch keys with a job-level
  `fetch_keys = ["READ_KEY"]` and a top-level `known_hosts = ["[git.example.test]:2222 ssh-rsa ..."]`
  list. Each name is an Actions secret holding the base64 of an OpenSSH
  read-only deploy key; `ccid job-run` decodes it into a 0600 file in a 0700
  directory under the job's temp directory, writes `known_hosts` beside it,
  sets `GIT_SSH_COMMAND` with `IdentitiesOnly=yes` and
  `StrictHostKeyChecking=yes`, removes the `CCID_FETCH_KEY_*` variables from
  the command environment, and fails naming a missing or empty secret before
  the command runs. Host keys are never accepted on first use. `fetch_keys` is
  refused on Crow, remote and other non-Forgejo jobs, and `secrets` remains
  refused on Forgejo jobs. The decoded key file remains readable by the job's
  own commands; that is the accepted cost. Cargo needs
  `net.git-fetch-with-cli = true` so Git uses `GIT_SSH_COMMAND`.
- Render adds `CCID_FETCH_KEY_<NAME>: ${{ secrets.<NAME> }}` to the
  `ccid job-run` step of a job that declares `fetch_keys`; jobs without
  `fetch_keys` render byte-for-byte as before.
