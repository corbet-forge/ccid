//! A small model of a Forgejo Actions workflow and its YAML text.
//!
//! The pipeline workflows are built as values (jobs, steps with a role) and written once, so the roles that decide
//! where a credential may appear are data, not text conventions. Each step carries its role as a comment above it
//! (`# ccid-role: holder`), which is what `audit` reads back from a committed file.

use std::fmt::Write;

/// What a step may hold. A step that runs the repository's own code, or a dependency's, is `Code` and holds no
/// credential; a step that only fetches (our tool, the source, an artifact) may hold the job token; only `Holder`
/// steps run nothing but one of our own binaries and may hold anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// Runs the repository's code or a dependency's: no credential in its environment.
    Code,
    /// Fetches our tool, the source or an artifact: at most the job token.
    Fetch,
    /// Runs our own binary on files whose sums it checks: may hold the job token (and read-only fetch credentials), never a
    /// registry, provider or signing credential: those live in a host unit.
    Holder,
    /// Hands a request to a host unit (a request file and `systemctl start --no-block`): holds no credential at all. The unit
    /// holds the keys, checks every gate again itself and publishes or delivers.
    Handoff,
}

impl Role {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Role::Code => "code",
            Role::Fetch => "fetch",
            Role::Holder => "holder",
            Role::Handoff => "handoff",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Step {
    pub name: String,
    pub id: Option<String>,
    pub role: Role,
    pub condition: Option<String>,
    pub uses: Option<String>,
    pub with: Vec<(String, String)>,
    pub env: Vec<(String, String)>,
    pub run: Option<String>,
}

impl Step {
    pub(crate) fn run(name: &str, role: Role, script: String) -> Step {
        Step {
            name: name.to_owned(),
            id: None,
            role,
            condition: None,
            uses: None,
            with: Vec::new(),
            env: Vec::new(),
            run: Some(script),
        }
    }

    pub(crate) fn uses(name: &str, action: &str, with: Vec<(String, String)>) -> Step {
        Step {
            name: name.to_owned(),
            id: None,
            role: Role::Fetch,
            condition: None,
            uses: Some(action.to_owned()),
            with,
            env: Vec::new(),
            run: None,
        }
    }

    pub(crate) fn env(mut self, key: &str, value: &str) -> Step {
        self.env.push((key.to_owned(), value.to_owned()));
        self
    }

    pub(crate) fn id(mut self, id: &str) -> Step {
        self.id = Some(id.to_owned());
        self
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Job {
    pub id: String,
    pub needs: Vec<String>,
    pub condition: Option<String>,
    pub runs_on: String,
    pub permissions: Vec<(String, String)>,
    pub timeout_minutes: Option<u32>,
    pub concurrency: Option<(String, bool)>,
    pub env: Vec<(String, String)>,
    pub outputs: Vec<(String, String)>,
    pub steps: Vec<Step>,
}

impl Job {
    pub(crate) fn new(id: &str, runs_on: &str) -> Job {
        Job {
            id: id.to_owned(),
            needs: Vec::new(),
            condition: None,
            runs_on: runs_on.to_owned(),
            permissions: Vec::new(),
            timeout_minutes: None,
            concurrency: None,
            env: Vec::new(),
            outputs: Vec::new(),
            steps: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Workflow {
    /// Comment lines after the generated marker (without the leading `# `).
    pub comments: Vec<String>,
    pub name: String,
    /// The lines under `on:` as written (already indented by two spaces).
    pub on: Vec<String>,
    pub concurrency: Option<(String, bool)>,
    pub jobs: Vec<Job>,
}

/// A scalar the way YAML needs it: plain when that is unambiguous, else single-quoted.
pub(crate) fn scalar(value: &str) -> String {
    let plain = !value.is_empty()
        && value.trim() == value
        && !value.contains(": ")
        && !value.contains(" #")
        && !value.ends_with(':')
        && !value.contains(['\n', '\t'])
        && !value.starts_with(|c: char| "[]{}&*!|>'\"%@`-?,#".contains(c))
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~"
        )
        && value.parse::<f64>().is_err();
    if plain {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "''"))
    }
}

fn pairs(out: &mut String, indent: usize, key: &str, items: &[(String, String)]) {
    if items.is_empty() {
        return;
    }
    let pad = " ".repeat(indent);
    let _ = writeln!(out, "{pad}{key}:");
    for (name, value) in items {
        let _ = writeln!(out, "{pad}  {name}: {}", scalar(value));
    }
}

fn concurrency(out: &mut String, indent: usize, value: &Option<(String, bool)>) {
    if let Some((group, cancel)) = value {
        let pad = " ".repeat(indent);
        let _ = writeln!(
            out,
            "{pad}concurrency:\n{pad}  group: {}\n{pad}  cancel-in-progress: {cancel}",
            scalar(group)
        );
    }
}

/// The workflow as text, starting with the marker that makes the file renderer-owned.
pub(crate) fn emit(marker: &str, workflow: &Workflow) -> String {
    let mut out = String::from(marker);
    for line in &workflow.comments {
        let _ = writeln!(out, "# {line}");
    }
    let _ = writeln!(out, "name: {}", scalar(&workflow.name));
    out.push_str("on:\n");
    for line in &workflow.on {
        let _ = writeln!(out, "{line}");
    }
    concurrency(&mut out, 0, &workflow.concurrency);
    out.push_str("jobs:\n");
    for job in &workflow.jobs {
        let _ = writeln!(out, "  {}:", job.id);
        if !job.needs.is_empty() {
            let _ = writeln!(out, "    needs: [{}]", job.needs.join(", "));
        }
        if let Some(condition) = &job.condition {
            let _ = writeln!(out, "    if: {}", scalar(condition));
        }
        let _ = writeln!(out, "    runs-on: {}", scalar(&job.runs_on));
        pairs(&mut out, 4, "permissions", &job.permissions);
        if let Some(minutes) = job.timeout_minutes {
            let _ = writeln!(out, "    timeout-minutes: {minutes}");
        }
        concurrency(&mut out, 4, &job.concurrency);
        pairs(&mut out, 4, "env", &job.env);
        pairs(&mut out, 4, "outputs", &job.outputs);
        out.push_str("    steps:\n");
        for step in &job.steps {
            let _ = writeln!(out, "      # ccid-role: {}", step.role.word());
            let _ = writeln!(out, "      - name: {}", scalar(&step.name));
            if let Some(id) = &step.id {
                let _ = writeln!(out, "        id: {id}");
            }
            if let Some(condition) = &step.condition {
                let _ = writeln!(out, "        if: {}", scalar(condition));
            }
            if let Some(uses) = &step.uses {
                let _ = writeln!(out, "        uses: {uses}");
            }
            pairs(&mut out, 8, "with", &step.with);
            pairs(&mut out, 8, "env", &step.env);
            if let Some(run) = &step.run {
                out.push_str("        run: |\n");
                for line in run.trim_end().lines() {
                    if line.is_empty() {
                        out.push('\n');
                    } else {
                        let _ = writeln!(out, "          {line}");
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalars_are_plain_only_when_that_is_unambiguous() {
        assert_eq!(scalar("linux"), "linux");
        assert_eq!(scalar("${{ github.token }}"), "${{ github.token }}");
        assert_eq!(scalar("a: b"), "'a: b'");
        assert_eq!(scalar("true"), "'true'");
        assert_eq!(scalar("120"), "'120'");
        assert_eq!(scalar("it's"), "it's");
        assert_eq!(scalar("'x"), "'''x'");
        assert_eq!(scalar(""), "''");
    }

    #[test]
    fn a_step_carries_its_role_above_it() {
        let step = Step::run("build", Role::Code, "echo hi\n\necho ho\n".into()).env("A", "b");
        let mut job = Job::new("j", "linux");
        job.steps.push(step);
        let workflow = Workflow {
            comments: vec!["note".into()],
            name: "w".into(),
            on: vec!["  workflow_dispatch:".into()],
            concurrency: None,
            jobs: vec![job],
        };
        assert_eq!(
            emit("# m\n", &workflow),
            "# m\n# note\nname: w\non:\n  workflow_dispatch:\njobs:\n  j:\n    runs-on: linux\n    steps:\n      # ccid-role: code\n      - name: build\n        env:\n          A: b\n        run: |\n          echo hi\n\n          echo ho\n"
        );
    }
}
