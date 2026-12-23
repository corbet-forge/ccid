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
    fetching_step(false)
}

/// [`source_step`] for a job of a release: the whole history of the commit and every tag. A repository may name or check its
/// version from them, and a check that cannot see them is skipped or answers wrongly; the step fails instead when it cannot
/// have them. The tags come from the forge itself: a runner's local copy can lag behind.
pub(super) fn release_source_step() -> Step {
    fetching_step(true)
}

fn fetching_step(history: bool) -> Step {
    let depth = if history { "" } else { "--depth 1 " };
    let commit = if history {
        "${{ github.sha }}"
    } else {
        "FETCH_HEAD"
    };
    let whole = if history {
        "forge() { GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_COUNT=0 git -c \"http.extraHeader=Authorization: token $CCID_FORGE_TOKEN\" fetch --quiet \"$@\" origin \"${{ github.sha }}\" '+refs/tags/*:refs/tags/*'; }\n\
         unshallow=\n\
         [ \"$(git rev-parse --is-shallow-repository)\" = false ] || unshallow=--unshallow\n\
         tagged=\n\
         for attempt in 1 2 3; do\n  \
         if forge $unshallow; then tagged=1; break; fi\n  \
         [ \"$attempt\" -lt 3 ] && sleep 5\n\
         done\n\
         [ -n \"$tagged\" ] && [ \"$(git rev-parse --is-shallow-repository)\" = false ] || { echo \"cannot fetch the whole history and the tags of ${{ github.sha }}: a release does not go on without them\" >&2; exit 2; }\n"
    } else {
        ""
    };
    Step::run(
        "Fetch the source without keeping a credential",
        Role::Fetch,
        format!(
            "set -eu\n\
         git init --quiet .\n\
         git remote add origin \"${{{{ github.server_url }}}}/${{{{ github.repository }}}}.git\"\n\
         fetch() {{ git -c \"http.extraHeader=Authorization: token $CCID_FORGE_TOKEN\" fetch --quiet {depth}origin \"${{{{ github.sha }}}}\"; }}\n\
         # A runner may route the fetch to a local copy of the repository (its own git configuration); the copy can lag the push, or not hold a new repository yet. Ask it again, then the forge itself (same commit id, so the same verification).\n\
         fetched=\n\
         for attempt in 1 2 3; do\n  \
         if fetch; then fetched=1; break; fi\n  \
         [ \"$attempt\" -lt 3 ] && sleep 5\n\
         done\n\
         if [ -z \"$fetched\" ]; then\n  \
         echo \"local copy lacks ${{{{ github.sha }}}}, fetching from the forge\" >&2\n  \
         for attempt in 1 2 3; do\n    \
         if GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_COUNT=0 fetch; then fetched=1; break; fi\n    \
         [ \"$attempt\" -lt 3 ] && sleep 5\n  \
         done\n\
         fi\n\
         [ -n \"$fetched\" ] || {{ echo \"cannot fetch ${{{{ github.sha }}}}\" >&2; exit 2; }}\n\
         {whole}\
         GIT_LFS_SKIP_SMUDGE=1 git checkout --quiet --force --detach {commit}\n\
         if git show {commit}:.gitattributes 2>/dev/null | grep -q 'filter=lfs'; then\n  \
         git lfs install --local --skip-smudge\n  \
         git -c 'credential.helper=!f() {{ echo username=x-access-token; echo \"password=$CCID_FORGE_TOKEN\"; }}; f' lfs pull origin\n\
         fi\n\
         git clean --quiet -ffdx\n"
        ),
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
