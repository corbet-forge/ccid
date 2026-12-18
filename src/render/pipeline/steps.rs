//! Steps both pipeline workflows share: the source without a kept credential, a step that runs the repository's code, the
//! hand-over of files between jobs.

use super::yaml::{Role, Step};

pub(super) const PUSH_MAIN: &str =
    "${{ github.event_name == 'push' && github.ref == 'refs/heads/main' }}";

/// A step that runs the repository's code: no variable that can hold a credential survives into it.
pub(super) fn strip_credentials(command: &str) -> String {
    format!(
        "set -eu\n\
         # This step runs the repository's code. Nothing that can hold a credential reaches it: every variable named like one is removed first.\n\
         for name in $(env | sed -n 's/^\\([A-Za-z_][A-Za-z0-9_]*\\)=.*/\\1/p'); do\n  \
         case \"$name\" in\n    \
         *[Tt][Oo][Kk][Ee][Nn]*|*[Ss][Ee][Cc][Rr][Ee][Tt]*|*[Pp][Aa][Ss][Ss][Ww][Oo][Rr][Dd]*|*[Cc][Rr][Ee][Dd][Ee][Nn][Tt][Ii][Aa][Ll]*|*[Pp][Rr][Ii][Vv][Aa][Tt][Ee]_[Kk][Ee][Yy]*|*[Aa][Pp][Ii]_[Kk][Ee][Yy]*) unset \"$name\" ;;\n  \
         esac\n\
         done\n\
         {command}\n"
    )
}

/// The source of the commit, fetched with the job token passed to ONE git command: nothing is written to the repository's
/// configuration, so no later step finds a credential in `.git` (the equivalent of `persist-credentials: false`).
pub(super) fn source_step() -> Step {
    Step::run(
        "Fetch the source without keeping a credential",
        Role::Fetch,
        "set -eu\n\
         git init --quiet .\n\
         git remote add origin \"${{ github.server_url }}/${{ github.repository }}.git\"\n\
         fetch() { git -c \"http.extraHeader=Authorization: token $CCID_FORGE_TOKEN\" fetch --quiet --depth 1 origin \"${{ github.sha }}\"; }\n\
         # A runner may route the fetch to a local copy of the repository (its own git configuration); the copy can lag the push, or not hold a new repository yet. Ask it again, then the forge itself (same commit id, so the same verification).\n\
         fetched=\n\
         for attempt in 1 2 3; do\n  \
         if fetch; then fetched=1; break; fi\n  \
         [ \"$attempt\" -lt 3 ] && sleep 5\n\
         done\n\
         if [ -z \"$fetched\" ]; then\n  \
         echo \"local copy lacks ${{ github.sha }}, fetching from the forge\" >&2\n  \
         for attempt in 1 2 3; do\n    \
         if GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_COUNT=0 fetch; then fetched=1; break; fi\n    \
         [ \"$attempt\" -lt 3 ] && sleep 5\n  \
         done\n\
         fi\n\
         [ -n \"$fetched\" ] || { echo \"cannot fetch ${{ github.sha }}\" >&2; exit 2; }\n\
         GIT_LFS_SKIP_SMUDGE=1 git checkout --quiet --force --detach FETCH_HEAD\n\
         if git show FETCH_HEAD:.gitattributes 2>/dev/null | grep -q 'filter=lfs'; then\n  \
         git lfs install --local --skip-smudge\n  \
         git -c 'credential.helper=!f() { echo username=x-access-token; echo \"password=$CCID_FORGE_TOKEN\"; }; f' lfs pull origin\n\
         fi\n\
         git clean --quiet -ffdx\n"
            .to_owned(),
    )
    .env("CCID_FORGE_TOKEN", "${{ github.token }}")
}

pub(super) fn upload(name: &str, artifact: &str, path: &str) -> Step {
    Step::uses(
        name,
        "actions/upload-artifact@v3",
        vec![
            ("name".into(), artifact.to_owned()),
            ("path".into(), path.to_owned()),
            ("if-no-files-found".into(), "error".into()),
        ],
    )
}

pub(super) fn download(name: &str, artifact: &str, path: &str) -> Step {
    Step::uses(
        name,
        "actions/download-artifact@v3",
        vec![
            ("name".into(), artifact.to_owned()),
            ("path".into(), path.to_owned()),
        ],
    )
}
