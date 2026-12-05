//! The GitHub Actions run `ci` is inside: the variables it reads, captured
//! once, and the event payload parsed on first use with a failed read kept as
//! the reason. `ci`'s subcommands each build one and ask it, so a test builds
//! the same answers from values instead of a process environment.

use std::cell::{Cell, OnceCell};
use std::collections::BTreeMap;

use serde_json::Value;

use super::ci::VERSION_BRANCH;
use super::say_err;
use super::CliError;

const EVENT_PATH: &str = "GITHUB_EVENT_PATH";

/// Every variable a run context answers from.
const VARIABLES: [&str; 9] = [
    EVENT_PATH,
    "GITHUB_HEAD_REF",
    "GITHUB_REF",
    "GITHUB_REPOSITORY",
    "GITHUB_RUN_ID",
    "GITHUB_RUN_NUMBER",
    "GITHUB_SERVER_URL",
    "GITHUB_STEP_SUMMARY",
    "GITHUB_TOKEN",
];

type ReadPayload = Box<dyn Fn(&str) -> std::io::Result<Vec<u8>>>;

pub(super) struct RunContext {
    variables: BTreeMap<&'static str, String>,
    read: ReadPayload,
    /// Read on first use: a path that never asks must not open the file, which
    /// can block.
    event: OnceCell<Result<Value, String>>,
    /// An unread payload is said once a run, however many readers fall back.
    unread_said: Cell<bool>,
}

impl RunContext {
    pub(super) fn from_env() -> Self {
        Self::from_values(|name| std::env::var(name).ok(), |path| std::fs::read(path))
    }

    /// `variable` answers a name as `std::env::var(..).ok()` would; `read`
    /// reads the payload file.
    pub(super) fn from_values(
        variable: impl Fn(&str) -> Option<String>,
        read: impl Fn(&str) -> std::io::Result<Vec<u8>> + 'static,
    ) -> Self {
        let variables = VARIABLES
            .into_iter()
            .filter_map(|name| Some((name, variable(name)?)))
            .collect();
        Self {
            variables,
            read: Box::new(read),
            event: OnceCell::new(),
            unread_said: Cell::new(false),
        }
    }

    fn variable(&self, name: &str) -> Option<&str> {
        self.variables.get(name).map(String::as_str)
    }

    fn event(&self) -> Option<&Result<Value, String>> {
        let path = self.variable(EVENT_PATH)?;
        Some(self.event.get_or_init(|| {
            (self.read)(path)
                .map_err(|err| err.to_string())
                .and_then(|bytes| {
                    serde_json::from_slice::<Value>(&bytes).map_err(|err| err.to_string())
                })
        }))
    }

    /// ADR-0015: a reader that falls back says so rather than degrading in
    /// silence.
    fn payload(&self) -> Option<&Value> {
        match self.event()? {
            Ok(value) => Some(value),
            Err(err) => {
                self.say_unread(
                    err,
                    "what it would name is read from GITHUB_REF, the environment or the checkout where they can say, and left out where none can",
                );
                None
            }
        }
    }

    fn say_unread(&self, err: &str, instead: &str) {
        if self.unread_said.replace(true) {
            return;
        }
        let path = self.variable(EVENT_PATH).unwrap_or_default();
        say_err(&format!(
            "event payload at {path} could not be read ({err}); {instead}"
        ));
    }

    /// The pull request's head commit, which is what a reviewer sees: on a
    /// `pull_request` event the checkout is a merge commit nobody pushed.
    pub(super) fn event_head_sha(&self) -> Option<String> {
        let value = self.payload()?;
        ["/pull_request/head/sha", "/workflow_run/head_sha"]
            .into_iter()
            .find_map(|pointer| value.pointer(pointer).and_then(Value::as_str))
            .filter(|sha| sha.len() >= 7 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned)
    }

    /// This Actions run's number and page, when the environment names all of it.
    pub(super) fn actions_run(&self) -> Option<(String, String)> {
        let var = |name: &str| {
            self.variable(name)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let digits =
            |name: &str| var(name).filter(|value| value.bytes().all(|b| b.is_ascii_digit()));
        // Anything that could close the link or start a new line is not a run.
        let plain = |name: &str| {
            var(name)
                .filter(|value| !value.contains(|c: char| c.is_whitespace() || "()[]".contains(c)))
        };
        let url = format!(
            "{}/{}/actions/runs/{}",
            plain("GITHUB_SERVER_URL")?,
            plain("GITHUB_REPOSITORY")?,
            digits("GITHUB_RUN_ID")?
        );
        Some((digits("GITHUB_RUN_NUMBER")?, url))
    }

    /// The emitting run a `workflow_run` event names.
    pub(super) fn workflow_run_run(&self) -> Option<(String, String)> {
        let value = self.payload()?;
        let number = value.pointer("/workflow_run/run_number")?.as_u64()?;
        let url = value
            .pointer("/workflow_run/html_url")?
            .as_str()
            .filter(|url| {
                !url.is_empty() && !url.contains(|c: char| c.is_whitespace() || "()[]".contains(c))
            })?;
        Some((number.to_string(), url.to_owned()))
    }

    pub(super) fn pull_number(&self) -> Option<u64> {
        self.payload()
            .and_then(pull_number_from_event)
            .or_else(|| pull_number_from_ref(self.variable("GITHUB_REF")))
    }

    /// [`Self::pull_number`], and a `workflow_run` naming exactly one pull
    /// request: the trusted job a same-repository pull request's run starts. A
    /// fork's names none, and two name no single one.
    pub(super) fn post_pull_number(&self) -> Option<u64> {
        self.pull_number()
            .or_else(|| self.payload().and_then(workflow_run_pull_number))
    }

    /// True when this Actions run is the bot's own version-packages PR. A fork or a
    /// collaborator can use the branch name, so the payload must also say the head
    /// repository is this one and that both the author and the sender are bots: the
    /// four terms the scaffolded workflow tests. Anything short of that is "not the
    /// version PR", because a wrong answer that way costs a redundant coverage
    /// comment, and the other way costs a contributor's unreported coverage gap.
    pub(super) fn on_version_packages_branch(&self) -> bool {
        let head = self.variable("GITHUB_HEAD_REF");
        if head.is_some_and(|head| head != VERSION_BRANCH) {
            return false;
        }
        let Some(event) = self.event() else {
            if head.is_some() {
                say_err("GITHUB_EVENT_PATH is not set, so the version pull request cannot be recognised; treating this run as a contributor pull request");
            }
            return false;
        };
        // Still "not the version PR"; the line only makes that cost diagnosable.
        let value = match event {
            Ok(value) => value,
            Err(err) => {
                self.say_unread(err, "treating this run as a contributor pull request");
                return false;
            }
        };
        let text = |pointer: &str| value.pointer(pointer).and_then(Value::as_str);
        if text("/pull_request/head/ref") != Some(VERSION_BRANCH) {
            return false;
        }
        let Some(this_repo) = self.variable("GITHUB_REPOSITORY") else {
            say_err("GITHUB_REPOSITORY is not set, so the version pull request cannot be recognised; treating this run as a contributor pull request");
            return false;
        };
        text("/pull_request/head/repo/full_name") == Some(this_repo)
            && text("/pull_request/user/type") == Some("Bot")
            && text("/sender/type") == Some("Bot")
    }

    /// `owner/name` from `GITHUB_REPOSITORY`: the poster has no checkout to read
    /// a remote from.
    pub(super) fn repository_slug(&self) -> Result<(String, String), CliError> {
        let value = self.variable("GITHUB_REPOSITORY").unwrap_or_default();
        value
            .trim()
            .split_once('/')
            .filter(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
            .map(|(owner, name)| (owner.to_owned(), name.to_owned()))
            .ok_or_else(|| {
                CliError::new(format!(
                    "GITHUB_REPOSITORY is `{value}`, not `owner/name`, so the pull request cannot be found"
                ))
            })
    }

    pub(super) fn token(&self) -> Option<String> {
        self.variable("GITHUB_TOKEN")
            .filter(|token| !token.is_empty())
            .map(str::to_owned)
    }

    pub(super) fn step_summary(&self) -> Option<&str> {
        self.variable("GITHUB_STEP_SUMMARY")
    }
}

fn pull_number_from_event(value: &Value) -> Option<u64> {
    if let Some(number) = value
        .pointer("/pull_request/number")
        .and_then(Value::as_u64)
    {
        return Some(number);
    }
    if value
        .pointer("/issue/pull_request")
        .is_some_and(|value| !value.is_null())
    {
        return value.pointer("/issue/number").and_then(Value::as_u64);
    }
    None
}

fn workflow_run_pull_number(value: &Value) -> Option<u64> {
    match value
        .pointer("/workflow_run/pull_requests")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    {
        Some([only]) => only.pointer("/number").and_then(Value::as_u64),
        _ => None,
    }
}

fn pull_number_from_ref(value: Option<&str>) -> Option<u64> {
    let value = value?.trim();
    let mut parts = value.split('/');
    if parts.next()? != "refs" || parts.next()? != "pull" {
        return None;
    }
    parts.next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::{
        pull_number_from_event, pull_number_from_ref, workflow_run_pull_number, RunContext,
        EVENT_PATH, VERSION_BRANCH,
    };

    /// A run whose variables are `vars` and whose payload, when
    /// `GITHUB_EVENT_PATH` is among them, is `event`: `None` reads as a missing
    /// file.
    fn run(vars: &[(&str, &str)], event: Option<&Value>) -> RunContext {
        let bytes = event.map(|value| value.to_string().into_bytes());
        RunContext::from_values(
            |name| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            },
            move |_| {
                bytes
                    .clone()
                    .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
            },
        )
    }

    #[test]
    fn the_payload_is_read_only_when_asked() {
        let reads = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = std::rc::Rc::clone(&reads);
        let run = RunContext::from_values(
            |name| (name == EVENT_PATH).then(|| String::from("event.json")),
            move |_| {
                counted.set(counted.get() + 1);
                Ok(b"{}".to_vec())
            },
        );
        assert_eq!(reads.get(), 0, "built without reading");
        let _ = run.pull_number();
        let _ = run.event_head_sha();
        assert_eq!(reads.get(), 1, "read once, on first use");
    }

    fn version_pr(repo: &str, author: &str, sender: &str) -> Value {
        json!({
            "pull_request": {
                "head": {"ref": VERSION_BRANCH, "repo": {"full_name": repo}},
                "user": {"type": author},
            },
            "sender": {"type": sender},
        })
    }

    #[test]
    fn only_all_four_terms_make_the_version_pull_request() {
        let vars = [
            ("GITHUB_HEAD_REF", VERSION_BRANCH),
            (EVENT_PATH, "event.json"),
            ("GITHUB_REPOSITORY", "oakoss/oakum"),
        ];
        let bot = version_pr("oakoss/oakum", "Bot", "Bot");
        assert!(run(&vars, Some(&bot)).on_version_packages_branch());
        for not_it in [
            version_pr("fork/oakum", "Bot", "Bot"),
            version_pr("oakoss/oakum", "User", "Bot"),
            version_pr("oakoss/oakum", "Bot", "User"),
        ] {
            assert!(
                !run(&vars, Some(&not_it)).on_version_packages_branch(),
                "{not_it}"
            );
        }
        let other_branch = [("GITHUB_HEAD_REF", "feature"), (EVENT_PATH, "event.json")];
        assert!(!run(&other_branch, Some(&bot)).on_version_packages_branch());
        assert!(
            !run(&vars, None).on_version_packages_branch(),
            "unreadable payload"
        );
        assert!(
            !run(&vars[..1], None).on_version_packages_branch(),
            "no payload"
        );
    }

    #[test]
    fn a_pull_number_comes_from_the_payload_then_the_ref() {
        let event = [(EVENT_PATH, "event.json")];
        let pull = json!({"pull_request": {"number": 4}});
        assert_eq!(run(&event, Some(&pull)).pull_number(), Some(4));
        let by_ref = [
            (EVENT_PATH, "event.json"),
            ("GITHUB_REF", "refs/pull/9/merge"),
        ];
        assert_eq!(
            run(&by_ref, None).pull_number(),
            Some(9),
            "unreadable payload"
        );
        let workflow_run = json!({"workflow_run": {"pull_requests": [{"number": 7}]}});
        assert_eq!(run(&event, Some(&workflow_run)).pull_number(), None);
        assert_eq!(run(&event, Some(&workflow_run)).post_pull_number(), Some(7));
    }

    #[test]
    fn an_empty_token_is_no_token() {
        assert_eq!(run(&[("GITHUB_TOKEN", "")], None).token(), None);
        assert_eq!(
            run(&[("GITHUB_TOKEN", "t")], None).token().as_deref(),
            Some("t")
        );
    }

    #[test]
    fn pull_number_parses_actions_ref() {
        assert_eq!(pull_number_from_ref(Some("refs/pull/12/merge")), Some(12));
        assert_eq!(pull_number_from_ref(Some("refs/heads/main")), None);
        assert_eq!(pull_number_from_ref(None), None);
    }

    #[test]
    fn pull_number_from_event_accepts_pr_shapes_only() {
        assert_eq!(
            pull_number_from_event(&json!({"pull_request":{"number":4}})),
            Some(4)
        );
        assert_eq!(
            pull_number_from_event(&json!({"issue":{"number":4,"pull_request":{}}})),
            Some(4)
        );
        assert_eq!(pull_number_from_event(&json!({"issue":{"number":4}})), None);
        assert_eq!(
            pull_number_from_event(&json!({"issue":{"number":4,"pull_request":null}})),
            None
        );
        // `pr-status` posts from the pull request's own run, never a
        // `workflow_run`; only `post-comment` reads one.
        let run = json!({"workflow_run":{"pull_requests":[{"number":7}]}});
        assert_eq!(pull_number_from_event(&run), None);
        assert_eq!(workflow_run_pull_number(&run), Some(7));
        for none in [json!([]), json!([{"number":7},{"number":8}])] {
            assert_eq!(
                workflow_run_pull_number(&json!({"workflow_run":{"pull_requests":none}})),
                None
            );
        }
    }
}
