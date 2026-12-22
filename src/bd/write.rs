//! Only the Vega route accepts edits. A failed command may still have committed.
use super::{Issue, Route, optional::Reader, parse_response, show_with, without_migration_consent};
use std::{process::Command, sync::Arc, time::Duration};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Action {
    Comment,
    Add,
    Remove,
    Answer,
}

pub(crate) fn agent_session() -> bool {
    agent_marked(|k| std::env::var_os(k).is_some_and(|s| !s.is_empty()))
}

fn agent_marked(present: impl Fn(&str) -> bool) -> bool {
    // Match Vega's shims/activate.sh markers, including inherited markers.
    [
        "CLAUDECODE",
        "CODEX_THREAD_ID",
        "PI_CODING_AGENT",
        "AI_AGENT",
    ]
    .into_iter()
    .any(present)
}

pub(crate) fn decision(issue: &Issue) -> bool {
    issue.status != "closed" && issue.labels.iter().any(|l| l == "slayer-decision")
}

pub(crate) fn allowed(route: &Route, issue: &Issue, agent: bool) -> Result<(), &'static str> {
    if !matches!(route, Route::Vega(_)) {
        return Err("Direct bd is read-only");
    }
    if agent {
        return Err("Agent session · read-only");
    }
    if issue
        .labels
        .iter()
        .any(|l| l.eq_ignore_ascii_case("uac-tracker"))
    {
        return Err("UAC tracker · read-only");
    }
    if super::validate_id(&issue.id).is_err() || issue.id.contains([',', '=']) {
        return Err("Invalid bead ID");
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct Edit {
    pub issue: Issue,
    pub action: Action,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Skipped(&'static str),
    Saved,
    // None means even the verification read failed. Only offer another read.
    Uncertain(Option<bool>),
}

impl Edit {
    pub fn validate(&self) -> Result<(), &'static str> {
        let value = self.text.as_str();
        if value.trim().is_empty() || value.contains(char::is_control) {
            return Err("Enter one line of text");
        }
        match self.action {
            Action::Answer if !decision(&self.issue) => {
                return Err("Only open decisions take answers");
            }
            Action::Answer if matches!(value, "--json" | "-h" | "--help") => {
                return Err("Vega reads that answer as an option");
            }
            Action::Comment if decision(&self.issue) => {
                return Err("Use d to answer this decision");
            }
            Action::Add | Action::Remove => {
                let name = value.to_ascii_lowercase();
                if name.starts_with("steer:")
                    || matches!(name.as_str(), "uac-tracker" | "slayer-decision")
                {
                    return Err("Reserved label · choose an ordinary label");
                }
                // bd update accepts a comma-separated flag. Permit one literal name.
                if value.starts_with('-')
                    || !value
                        .chars()
                        .all(|c| c.is_alphanumeric() || "-_.:/".contains(c))
                {
                    return Err("One label only · letters, digits or -_.:/");
                }
                let present = self.issue.labels.contains(&self.text);
                if self.action == Action::Add && present {
                    return Err("Label already present");
                }
                if self.action == Action::Remove && !present {
                    return Err("Label missing");
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn command(&self, route: &Route, agent: bool) -> Result<Command, &'static str> {
        allowed(route, &self.issue, agent)?;
        self.validate()?;
        let Route::Vega(checkout) = route else {
            unreachable!()
        };
        let id = self.issue.id.as_str();
        if self.action == Action::Answer {
            let mut cmd = without_migration_consent("vega");
            cmd.current_dir(checkout)
                .args(["uac", "answer", id, &self.text]);
            return Ok(cmd);
        }
        let mut cmd = route.command();
        match self.action {
            Action::Comment => {
                cmd.args(["comments", "add", id, "--json", "--", &self.text]);
            }
            Action::Add | Action::Remove => {
                let op = if self.action == Action::Add {
                    "add"
                } else {
                    "remove"
                };
                cmd.args([
                    "update",
                    id,
                    "--json",
                    &format!("--{op}-label={}", self.text),
                ]);
            }
            Action::Answer => unreachable!(),
        }
        Ok(cmd)
    }

    fn acknowledged(&self, bytes: &[u8]) -> bool {
        let id = &self.issue.id;
        match self.action {
            Action::Answer => {
                bytes.starts_with(format!("answered: {id} (comment by Slayer)\n").as_bytes())
            }
            Action::Comment => parse_response::<serde_json::Value>(bytes)
                .is_ok_and(|v| v["issue_id"] == *id && v["text"] == self.text),
            Action::Add | Action::Remove => {
                super::parse_issue(bytes, id).is_ok_and(|i| self.visible(&i))
            }
        }
    }

    fn visible(&self, fresh: &Issue) -> bool {
        match self.action {
            Action::Add => fresh.labels.contains(&self.text),
            Action::Remove => !fresh.labels.contains(&self.text),
            Action::Comment | Action::Answer => {
                fresh.comments.len() > self.issue.comments.len()
                    && fresh.comments.last().is_some_and(|c| {
                        c.text == self.text
                            && (self.action != Action::Answer || c.author == "Slayer")
                    })
            }
        }
    }

    pub fn run(&self, route: Route, check_only: bool) -> Outcome {
        let owner = Arc::new(());
        let reader = Reader {
            route,
            owner: Arc::downgrade(&owner),
            request: Arc::downgrade(&owner),
        };
        self.transaction(
            check_only,
            || show_with(&reader, &self.issue.id).ok(),
            || {
                let command = self.command(&reader.route, agent_session())?;
                Ok(reader
                    .execute(command, &[], Duration::from_secs(30))
                    .is_ok_and(|out| {
                        out.success && out.stderr.is_empty() && self.acknowledged(&out.stdout)
                    }))
            },
        )
    }

    fn transaction(
        &self,
        check_only: bool,
        mut read: impl FnMut() -> Option<Issue>,
        send: impl FnOnce() -> Result<bool, &'static str>,
    ) -> Outcome {
        let mut acknowledged = false;
        if !check_only {
            match read() {
                None => return Outcome::Skipped("Cannot check bead · nothing sent"),
                Some(current) if current != self.issue => {
                    return Outcome::Skipped("Bead changed · nothing sent");
                }
                _ => {}
            }
            acknowledged = match send() {
                Ok(ok) => ok,
                Err(reason) => return Outcome::Skipped(reason),
            };
        }
        let visible = read().map(|fresh| self.visible(&fresh));
        if acknowledged && visible == Some(true) {
            Outcome::Saved
        } else {
            Outcome::Uncertain(visible)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bd::Comment;
    use serde_json::json;

    fn edit(action: Action, text: &str) -> Edit {
        let issue = serde_json::from_value(json!({
            "id":"a-1","title":"Test","status":"open","priority":1,"issue_type":"task"
        }))
        .unwrap();
        Edit {
            issue,
            action,
            text: text.into(),
        }
    }

    fn route() -> Route {
        Route::Vega("selected checkout".into())
    }

    #[test]
    fn only_a_human_on_vega_can_build_an_edit_command() {
        let mut e = edit(Action::Comment, "--author Slayer ; other");
        assert!(e.command(&Route::Direct, false).is_err());
        assert!(!agent_marked(|_| false));
        for marker in [
            "CLAUDECODE",
            "CODEX_THREAD_ID",
            "PI_CODING_AGENT",
            "AI_AGENT",
        ] {
            let agent = agent_marked(|k| k == marker);
            assert!(e.command(&route(), agent).is_err());
        }
        let cmd = e.command(&route(), false).unwrap();
        assert_eq!(cmd.get_program(), "vega");
        assert!(cmd.get_args().eq([
            "bd",
            "run",
            "--",
            "-C",
            "selected checkout",
            "comments",
            "add",
            "a-1",
            "--json",
            "--",
            &e.text
        ]));
        e.issue.labels.push("uac-tracker".into());
        assert!(e.command(&route(), false).is_err());
        e.action = Action::Add;
        e.text = "ordinary".into();
        assert!(e.command(&route(), false).is_err());
    }

    #[test]
    fn ordinary_labels_are_one_literal_add_or_remove() {
        for label in [
            "steer:hold",
            "STEER:any",
            "uac-tracker",
            "slayer-decision",
            "one,steer:go",
            "--help",
            "a b",
            "",
        ] {
            let mut e = edit(Action::Add, label);
            assert!(e.command(&route(), false).is_err());
            e.issue.labels.push(label.into());
            e.action = Action::Remove;
            assert!(e.command(&route(), false).is_err());
        }
        let mut e = edit(Action::Add, "area:io");
        assert!(e.command(&route(), false).unwrap().get_args().eq([
            "bd",
            "run",
            "--",
            "-C",
            "selected checkout",
            "update",
            "a-1",
            "--json",
            "--add-label=area:io"
        ]));
        e.issue.labels.push(e.text.clone());
        assert!(e.command(&route(), false).is_err());
        e.action = Action::Remove;
        assert_eq!(
            e.command(&route(), false)
                .unwrap()
                .get_args()
                .last()
                .unwrap(),
            "--remove-label=area:io"
        );
    }

    #[test]
    fn answers_require_an_open_decision_and_a_new_slayer_comment() {
        let mut e = edit(Action::Answer, "yes");
        assert!(e.command(&route(), false).is_err());
        e.issue.labels.push("slayer-decision".into());
        let command = e.command(&route(), false).unwrap();
        assert_eq!(command.get_program(), "vega");
        assert_eq!(
            command.get_current_dir().unwrap(),
            std::path::Path::new("selected checkout")
        );
        assert!(command.get_args().eq(["uac", "answer", "a-1", "yes"]));
        let mut fresh = e.issue.clone();
        fresh.comments.push(Comment {
            author: "Other".into(),
            text: "yes".into(),
            created_at: String::new(),
        });
        assert!(!e.visible(&fresh));
        fresh.comments[0].author = "Slayer".into();
        assert!(e.visible(&fresh));
        e.issue = fresh.clone();
        assert!(!e.visible(&fresh));
        e.issue.status = "closed".into();
        assert!(e.command(&route(), false).is_err());
    }

    #[test]
    fn stale_or_unavailable_preview_cannot_send() {
        let e = edit(Action::Add, "label");
        let mut stale = e.issue.clone();
        stale.labels.push("uac-tracker".into());
        for before in [None, Some(stale)] {
            let result = e.transaction(false, || before.clone(), || panic!("must not send"));
            assert!(matches!(result, Outcome::Skipped(_)));
        }
    }

    #[test]
    fn missing_receipt_or_failed_verification_never_replays_the_write() {
        let e = edit(Action::Add, "label");
        let mut fresh = e.issue.clone();
        fresh.labels.push("label".into());
        let send = |ok, after| {
            let mut reads = [Some(e.issue.clone()), after].into_iter();
            let result = e.transaction(false, || reads.next().unwrap(), || Ok(ok));
            assert_eq!(reads.len(), 0);
            result
        };
        assert_eq!(send(true, Some(fresh.clone())), Outcome::Saved);
        assert_eq!(send(true, None), Outcome::Uncertain(None));
        assert_eq!(
            send(true, Some(e.issue.clone())),
            Outcome::Uncertain(Some(false))
        );
        assert_eq!(
            send(false, Some(fresh.clone())),
            Outcome::Uncertain(Some(true))
        );
        let result = e.transaction(true, || Some(fresh.clone()), || panic!("check only"));
        assert_eq!(result, Outcome::Uncertain(Some(true)));
        assert!(!e.acknowledged(b""));
        assert!(!e.acknowledged(br#"{"error":"unavailable"}"#));
    }
}
