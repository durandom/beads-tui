//! Work uses the local owner socket only. Vega resolves the checkout and
//! checks the owner's claim, configuration and Beads health on the server.
use super::{
    optional::Reader, registry::Location, without_migration_consent, write::agent_session,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Deserialize)]
pub(crate) struct Board {
    pub project: String,
    pub schema: u32,
    pub revision: String,
    pub card: Option<Card>,
    pub card_error: Option<String>,
    pub tracker: String,
    pub mode: String,
    pub next_check: Option<i64>,
    pub last_dispatch_success: Option<i64>,
    #[serde(default)]
    pub dispatch_stale: bool,
    pub decisions: Vec<Ticket>,
    pub ready: Vec<Ticket>,
    pub active: Vec<Ticket>,
    pub held: Vec<Ticket>,
    #[serde(flatten)]
    pub policy: Policy,
}

impl Board {
    pub fn lanes(&self) -> [(&'static str, &[Ticket]); 4] {
        [
            ("Decisions", &self.decisions),
            ("Ready", &self.ready),
            ("Active", &self.active),
            ("Held", &self.held),
        ]
    }
}

#[derive(Deserialize)]
pub(crate) struct Card {
    pub schema: u32,
    pub eli5: String,
    pub tldr: String,
    pub evidence: String,
    pub next_decision: String,
    pub editor: String,
    pub edited_at: String,
}

#[derive(Deserialize)]
pub(crate) struct Policy {
    #[serde(default)]
    pub controls_available: bool,
    pub controls_error: Option<String>,
    #[serde(default)]
    pub steering_blocked: bool,
    #[serde(default)]
    pub unresolved_actions: Vec<Unresolved>,
}

#[derive(Deserialize)]
pub(crate) struct Ticket {
    pub schema: u32,
    pub kind: String,
    pub revision: String,
    pub id: String,
    pub title: Option<String>,
    pub issue_type: Option<String>,
    pub status: Option<String>,
    pub priority: Option<u8>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub can_steer: bool,
    pub effective_intent: Option<String>,
    pub intent_source: Option<String>,
    pub reasons: Option<Vec<String>>,
    pub selection_reasons: Option<Vec<String>>,
    pub blockers: Option<Vec<String>>,
    pub owner: Option<String>,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub gate_verdict: Option<String>,
    pub tested_sha: Option<String>,
    pub last_action: Option<String>,
    pub checkpoint_pending: Option<bool>,
    pub description: Option<String>,
    #[serde(flatten)]
    pub policy: Policy,
}
impl Ticket {
    fn valid(&self) -> bool {
        self.schema == 1
            && self.kind == "TicketV1"
            && !self.revision.is_empty()
            && !self.id.is_empty()
    }
    pub fn steerable(&self) -> bool {
        self.can_steer
            && matches!(
                self.issue_type.as_deref(),
                Some("task" | "epic" | "bug" | "feature" | "chore")
            )
            && self
                .status
                .as_deref()
                .is_some_and(|s| !matches!(s, "closed" | "tombstone" | "" | "unknown"))
            && !self
                .labels
                .iter()
                .any(|l| matches!(l.as_str(), "slayer-decision" | "uac-tracker"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    Go,
    Hold,
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Status {
    Preview,
    Changed,
    Applied,
    Pending,
    Conflict,
}

#[derive(Deserialize)]
pub(crate) struct Preview {
    pub schema: u32,
    pub project: String,
    pub bead: String,
    pub revision: String,
    pub status: Status,
    pub id: String,
    pub action: Action,
    pub old_labels: Vec<String>,
    pub new_labels: Vec<String>,
    pub children: Vec<Child>,
    pub exclusions: Vec<Exclusion>,
    pub batch_exclusions: Vec<String>,
    pub blockers: Vec<Blocked>,
    pub running_workers: Vec<Worker>,
    pub reemerging_go: Vec<Exposed>,
    pub unresolved_actions: Vec<Unresolved>,
}
#[derive(Deserialize)]
pub(crate) struct Child {
    pub id: String,
}
#[derive(Deserialize)]
pub(crate) struct Exclusion {
    pub id: String,
    pub reason: String,
}
#[derive(Deserialize)]
pub(crate) struct Blocked {
    pub id: String,
    pub blockers: Vec<String>,
}
#[derive(Deserialize)]
pub(crate) struct Worker {
    pub id: String,
    pub owner: Option<String>,
    pub status: Option<String>,
}
#[derive(Deserialize)]
pub(crate) struct Exposed {
    pub id: String,
    pub source: String,
}
#[derive(Deserialize)]
pub(crate) struct Unresolved {
    pub id: String,
    pub bead: String,
    pub outcome: String,
}

pub(crate) enum Reply {
    Board(Box<Board>),
    Ticket(Box<Ticket>),
    Preview(Box<Preview>),
}

#[derive(Clone)]
pub(crate) enum Request {
    Get(Option<String>),
    Preview {
        bead: String,
        action: Action,
    },
    Apply {
        bead: String,
        action: Action,
        id: String,
    },
}

const INVALID: &str = "Unexpected Work reply · refresh";
impl Request {
    fn params(&self, project: &str, agent: bool) -> Result<(&'static str, Value), &'static str> {
        match self {
            Self::Get(None) => Ok(("steering.get", json!({"project":project}))),
            Self::Get(Some(id)) => Ok(("steering.get", json!({"project":project,"bead":id}))),
            _ if agent => Err("Agent session · read-only"),
            Self::Preview { bead, action } => Ok((
                "steering.preview",
                json!({"project":project,"bead":bead,"action":action}),
            )),
            Self::Apply { id, .. } => {
                Ok(("steering.apply", json!({"project":project,"preview":id})))
            }
        }
    }

    pub fn call(
        &self,
        reader: &Reader,
        location: &Location,
        expires: Option<Instant>,
    ) -> Result<Reply, &'static str> {
        let project = &location.project;
        let (method, params) = self.params(project, agent_session())?;
        let mut cmd = without_migration_consent("vega");
        cmd.current_dir(&location.checkout)
            .args(["api", "call", method, &params.to_string()]);
        if !matches!(self, Self::Get(_)) && expires.is_none_or(|t| Instant::now() >= t) {
            return Err("Work is stale · refresh");
        }
        let out = reader
            .execute(cmd, &[], Duration::from_secs(12))
            .map_err(|_| "Owner socket unavailable or timed out")?;
        let value: Value = serde_json::from_slice(&out.stdout).map_err(|_| INVALID)?;
        if !out.success || !out.stderr.is_empty() || value.get("error").is_some() {
            // Do not echo arbitrary subprocess diagnostics.
            return Err(match value["error"]["message"].as_str() {
                Some("project owner is not this host" | "no local owner checkout") => {
                    "Project owner is not on this host"
                }
                Some(s) if s.contains("configure the matching owner") => {
                    "Owner missing or mismatched in steering.toml"
                }
                Some(s) if s.contains("expected one open tracker") => {
                    "Expected one open UAC tracker"
                }
                Some(s) if s.contains("already running") => "Steering busy · refresh",
                Some("Beads sync is unhealthy") => "Beads sync is unhealthy",
                Some("unknown bead ID") => "Unknown bead on owner",
                _ => "Work unavailable · check owner, vegad and Beads",
            });
        }
        self.decode(project, value)
    }

    pub(crate) fn decode(&self, project: &str, value: Value) -> Result<Reply, &'static str> {
        if value.get("project").is_some_and(|id| id != project) {
            return Err(INVALID);
        }
        match self {
            Self::Get(None) if value["kind"] == "BoardV1" => {
                let board: Box<Board> = serde_json::from_value(value).map_err(|_| INVALID)?;
                if board.schema != 1
                    || board.project != project
                    || board.revision.is_empty()
                    || board.card.as_ref().is_some_and(|c| c.schema != 1)
                    || board.lanes().iter().any(|(_, rows)| {
                        rows.iter()
                            .any(|t| !t.valid() || t.revision != board.revision)
                    })
                {
                    return Err(INVALID);
                }
                Ok(Reply::Board(board))
            }
            Self::Get(Some(id)) => {
                let ticket: Box<Ticket> = serde_json::from_value(value).map_err(|_| INVALID)?;
                if !ticket.valid() || ticket.id != *id {
                    return Err(INVALID);
                }
                Ok(Reply::Ticket(ticket))
            }
            Self::Preview { bead, action } | Self::Apply { bead, action, .. }
                if value["kind"] == "SteeringPreviewV1" =>
            {
                let p: Box<Preview> = serde_json::from_value(value).map_err(|_| INVALID)?;
                let valid = match self {
                    Self::Preview { .. } => p.status == Status::Preview,
                    Self::Apply { id, .. } => match p.status {
                        Status::Changed => p.id != *id,
                        Status::Pending | Status::Applied | Status::Conflict => p.id == *id,
                        Status::Preview => false,
                    },
                    _ => false,
                };
                if !valid
                    || p.schema != 1
                    || p.id.is_empty()
                    || p.revision.is_empty()
                    || p.project != project
                    || p.bead != *bead
                    || p.action != *action
                {
                    return Err(INVALID);
                }
                Ok(Reply::Preview(p))
            }
            _ => Err(INVALID),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_can_only_get_and_confirmation_sends_only_the_preview_id() {
        let get = Request::Get(Some("demo-1".into()));
        assert_eq!(
            get.params("project", true).unwrap(),
            ("steering.get", json!({"project":"project","bead":"demo-1"}))
        );
        for (action, name) in [
            (Action::Go, "go"),
            (Action::Hold, "hold"),
            (Action::Clear, "clear"),
        ] {
            let preview = Request::Preview {
                bead: "demo-1".into(),
                action,
            };
            let apply = Request::Apply {
                bead: "demo-1".into(),
                action,
                id: "receipt".into(),
            };
            assert!(preview.params("project", true).is_err());
            assert!(apply.params("project", true).is_err());
            assert_eq!(
                preview.params("project", false).unwrap(),
                (
                    "steering.preview",
                    json!({"project":"project","bead":"demo-1","action":name})
                )
            );
            assert_eq!(
                apply.params("project", false).unwrap(),
                (
                    "steering.apply",
                    json!({"project":"project","preview":"receipt"})
                )
            );
        }
    }
}
