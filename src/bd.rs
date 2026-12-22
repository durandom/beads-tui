pub mod capability;
pub mod history;
pub(crate) mod optional;
pub mod readiness;
pub mod registry;
pub(crate) mod steering;
pub mod tree;
pub(crate) mod write;
use std::{ffi::OsStr, io, path::PathBuf, process::Command, sync::Weak};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer};

use capability::{Capabilities, Feature, Unavailable, classify};

fn validate_id(id: &str) -> Result<()> {
    anyhow::ensure!(
        !id.is_empty() && !id.starts_with('-') && !id.contains(char::is_whitespace),
        "invalid issue ID"
    );
    Ok(())
}
pub(crate) fn dependency_tree(
    reader: &optional::Reader,
    caps: &Capabilities,
    id: &str,
) -> Result<tree::Tree, Unavailable> {
    caps.require(Feature::Tree)?;
    validate_id(id).map_err(classify)?;
    let mut args = vec![
        "--readonly",
        "dep",
        "tree",
        id,
        "--json",
        "--max-depth",
        "32",
    ];
    if caps.require(Feature::RowLimit).is_ok() {
        args.extend(["--max-rows", "500"]);
    }
    run(reader, &args)
        .and_then(|bytes| tree::parse(&bytes, id))
        .map_err(classify)
}
pub(crate) fn versions(
    reader: &optional::Reader,
    caps: &Capabilities,
    id: &str,
) -> Result<history::History, Unavailable> {
    caps.require(Feature::Versions)?;
    validate_id(id).map_err(classify)?;
    run(reader, &["--readonly", "versions", id, "--json"])
        .and_then(|bytes| history::parse(&bytes, id))
        .map_err(classify)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Issue {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub design: String,
    #[serde(default)]
    pub acceptance_criteria: String,
    pub status: String,
    pub priority: u8,
    pub issue_type: String,
    #[serde(default)]
    pub assignee: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub dependency_count: u64,
    #[serde(default)]
    pub dependent_count: u64,
    #[serde(default)]
    pub comment_count: u64,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub closed_at: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default, deserialize_with = "deserialize_related_issues")]
    pub dependencies: Vec<RelatedIssue>,
    #[serde(default, deserialize_with = "deserialize_related_issues")]
    pub dependents: Vec<RelatedIssue>,
    #[serde(default)]
    pub comments: Vec<Comment>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct RelatedIssue {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub priority: u8,
    #[serde(default)]
    pub issue_type: String,
    #[serde(default)]
    pub dependency_type: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Comment {
    #[serde(default)]
    pub author: String,
    pub text: String,
    #[serde(default)]
    pub created_at: String,
}

fn deserialize_related_issues<'de, D>(deserializer: D) -> Result<Vec<RelatedIssue>, D::Error>
where
    D: Deserializer<'de>,
{
    let values = Vec::<serde_json::Value>::deserialize(deserializer)?;
    Ok(values
        .into_iter()
        .filter_map(|value| serde_json::from_value(value).ok())
        .collect())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ListView {
    #[default]
    Active,
    Ready,
    Closed,
}

impl ListView {
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Ready => "ready",
            Self::Closed => "closed",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ListSort {
    #[default]
    Priority,
    Updated,
    Created,
}

impl ListSort {
    pub fn label(self) -> &'static str {
        match self {
            Self::Priority => "priority",
            Self::Updated => "updated",
            Self::Created => "created",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListOptions {
    pub view: ListView,
    pub sort: ListSort,
}

pub trait IssueSource: Send + Sync + 'static {
    fn list(&self, options: ListOptions) -> Result<Vec<Issue>>;
    fn filtered(&self, options: ListOptions, filters: &[String]) -> Result<Vec<Issue>> {
        anyhow::ensure!(filters.is_empty(), "filters unsupported");
        self.list(options)
    }
    fn show(&self, id: &str) -> Result<Issue>;
    fn revision(&self) -> Result<String>;
}

pub struct CliSource {
    pub(crate) route: Route,
    pub(crate) owner: Weak<()>,
}

impl IssueSource for CliSource {
    fn filtered(&self, options: ListOptions, filters: &[String]) -> Result<Vec<Issue>> {
        filtered_with(self, options, filters)
    }
    fn list(&self, options: ListOptions) -> Result<Vec<Issue>> {
        list_with(self, options)
    }

    fn show(&self, id: &str) -> Result<Issue> {
        show_with(self, id)
    }

    fn revision(&self) -> Result<String> {
        revision_with(self)
    }
}

pub fn list(options: ListOptions) -> Result<Vec<Issue>> {
    list_with(&Route::configured()?, options)
}

pub fn show(id: &str) -> Result<Issue> {
    show_with(&Route::configured()?, id)
}

pub fn revision() -> Result<String> {
    revision_with(&Route::configured()?)
}

fn list_with(runner: &impl CommandRunner, options: ListOptions) -> Result<Vec<Issue>> {
    filtered_with(runner, options, &[])
}

// --state is a hidden alias. bd silently prefers --status when both
// are provided, and rejects --id for its blocker-aware Ready query.
pub fn validate_filters(view: ListView, filters: &[String]) -> Result<()> {
    let mut status_key = None;
    let mut statuses = Vec::new();
    for token in filters {
        let Some((key, value)) = token.split_once('=') else {
            bail!("Use status=open, state=open or id=issue-id")
        };
        anyhow::ensure!(
            !value.is_empty()
                && !value.contains([',', '='])
                && !value.contains(char::is_whitespace)
                && !value.starts_with('-'),
            "Enter one value per filter"
        );
        match key {
            "id" => anyhow::ensure!(
                view != ListView::Ready,
                "Remove ID filters before using Ready"
            ),
            "status" | "state" => {
                anyhow::ensure!(
                    view != ListView::Closed,
                    "Closed already fixes status. Remove status/state filters first"
                );
                anyhow::ensure!(
                    status_key.is_none_or(|k| k == key),
                    "state aliases status. Use only one spelling"
                );
                status_key = Some(key);
                statuses.push(value);
            }
            _ => bail!("Expected status, state or id"),
        }
    }
    anyhow::ensure!(
        statuses.len() < 2 || !statuses.iter().any(|s| s.eq_ignore_ascii_case("all")),
        "all cannot be combined with another status"
    );
    Ok(())
}
fn filtered_with(
    runner: &impl CommandRunner,
    options: ListOptions,
    filters: &[String],
) -> Result<Vec<Issue>> {
    validate_filters(options.view, filters)?;
    let mut arguments = vec![
        "--readonly".to_owned(),
        "list".to_owned(),
        "--json".to_owned(),
        "--limit".to_owned(),
        "0".to_owned(),
    ];
    match options.view {
        ListView::Active if filters.iter().any(|f| !f.starts_with("id=")) => {}
        ListView::Active => {
            arguments.extend(["--status".to_owned(), "open,in_progress,blocked".to_owned()])
        }
        ListView::Ready => arguments.push("--ready".to_owned()),
        ListView::Closed => arguments.extend(["--status".to_owned(), "closed".to_owned()]),
    }
    arguments.extend(filters.iter().map(|token| format!("--{token}")));
    arguments.extend(["--sort".to_owned(), options.sort.label().to_owned()]);
    if options.sort != ListSort::Priority {
        arguments.push("--reverse".to_owned());
    }
    let references: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let output = run(runner, &references).map_err(|error| {
        if filters.is_empty() {
            error
        } else {
            anyhow::anyhow!("{}", classify(error))
        }
    })?;
    parse_issues(&output)
        .map_err(|error| anyhow::anyhow!("bd list returned unexpected JSON: {error:#}"))
}

fn show_with(runner: &impl CommandRunner, id: &str) -> Result<Issue> {
    let id_argument = format!("--id={id}");
    let output = run(
        runner,
        &[
            "--readonly",
            "show",
            &id_argument,
            "--json",
            "--include-comments",
            "--include-dependents",
        ],
    )?;
    parse_issue(&output, id)
        .map_err(|error| anyhow::anyhow!("bd show returned unexpected JSON: {error:#}"))
}

#[derive(Deserialize)]
struct VersionControlStatus {
    branch: String,
    commit: String,
}

fn revision_with(runner: &impl CommandRunner) -> Result<String> {
    let output = run(runner, &["--readonly", "vc", "status", "--json"])?;
    let status: VersionControlStatus = parse_response(&output)
        .map_err(|error| anyhow::anyhow!("bd vc status returned unexpected JSON: {error:#}"))?;
    Ok(format!("{}:{}", status.branch, status.commit))
}

struct CommandResult {
    success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

trait CommandRunner {
    fn run(&self, arguments: &[&str]) -> io::Result<CommandResult>;
}

/// Each reader owns its checkout. Switching never changes the process directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Direct,
    Vega(PathBuf),
}

impl Route {
    fn parse(value: Option<&OsStr>) -> io::Result<Self> {
        match value {
            None => Ok(Self::Direct),
            Some(v) if v == "bd" => Ok(Self::Direct),
            Some(v) if v == "vega" => Ok(Self::Vega(std::env::current_dir()?)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "BTUI_BD must be bd or vega",
            )),
        }
    }

    pub fn configured() -> io::Result<Self> {
        Self::parse(std::env::var_os("BTUI_BD").as_deref())
    }

    /// Only a direct bd session can opt back into upstream integrations.
    pub(crate) fn opted_in(&self, setting: Option<&OsStr>) -> bool {
        matches!(self, Self::Direct) && setting == Some(OsStr::new("1"))
    }

    fn command(&self) -> Command {
        match self {
            Self::Direct => without_migration_consent("bd"),
            Self::Vega(checkout) => {
                let mut cmd = without_migration_consent("vega");
                cmd.args(["bd", "run", "--", "-C"]).arg(checkout);
                cmd
            }
        }
    }
}

pub(crate) fn without_migration_consent(program: &str) -> Command {
    let mut command = Command::new(program);
    for key in [
        "BD_ALLOW_MIGRATE",
        "BD_ALLOW_REMOTE_MIGRATE",
        "BD_IGNORE_SCHEMA_SKEW",
    ] {
        command.env_remove(key);
    }
    command
}

impl CommandRunner for CliSource {
    fn run(&self, arguments: &[&str]) -> io::Result<CommandResult> {
        match self.route {
            Route::Direct => self.route.run(arguments),
            // Cancel pending and running Vega reads when their App is dropped.
            Route::Vega(_) => optional::Reader {
                route: self.route.clone(),
                owner: self.owner.clone(),
                request: self.owner.clone(),
            }
            .run(arguments),
        }
    }
}

impl CommandRunner for Route {
    fn run(&self, arguments: &[&str]) -> io::Result<CommandResult> {
        let output = self.command().args(arguments).output()?;
        Ok(CommandResult {
            success: output.status.success(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

fn run(runner: &impl CommandRunner, arguments: &[&str]) -> Result<Vec<u8>> {
    let output = runner
        .run(arguments)
        .context("could not start bd reader; check BTUI_BD and the selected program on PATH")?;

    checked_output(output)
}

fn checked_output(output: CommandResult) -> Result<Vec<u8>> {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if !output.success {
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let diagnostics: Vec<_> = [stderr.as_str(), stdout.as_str()]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect();
        if diagnostics.is_empty() {
            bail!("bd failed without a diagnostic");
        }
        // Keep both streams verbatim: structured errors carry optional code/hint
        // fields, and plain notices must not hide a stdout command failure.
        let detail = diagnostics.join("\n");
        if diagnostics.iter().any(|text| {
            serde_json::from_str::<serde_json::Value>(text).is_ok_and(|value| {
                value["code"] == "proxy.readonly.unsupported"
                    || value["data"]["code"] == "proxy.readonly.unsupported"
            })
        }) {
            bail!(
                "bd refuses read-only access via proxied-server. Ask the owner for a supported workspace. bd failed: {detail}"
            );
        }
        let lower = detail.to_ascii_lowercase();
        if lower.contains("schema version mismatch")
            || lower.contains("cannot migrate")
            || lower.contains("newer schema")
            || lower.contains("migration required")
            || lower.contains("bd migrate schema")
        {
            bail!(
                "Schema mismatch. Ask the owner before irreversible migration. bd failed: {detail}"
            );
        }
        bail!("bd failed: {detail}");
    }
    if !stderr.is_empty() {
        bail!("bd returned a diagnostic: {stderr}");
    }
    Ok(output.stdout)
}

// Keep metadata alongside the untouched payload. A truncated snapshot must not
// silently replace the complete list requested with --limit 0.
struct JsonResponse {
    data: serde_json::Value,
    pagination: Option<Pagination>,
}

#[derive(Deserialize)]
struct Pagination {
    returned: u64,
    #[serde(default)]
    total: Option<u64>,
    truncated: bool,
}

fn normalize_response(mut value: serde_json::Value) -> Result<JsonResponse> {
    let mut pagination = None;
    if let Some(object) = value.as_object_mut() {
        if let Some(version) = object.get("schema_version")
            && version.as_u64() != Some(1)
        {
            bail!("unsupported bd schema_version {version}; btui supports schema 1");
        }
        // A data field alone can belong to a legacy object. Both keys form
        // the envelope marker; typed parsing still rejects incomplete shapes.
        if object.contains_key("data") && object.contains_key("schema_version") {
            if let Some(meta) = object.remove("pagination") {
                pagination =
                    Some(serde_json::from_value(meta).context("invalid bd envelope pagination")?);
            }
            value = object.remove("data").expect("checked data");
        }
    }
    Ok(JsonResponse {
        data: value,
        pagination,
    })
}

fn parse_response<T: serde::de::DeserializeOwned>(json: &[u8]) -> Result<T> {
    let response = normalize_response(serde_json::from_slice(json)?)?;
    if response.data.get("error").is_some() {
        bail!("bd returned an error: {}", response.data);
    }
    if let Some(meta) = response.pagination
        && meta.truncated
    {
        bail!(
            "bd returned a truncated snapshot ({} returned, total {:?}); refresh with a compatible bd",
            meta.returned,
            meta.total
        );
    }
    Ok(serde_json::from_value(response.data)?)
}

fn parse_issues(json: &[u8]) -> Result<Vec<Issue>> {
    let rows: Vec<serde_json::Value> = parse_response(json)?;
    rows.into_iter()
        .map(|row| {
            anyhow::ensure!(row.is_object(), "expected named issue fields");
            let issue: Issue = serde_json::from_value(row)?;
            anyhow::ensure!(
                !issue.id.trim().is_empty() && !issue.status.trim().is_empty(),
                "missing issue identity or status"
            );
            Ok(issue)
        })
        .collect()
}

fn parse_issue(json: &[u8], id: &str) -> Result<Issue> {
    let mut issues = parse_issues(json)?;
    anyhow::ensure!(issues.len() == 1, "expected exactly one issue");
    let issue = issues.pop().context("bd show returned no issue")?;
    anyhow::ensure!(issue.id == id, "bd show returned a different issue");
    Ok(issue)
}

// A feed is an optional invalidation hint, never a replacement for bd list/show.
// A sparse journal row cannot stand in for enriched list/show output.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Create,
    Update,
    Close,
    Delete,
    DepAdd,
    DepRemove,
    Comment,
}

#[derive(Debug, Deserialize)]
struct Projection {
    id: String,
    #[serde(default)]
    is_blocked: bool,
}

#[derive(Debug, Deserialize)]
struct Record {
    seq: u64,
    op: Operation,
    issue_id: String,
    // Required even when the value is explicitly null.
    #[serde(deserialize_with = "Option::deserialize")]
    issue: Option<Projection>,
}

// Retain at most one affected identity. Mixed bursts, graph changes and
// uncertain coverage promote to full invalidation without a growing queue.
#[derive(Clone, Debug, Default)]
pub struct EventUpdate {
    pub changed: bool,
    pub affected: Option<String>,
    pub error: Option<String>,
}

#[derive(Default)]
struct EventState {
    update: EventUpdate,
    // seen validates wire order. Only a successful post-notification list
    // can acknowledge delivered and advance the restart cursor.
    seen: u64,
    delivered: Option<u64>,
    in_flight: Option<u64>,
    rebaselining: bool,
    cursor: u64,
    end: Option<FeedEnd>,
}

#[derive(Clone)]
enum FeedEnd {
    Unavailable,
    Rebaseline(u64),
    Interrupted(String),
    Failed(String),
}

pub struct EventMonitor {
    state: std::sync::Arc<std::sync::Mutex<EventState>>,
    stop: std::sync::mpsc::Sender<()>,
    worker: Option<std::thread::JoinHandle<()>>,
}

const EVENT_RECORD_LIMIT: u64 = 4 * 1024 * 1024;
const EVENT_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

#[cfg(test)]
impl EventMonitor {
    pub(crate) fn fixture() -> Self {
        Self {
            state: Default::default(),
            stop: std::sync::mpsc::channel().0,
            worker: None,
        }
    }

    pub(crate) fn feed_update(&self, seq: u64, id: &str) {
        let row = serde_json::json!({"seq":seq,"op":"update","issue_id":id,"issue":{"id":id}});
        read_event_output(format!("{row}\n").as_bytes(), &self.state);
        assert_eq!(self.state.lock().unwrap().seen, seq);
    }
}

impl EventMonitor {
    pub fn start(route: &Route) -> Result<Option<Self>> {
        // Vega central buffers output and bounds command lifetimes. Do not
        // start an endless follower or try a direct bd when it times out.
        match route {
            Route::Vega(_) => Ok(None),
            Route::Direct => Self::spawn(event_command, EVENT_RETRY).map(Some),
        }
    }

    fn spawn(
        command: impl Fn(u64) -> Command + Send + 'static,
        retry: std::time::Duration,
    ) -> Result<Self> {
        use std::sync::{Arc, Mutex, mpsc};
        let state = Arc::new(Mutex::new(EventState::default()));
        let shared = Arc::clone(&state);
        let (stop, stopped) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("btui-bd-events".into())
            .spawn(move || {
                loop {
                    if stopped.try_recv().is_ok() {
                        break;
                    }
                    let cursor = {
                        let mut state = shared.lock().expect("events state poisoned");
                        state.end = None;
                        state.delivered = None;
                        state.seen = state.cursor;
                        state.cursor
                    };
                    let outcome = follow_events(command(cursor), &shared, &stopped);
                    let Some(outcome) = outcome else { break };
                    let mut state = shared.lock().expect("events state poisoned");
                    state.delivered = None;
                    state.in_flight = None;
                    state.update.affected = None;
                    match outcome {
                        FeedEnd::Unavailable => {
                            state.cursor = 0;
                            state.seen = 0;
                            state.update.error = None;
                        }
                        FeedEnd::Rebaseline(head) => {
                            state.cursor = 0;
                            state.rebaselining = true;
                            state.seen = head;
                            state.update.changed = true;
                            state.update.error =
                                Some("event history expired; refreshing from bd".into());
                        }
                        FeedEnd::Interrupted(error) => {
                            state.seen = state.cursor;
                            state.update.changed = true;
                            state.update.error = Some(error);
                        }
                        FeedEnd::Failed(error) => {
                            state.cursor = 0;
                            state.seen = 0;
                            state.update.changed = true;
                            state.update.error = Some(error);
                        }
                    }
                    drop(state);
                    if stopped.recv_timeout(retry).is_ok() {
                        break;
                    }
                    // Never lose a pruned head because reconciliation was slow
                    // or failed. Polling and manual refresh can still recover.
                    while shared.lock().expect("events state poisoned").rebaselining {
                        if stopped
                            .recv_timeout(std::time::Duration::from_millis(50))
                            .is_ok()
                        {
                            return;
                        }
                    }
                }
            })
            .context("could not start the bd event monitor")?;
        Ok(Self {
            state,
            stop,
            worker: Some(worker),
        })
    }

    pub fn poll(&self) -> EventUpdate {
        let mut state = self.state.lock().expect("events state poisoned");
        if state.update.changed {
            state.delivered = Some(state.seen);
        }
        EventUpdate {
            affected: state.update.affected.take(),
            changed: std::mem::take(&mut state.update.changed),
            error: state.update.error.clone(),
        }
    }

    pub fn begin_list(&self) {
        let mut state = self.state.lock().expect("events state poisoned");
        state.in_flight = state.delivered;
    }

    pub fn acknowledge_list(&self) {
        let mut state = self.state.lock().expect("events state poisoned");
        if let Some(seq) = state.in_flight.take() {
            state.cursor = seq;
            state.rebaselining = false;
            if state.delivered == Some(seq) {
                state.delivered = None;
            }
        }
    }
}

impl Drop for EventMonitor {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn event_command(cursor: u64) -> Command {
    let mut command = Route::Direct.command();
    command.args([
        "--readonly",
        "events",
        "tail",
        "--since",
        &cursor.to_string(),
        "--follow",
        "--json",
    ]);
    command
}

fn follow_events(
    mut command: Command,
    state: &std::sync::Arc<std::sync::Mutex<EventState>>,
    stopped: &std::sync::mpsc::Receiver<()>,
) -> Option<FeedEnd> {
    use std::{process::Stdio, sync::Arc, time::Duration};
    let mut child = match command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            return Some(FeedEnd::Failed(format!(
                "could not start bd events: {error}"
            )));
        }
    };
    // The previous follower's diagnostic no longer describes this process.
    // An idle follower emits no readiness record or events, so reset only
    // after spawn succeeds; its readers/exit handling report any new failure.
    state.lock().expect("events state poisoned").update.error = None;
    let output = child.stdout.take().expect("piped stdout");
    let errors = child.stderr.take().expect("piped stderr");
    let output_state = Arc::clone(state);
    let error_state = Arc::clone(state);
    // Readers never wait for UI consumption and never retain an unbounded queue.
    let stdout = std::thread::spawn(move || read_event_output(output, &output_state));
    let stderr = std::thread::spawn(move || read_event_errors(errors, &error_state));
    let mut cancelled = false;
    let exit = loop {
        if stopped.recv_timeout(Duration::from_millis(50)).is_ok() {
            cancelled = true;
            break None;
        }
        if state.lock().expect("events state poisoned").end.is_some() {
            break None;
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(error) => {
                set_feed_end(
                    state,
                    FeedEnd::Failed(format!("bd events wait failed: {error}")),
                );
                break None;
            }
        }
    };
    // Also reap after cancellation or parser failure, before joining pipe readers.
    let _ = child.kill();
    let _ = child.wait();
    let _ = stdout.join();
    let _ = stderr.join();
    if cancelled {
        return None;
    }
    let mut state = state.lock().expect("events state poisoned");
    Some(state.end.take().unwrap_or_else(|| {
        FeedEnd::Interrupted(format!(
            "bd events stopped{}; polling continues",
            exit.map_or(String::new(), |s| format!(" ({s})"))
        ))
    }))
}

fn set_feed_end(state: &std::sync::Mutex<EventState>, end: FeedEnd) {
    let mut state = state.lock().expect("events state poisoned");
    if state.end.is_none() {
        state.end = Some(end);
    }
}

fn read_event_output(reader: impl io::Read, state: &std::sync::Mutex<EventState>) {
    use io::{BufRead, Read};
    let mut reader = io::BufReader::new(reader);
    let mut record = Vec::new();
    loop {
        let remaining = EVENT_RECORD_LIMIT.saturating_sub(record.len() as u64);
        let read = reader
            .by_ref()
            .take(remaining + 1)
            .read_until(b'\n', &mut record);
        match read {
            Ok(0) => {
                if !record.iter().all(u8::is_ascii_whitespace) {
                    set_feed_end(state, FeedEnd::Failed("incomplete bd event record".into()));
                }
                return;
            }
            Err(error) => {
                set_feed_end(
                    state,
                    FeedEnd::Failed(format!("could not read bd events: {error}")),
                );
                return;
            }
            _ => {}
        }
        if record.len() as u64 > EVENT_RECORD_LIMIT {
            set_feed_end(
                state,
                FeedEnd::Failed("bd event exceeds the 4 MiB record limit".into()),
            );
            return;
        }
        if record.iter().all(u8::is_ascii_whitespace) {
            record.clear();
            continue;
        }
        match serde_json::from_slice::<serde_json::Value>(&record) {
            Ok(value) => {
                let result = accept_event(value, &mut state.lock().expect("events state poisoned"));
                if let Err(end) = result {
                    set_feed_end(state, end);
                    return;
                }
                record.clear();
            }
            // Initial errors can be pretty-printed JSON; mid-follow records are JSONL.
            Err(error) if error.is_eof() => {}
            Err(_) => {
                set_feed_end(state, FeedEnd::Failed("malformed bd event JSON".into()));
                return;
            }
        }
    }
}

fn accept_event(value: serde_json::Value, state: &mut EventState) -> Result<(), FeedEnd> {
    let value = normalize_response(value)
        .map_err(|error| FeedEnd::Failed(format!("bd events: {error:#}; polling continues")))?
        .data;
    let invalid = || {
        FeedEnd::Failed(format!(
            "unsupported bd event record: {value}; polling continues"
        ))
    };
    if value.get("error").is_some() || value.get("code").is_some() {
        if value["code"] == "events_journal_truncated" {
            return Err(FeedEnd::Rebaseline(
                value["head"].as_u64().ok_or_else(invalid)?,
            ));
        }
        return Err(invalid());
    }
    // Serde also accepts positional arrays for structs and named objects
    // for enums. The journal uses named records and string operations.
    if !value.get("op").is_some_and(serde_json::Value::is_string)
        || value
            .get("issue")
            .is_some_and(|issue| !issue.is_null() && !issue.is_object())
    {
        return Err(invalid());
    }
    let record = Record::deserialize(&value).map_err(|_| invalid())?;
    let Record {
        seq,
        op,
        issue_id,
        issue,
    } = record;
    if seq == 0
        || issue_id.is_empty()
        || match &issue {
            Some(row) => row.id != issue_id,
            None => !matches!(
                op,
                Operation::Delete | Operation::DepAdd | Operation::DepRemove
            ),
        }
    {
        return Err(invalid());
    }
    if seq <= state.seen {
        return Ok(());
    }
    if seq != state.seen + 1 {
        return Err(FeedEnd::Failed(
            "gap in bd events; rebuilding from bd".into(),
        ));
    }
    // A blocked projection may be a derived cascade. Even an unblocked
    // projection says nothing about ready membership or ordering.
    let targeted = matches!(op, Operation::Update | Operation::Comment)
        && issue.is_some_and(|row| !row.is_blocked)
        && (!state.update.changed || state.update.affected.as_ref() == Some(&issue_id));
    state.update.affected = targeted.then_some(issue_id);
    state.seen = seq;
    state.update.changed = true;
    state.update.error = None;
    Ok(())
}

fn read_event_errors(reader: impl io::Read, state: &std::sync::Mutex<EventState>) {
    use io::{BufRead, Read};
    let mut reader = io::BufReader::new(reader);
    let mut diagnostic = Vec::new();
    loop {
        let remaining = 8192_usize.saturating_sub(diagnostic.len());
        match reader
            .by_ref()
            .take(remaining as u64 + 1)
            .read_until(b'\n', &mut diagnostic)
        {
            Ok(0) if diagnostic.is_empty() => return,
            Err(_) => {
                set_feed_end(
                    state,
                    FeedEnd::Failed("could not read bd event diagnostics".into()),
                );
                return;
            }
            Ok(count) => {
                let text = String::from_utf8_lossy(&diagnostic);
                if diagnostic.iter().all(u8::is_ascii_whitespace) {
                    diagnostic.clear();
                    continue;
                }
                // Pretty-printed structured errors need the complete bounded
                // document; a plain line remains an immediate visible fallback.
                if count > 0
                    && diagnostic.len() <= 8192
                    && text.trim_start().starts_with('{')
                    && serde_json::from_slice::<serde_json::Value>(&diagnostic)
                        .is_err_and(|e| e.is_eof())
                {
                    continue;
                }
                let message = text.trim();
                if message == r#"Error: unknown command "events" for "bd""#
                    || message
                        .starts_with("note: the events journal is disabled for this workspace")
                {
                    set_feed_end(state, FeedEnd::Unavailable);
                } else {
                    set_feed_end(state, FeedEnd::Failed(format!("bd events: {message}")));
                }
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, io};

    use super::*;

    #[test]
    fn union_filters_keep_sort_and_ready_semantics() {
        let filters = ["state=open", "state=closed", "id=a", "id=b"].map(String::from);
        let runner = FakeRunner::succeeds(b"[]");
        assert!(
            filtered_with(
                &runner,
                ListOptions {
                    view: ListView::Active,
                    sort: ListSort::Updated
                },
                &filters
            )
            .unwrap()
            .is_empty()
        );
        assert_eq!(
            runner.calls.borrow()[0],
            [
                "--readonly",
                "list",
                "--json",
                "--limit",
                "0",
                "--state=open",
                "--state=closed",
                "--id=a",
                "--id=b",
                "--sort",
                "updated",
                "--reverse"
            ]
        );
        assert!(validate_filters(ListView::Ready, &filters).is_err());
        assert!(validate_filters(ListView::Closed, &filters).is_err());
        for pair in [
            ["status=all", "status=open"],
            ["state=open", "status=closed"],
            ["id=foo", "id=a,b"],
        ] {
            assert!(validate_filters(ListView::Active, &pair.map(String::from)).is_err());
        }
        let runner = FakeRunner::succeeds(b"[]");
        filtered_with(
            &runner,
            ListOptions {
                view: ListView::Ready,
                sort: ListSort::Priority,
            },
            &filters[..2],
        )
        .unwrap();
        assert_eq!(
            runner.calls.borrow()[0],
            [
                "--readonly",
                "list",
                "--json",
                "--limit",
                "0",
                "--ready",
                "--state=open",
                "--state=closed",
                "--sort",
                "priority"
            ]
        );
    }
    const LIST_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/bd-list.json");
    const SHOW_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/bd-show.json");

    struct FakeRunner {
        result: RefCell<Option<io::Result<CommandResult>>>,
        calls: RefCell<Vec<Vec<String>>>,
    }

    impl FakeRunner {
        fn succeeds(stdout: &[u8]) -> Self {
            Self::returns(Ok(CommandResult {
                success: true,
                stdout: stdout.to_vec(),
                stderr: Vec::new(),
            }))
        }

        fn exits_with(stderr: &str) -> Self {
            Self::returns(Ok(CommandResult {
                success: false,
                stdout: Vec::new(),
                stderr: stderr.as_bytes().to_vec(),
            }))
        }

        fn returns(result: io::Result<CommandResult>) -> Self {
            Self {
                result: RefCell::new(Some(result)),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, arguments: &[&str]) -> io::Result<CommandResult> {
            self.calls.borrow_mut().push(
                arguments
                    .iter()
                    .map(|argument| (*argument).to_owned())
                    .collect(),
            );
            self.result
                .borrow_mut()
                .take()
                .expect("fake runner called more than once")
        }
    }

    // These are actual CLI captures from separate disposable embedded stores,
    // not hand-written approximations of the releases' wire contracts.
    #[test]
    fn released_cli_contracts_match_every_view_sort_and_enriched_read() {
        for fixture in [
            include_str!("../tests/fixtures/bd-1.2.2.json"),
            include_str!("../tests/fixtures/bd-1.3.0.json"),
            include_str!("../tests/fixtures/bd-1.2.2-json-matrix.json"),
            include_str!("../tests/fixtures/bd-1.3.0-json-unset.json"),
            include_str!("../tests/fixtures/bd-1.3.4-json-unset.json"),
            include_str!("../tests/fixtures/bd-1.4.0-json-unset.json"),
            include_str!("../tests/fixtures/bd-1.3.0-json-0.json"),
            include_str!("../tests/fixtures/bd-1.3.0-json-1.json"),
        ] {
            let fixture: serde_json::Value = serde_json::from_str(fixture).unwrap();
            let captures = fixture["captures"].as_array().unwrap();
            let replay = |name: &str| {
                let capture = captures.iter().find(|c| c["name"] == name).unwrap();
                assert_eq!(capture["success"], true);
                FakeRunner::succeeds(capture["stdout"].as_str().unwrap().as_bytes())
            };
            let assert_command = |runner: FakeRunner, name: &str| {
                let capture = captures.iter().find(|c| c["name"] == name).unwrap();
                let expected: Vec<String> =
                    serde_json::from_value(capture["args"].clone()).unwrap();
                assert_eq!(runner.calls.into_inner(), [expected]);
            };
            for view in [ListView::Active, ListView::Ready, ListView::Closed] {
                for sort in [ListSort::Priority, ListSort::Updated, ListSort::Created] {
                    let name = format!("{}-{}", view.label(), sort.label());
                    let runner = replay(&name);
                    let issues = list_with(&runner, ListOptions { view, sort }).unwrap();
                    let mut ids: Vec<_> = issues.iter().map(|issue| issue.id.as_str()).collect();
                    let capture = captures.iter().find(|c| c["name"] == name).unwrap();
                    let raw: serde_json::Value =
                        serde_json::from_str(capture["stdout"].as_str().unwrap()).unwrap();
                    let rows = raw.get("data").unwrap_or(&raw).as_array().unwrap();
                    assert!(
                        ids.iter()
                            .copied()
                            .eq(rows.iter().map(|row| row["id"].as_str().unwrap()))
                    );
                    ids.sort();
                    let expected = match view {
                        ListView::Active => vec!["compat-blocked", "compat-child", "compat-ready"],
                        ListView::Ready => vec!["compat-ready"],
                        ListView::Closed => vec!["compat-closed"],
                    };
                    assert_eq!(ids, expected);
                    if view == ListView::Active {
                        let blocked = issues.iter().find(|i| i.id == "compat-blocked").unwrap();
                        assert_eq!(blocked.status, "open");
                        assert_eq!(blocked.dependency_count, 1);
                        assert_eq!(blocked.comment_count, 1);
                        // List edges are IDs, not enriched RelatedIssue records.
                        assert!(blocked.dependencies.is_empty());
                    }
                    assert_command(runner, &name);
                }
            }
            let runner = replay("show");
            let issue = show_with(&runner, "compat-blocked").unwrap();
            assert_eq!(issue.dependencies[0].id, "compat-ready");
            assert_eq!(issue.dependents[0].id, "compat-child");
            assert_eq!(issue.comments[0].text, "A fixture comment");
            assert_eq!(issue.design, "");
            assert_eq!(issue.labels, Vec::<String>::new());
            assert_command(runner, "show");
            let runner = replay("revision");
            assert!(revision_with(&runner).unwrap().starts_with("main:"));
            assert_command(runner, "revision");
            let missing = captures.iter().find(|c| c["name"] == "missing").unwrap();
            let stdout = missing["stdout"].as_str().unwrap();
            let stderr = missing["stderr"].as_str().unwrap();
            let runner = FakeRunner::returns(Ok(CommandResult {
                success: false,
                stdout: stdout.as_bytes().to_vec(),
                stderr: stderr.as_bytes().to_vec(),
            }));
            let error = show_with(&runner, "compat-missing")
                .unwrap_err()
                .to_string();
            assert!(error.contains("bd failed:"));
            for text in [stdout, stderr] {
                if !text.trim().is_empty() {
                    assert!(error.contains(text.trim()));
                }
            }
        }
    }

    #[test]
    fn captured_empty_errors_and_event_framing_replay_in_every_json_mode() {
        for fixture in [
            include_str!("../tests/fixtures/bd-1.2.2-json-matrix.json"),
            include_str!("../tests/fixtures/bd-1.3.0-json-unset.json"),
            include_str!("../tests/fixtures/bd-1.3.4-json-unset.json"),
            include_str!("../tests/fixtures/bd-1.4.0-json-unset.json"),
            include_str!("../tests/fixtures/bd-1.3.0-json-0.json"),
            include_str!("../tests/fixtures/bd-1.3.0-json-1.json"),
        ] {
            let fixture: serde_json::Value = serde_json::from_str(fixture).unwrap();
            let mut pruned_head = None;
            for capture in fixture["captures"].as_array().unwrap() {
                let name = capture["name"].as_str().unwrap();
                let stdout = capture["stdout"].as_str().unwrap().as_bytes();
                let stderr = capture["stderr"].as_str().unwrap().as_bytes();
                if name == "empty" {
                    assert!(parse_issues(stdout).unwrap().is_empty());
                }
                if name.contains("error") {
                    assert_eq!(capture["success"], false);
                    let runner = FakeRunner::returns(Ok(CommandResult {
                        success: false,
                        stdout: stdout.to_vec(),
                        stderr: stderr.to_vec(),
                    }));
                    let error = run(&runner, &[]).unwrap_err().to_string();
                    assert_ne!(error, "bd failed without a diagnostic");
                    for bytes in [stdout, stderr] {
                        let text = std::str::from_utf8(bytes).unwrap().trim();
                        if !text.is_empty() {
                            assert!(error.contains(text));
                        }
                    }
                }
                if name.starts_with("events-") && !name.contains("error") {
                    let state = std::sync::Mutex::new(EventState::default());
                    if name == "events-operations" {
                        state.lock().unwrap().seen = pruned_head.expect("missing truncation head");
                    }
                    read_event_output(stdout, &state);
                    read_event_errors(stderr, &state);
                    match name {
                        "events-initial-truncated" | "events-midstream-truncated" => {
                            let Some(FeedEnd::Rebaseline(head)) = state.lock().unwrap().end else {
                                panic!("expected pruning diagnostic");
                            };
                            pruned_head = Some(head);
                        }
                        "events-operations" => {
                            let state = state.lock().unwrap();
                            assert!(state.end.is_none());
                            assert_eq!(
                                state.seen,
                                pruned_head.unwrap()
                                    + std::str::from_utf8(stdout).unwrap().lines().count() as u64
                            );
                            assert!(state.update.changed && state.update.affected.is_none());
                            assert_eq!(state.cursor, 0);
                        }
                        "events-enabled" => {
                            let state = state.lock().unwrap();
                            assert!(state.end.is_none());
                            assert!(state.update.changed);
                        }
                        "events-disabled" => assert!(matches!(
                            state.lock().unwrap().end,
                            Some(FeedEnd::Unavailable)
                        )),
                        _ => {}
                    }
                }
                if name == "pagination" && fixture["envelope"] == "1" {
                    let response =
                        normalize_response(serde_json::from_slice(stdout).unwrap()).unwrap();
                    assert!(response.data.is_array());
                    let meta = response.pagination.unwrap();
                    assert!(meta.truncated);
                    assert_eq!(meta.returned, 1);
                    assert_eq!(meta.total, Some(2));
                }
            }
        }
    }

    #[test]
    fn envelopes_preserve_payloads_and_validate_schema_and_pagination() {
        let legacy: serde_json::Value = serde_json::from_slice(LIST_FIXTURE).unwrap();
        let wrapped = serde_json::json!({"schema_version":1,"data":legacy,
            "pagination":{"returned":2,"total":2,"truncated":false}, "future":true});
        assert_eq!(
            parse_issues(&serde_json::to_vec(&wrapped).unwrap()).unwrap(),
            parse_issues(LIST_FIXTURE).unwrap()
        );
        assert!(
            parse_issues(br#"{"schema_version":1,"data":[]}"#)
                .unwrap()
                .is_empty()
        );
        for (input, expected) in [
            (
                r#"{"schema_version":2,"data":[]}"#,
                "unsupported bd schema_version 2",
            ),
            (
                r#"{"schema_version":"1","data":[]}"#,
                "unsupported bd schema_version",
            ),
            (r#"{"data":[]}"#, "invalid type"),
            (r#"{"schema_version":1}"#, "invalid type"),
            (r#"{"schema_version":1,"data":null}"#, "invalid type"),
            (
                r#"{"schema_version":1,"data":[],"pagination":{}}"#,
                "invalid bd envelope pagination",
            ),
            (
                r#"{"schema_version":1,"data":[],"pagination":{"returned":0,"truncated":true}}"#,
                "truncated snapshot",
            ),
            (
                r#"{"schema_version":1,"data":{"error":"denied","code":"refused","hint":"retry"}}"#,
                "denied",
            ),
        ] {
            let runner = FakeRunner::succeeds(input.as_bytes());
            let error = list_with(&runner, ListOptions::default())
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn legacy_objects_with_data_fields_are_not_mistaken_for_envelopes() {
        let runner = FakeRunner::succeeds(br#"{"branch":"main","commit":"abc","data":[]}"#);
        assert_eq!(revision_with(&runner).unwrap(), "main:abc");
    }

    #[test]
    fn structured_event_stderr_retains_code_and_hint_with_bounded_input() {
        for envelope in [false, true] {
            let payload = serde_json::json!({"error":"denied: backend not supported","code":"refused","hint":"retry"});
            let value = if envelope {
                serde_json::json!({"schema_version":1,"data":payload})
            } else {
                payload
            };
            let json = serde_json::to_vec_pretty(&value).unwrap();
            let state = std::sync::Mutex::new(EventState::default());
            read_event_errors(json.as_slice(), &state);
            let state = state.lock().unwrap();
            let Some(FeedEnd::Failed(message)) = &state.end else {
                panic!("expected fallback")
            };
            for field in ["denied: backend not supported", "refused", "retry"] {
                assert!(message.contains(field));
            }
        }
        let state = std::sync::Mutex::new(EventState::default());
        let oversized = format!("{{\"error\":\"{}", "x".repeat(10000));
        read_event_errors(oversized.as_bytes(), &state);
        let state = state.lock().unwrap();
        let Some(FeedEnd::Failed(message)) = &state.end else {
            panic!("expected bounded fallback")
        };
        assert!(message.len() < 8300);
    }

    #[test]
    fn both_failure_streams_and_success_diagnostics_remain_visible() {
        for envelope in [false, true] {
            let payload = serde_json::json!({"error":"denied","code":"refused","hint":"retry"});
            let error = if envelope {
                serde_json::json!({"schema_version":1,"data":payload})
            } else {
                payload
            };
            for stdout_error in [false, true] {
                let json = serde_json::to_vec(&error).unwrap();
                let runner = FakeRunner::returns(Ok(CommandResult {
                    success: false,
                    stdout: if stdout_error {
                        json.clone()
                    } else {
                        Vec::new()
                    },
                    stderr: if stdout_error {
                        b"plain notice".to_vec()
                    } else {
                        json
                    },
                }));
                let message = list_with(&runner, ListOptions::default())
                    .unwrap_err()
                    .to_string();
                for expected in ["denied", "refused", "retry"] {
                    assert!(message.contains(expected));
                }
                if stdout_error {
                    assert!(message.contains("plain notice"));
                }
            }
        }
        let runner = FakeRunner::returns(Ok(CommandResult {
            success: true,
            stdout: b"[]".to_vec(),
            stderr: b"unexpected warning".to_vec(),
        }));
        assert!(
            list_with(&runner, ListOptions::default())
                .unwrap_err()
                .to_string()
                .contains("unexpected warning")
        );
    }

    #[test]
    fn enveloped_initial_truncation_and_raw_midstream_truncation_keep_framing() {
        for input in [
            "{\n  \"schema_version\":1,\n  \"data\":{\n    \"code\":\"events_journal_truncated\",\n    \"head\":42\n  }\n}\n",
            "{\"seq\":1,\"op\":\"update\",\"issue_id\":\"x\",\"issue\":{\"id\":\"x\"}}\n{\"code\":\"events_journal_truncated\",\"head\":42}\n",
        ] {
            let state = std::sync::Mutex::new(EventState::default());
            read_event_output(input.as_bytes(), &state);
            assert!(matches!(
                state.lock().unwrap().end,
                Some(FeedEnd::Rebaseline(42))
            ));
        }
        for input in [
            r#"{"schema_version":2,"data":{"seq":1}}"#,
            r#"{"data":{"head":42}}"#,
        ] {
            let state = std::sync::Mutex::new(EventState::default());
            read_event_output(format!("{input}\n").as_bytes(), &state);
            assert!(matches!(
                state.lock().unwrap().end,
                Some(FeedEnd::Failed(_))
            ));
            assert_eq!(state.lock().unwrap().cursor, 0);
        }
    }

    #[test]
    fn proxy_refusal_explains_the_limit_without_retrying_writable() {
        let diagnostic = r#"{"code":"proxy.readonly.unsupported","error":"strict readonly is unavailable","mutates":false,"reason":"design","schema_version":1}"#;
        for text in [
            diagnostic.to_owned(),
            format!(r#"{{"schema_version":1,"data":{diagnostic}}}"#),
        ] {
            let runner = FakeRunner::returns(Ok(CommandResult {
                success: false,
                stdout: text.as_bytes().to_vec(),
                stderr: b"notice".to_vec(),
            }));
            let error = run(&runner, &["--readonly", "list", "--json"])
                .unwrap_err()
                .to_string();
            assert!(error.starts_with("bd refuses read-only access via proxied-server"));
            assert!(error.contains(&text) && error.contains("notice"));
            assert_eq!(runner.calls.borrow().len(), 1);
        }
    }

    #[test]
    fn schema_refusal_keeps_the_upstream_migration_guidance() {
        for (capture, versions) in [
            (
                include_str!("../tests/fixtures/bd-1.3.0-schema-refusal.json"),
                "database is at v53, binary expects v66",
            ),
            (
                include_str!("../tests/fixtures/bd-1.4.0-schema-refusal.json"),
                "database is at v66, binary expects v74",
            ),
        ] {
            let fixture: serde_json::Value = serde_json::from_str(capture).unwrap();
            let diagnostic = fixture["stderr"].as_str().unwrap();
            let runner = FakeRunner::exits_with(diagnostic);
            let error = list_with(&runner, ListOptions::default())
                .unwrap_err()
                .to_string();
            assert!(error.contains(versions));
            assert!(error.contains("irreversible migration"));
            assert!(error.ends_with(diagnostic.trim()));
        }
    }

    #[test]
    fn event_command_is_readonly_json_and_resumes_the_given_cursor() {
        let command = event_command(42);
        assert_eq!(command.get_program(), "bd");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "--readonly",
                "events",
                "tail",
                "--since",
                "42",
                "--follow",
                "--json"
            ]
        );
    }

    #[test]
    fn only_the_batch_seen_before_list_dispatch_can_be_acknowledged() {
        let monitor = EventMonitor::fixture();
        let notify = |seq| {
            let record = serde_json::json!({"seq":seq,"op":"update","issue_id":"x",
                "issue":{"id":"x","title":"historical"}});
            assert!(accept_event(record, &mut monitor.state.lock().unwrap()).is_ok());
            assert!(monitor.poll().changed);
        };
        monitor.begin_list();
        notify(1);
        monitor.acknowledge_list();
        assert_eq!(monitor.state.lock().unwrap().cursor, 0);
        monitor.begin_list();
        notify(2);
        monitor.acknowledge_list();
        assert_eq!(monitor.state.lock().unwrap().cursor, 1);
        monitor.begin_list();
        // Failed/superseded reads never acknowledge.
        monitor.begin_list();
        assert_eq!(monitor.state.lock().unwrap().cursor, 1);
        monitor.acknowledge_list();
        assert_eq!(monitor.state.lock().unwrap().cursor, 2);
    }

    #[test]
    fn projections_are_sparse_and_cascades_widen_invalidation() {
        let mut state = EventState::default();
        for (seq, op, issue, target) in [
            (1, "comment", serde_json::json!({"id":"x"}), Some("x")),
            (
                2,
                "update",
                serde_json::json!({"id":"x","is_blocked":false}),
                Some("x"),
            ),
            (
                3,
                "update",
                serde_json::json!({"id":"x","is_blocked":true}),
                None,
            ),
            (4, "dep_remove", serde_json::Value::Null, None),
        ] {
            let record = serde_json::json!({"seq":seq,"op":op,"issue_id":"x","issue":issue});
            assert!(accept_event(record, &mut state).is_ok());
            assert_eq!(state.update.affected.as_deref(), target);
        }
        assert_eq!(state.cursor, 0);
        let missing = serde_json::json!({"seq":5,"op":"delete","issue_id":"x"});
        assert!(accept_event(missing, &mut state).is_err());
        assert_eq!(state.seen, 4);
        let mut clone = EventState::default();
        let first = serde_json::json!({"seq":1,"op":"comment","issue_id":"y","issue":{"id":"y"}});
        assert!(accept_event(first, &mut clone).is_ok());
        assert_eq!(clone.update.affected.as_deref(), Some("y"));
    }

    #[test]
    fn upstream_integrations_require_direct_route_and_explicit_opt_in() {
        for setting in [None, Some("0"), Some("true"), Some("1")] {
            let value = setting.map(OsStr::new);
            assert_eq!(Route::Direct.opted_in(value), setting == Some("1"));
            assert!(!Route::Vega("checkout".into()).opted_in(value));
        }
    }

    #[test]
    fn route_is_explicit_and_never_treats_the_checkout_as_shell_text() {
        assert_eq!(Route::parse(None).unwrap(), Route::Direct);
        assert_eq!(Route::parse(Some("bd".as_ref())).unwrap(), Route::Direct);
        assert_eq!(
            Route::parse(Some("vega".as_ref())).unwrap(),
            Route::Vega(std::env::current_dir().unwrap())
        );
        for invalid in ["", "vega bd", "VEGA", "bd; echo"] {
            assert!(Route::parse(Some(invalid.as_ref())).is_err());
        }
        let mut command = Route::Vega("dir with spaces/$x".into()).command();
        command.args(["--readonly", "version", "--json"]);
        assert_eq!(command.get_program(), "vega");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "bd",
                "run",
                "--",
                "-C",
                "dir with spaces/$x",
                "--readonly",
                "version",
                "--json"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn vega_refusals_reach_regular_and_optional_reads_without_local_fallback() {
        use std::{
            fs,
            os::unix::fs::{DirBuilderExt, PermissionsExt},
            sync::Arc,
        };
        if std::env::var_os("BTUI_ROUTE_FIXTURE").is_none() {
            let root = std::env::temp_dir().join(format!("btui route {}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
            for (name, body) in [
                ("bd", ": > fallback; exit 1"),
                ("codex", ": > fallback; exit 1"),
                (
                    "vega",
                    r#"test "$1 $2 $3 $4" = 'bd run -- -C'
test "$5" = "$PWD/other checkout"
test "$6" = --readonly
echo "refused $7" >&2
exit 1"#,
                ),
            ] {
                let script = root.join(name);
                fs::write(&script, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
                fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let out = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "bd::tests::vega_refusals_reach_regular_and_optional_reads_without_local_fallback"])
                .current_dir(&root)
                .env_clear()
                .env("BTUI_ROUTE_FIXTURE", "1")
                .env("BTUI_BD", "vega")
                .env("BTUI_LAUNCHER", "1")
                .env("PATH", &root)
                .output().unwrap();
            let fallback = root.join("fallback").exists();
            fs::remove_dir_all(root).unwrap();
            assert!(!fallback);
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                "{out:?}"
            );
            return;
        }
        let route = Route::configured().unwrap();
        assert_eq!(
            crate::agent::AgentSelection::load(&route).available_count(),
            0
        );
        assert!(EventMonitor::start(&route).unwrap().is_none());
        let owner = Arc::new(());
        let route = Route::Vega(std::env::current_dir().unwrap().join("other checkout"));
        let source = CliSource {
            route: route.clone(),
            owner: Arc::downgrade(&owner),
        };
        let err = source.list(ListOptions::default()).unwrap_err();
        assert!(err.to_string().contains("refused list"));
        assert!(
            source
                .revision()
                .unwrap_err()
                .to_string()
                .contains("refused vc")
        );
        assert!(
            source
                .show("same-1")
                .unwrap_err()
                .to_string()
                .contains("refused show")
        );
        let reader = optional::Reader {
            route,
            owner: Arc::downgrade(&owner),
            request: Arc::downgrade(&owner),
        };
        let err = run(&reader, &["--readonly", "version", "--json"]).unwrap_err();
        assert!(err.to_string().contains("refused version"));
    }

    #[test]
    fn readonly_commands_strip_migration_consent() {
        for command in [
            Route::Direct.command(),
            Route::Vega("a b".into()).command(),
            event_command(0),
        ] {
            for key in [
                "BD_ALLOW_MIGRATE",
                "BD_ALLOW_REMOTE_MIGRATE",
                "BD_IGNORE_SCHEMA_SKEW",
            ] {
                assert!(
                    command
                        .get_envs()
                        .any(|(name, value)| name == key && value.is_none())
                );
            }
        }
    }

    #[test]
    fn event_records_coalesce_duplicates_and_cover_all_operations() {
        let mut state = EventState::default();
        for (index, op) in [
            "create",
            "update",
            "close",
            "delete",
            "dep_add",
            "dep_remove",
            "comment",
        ]
        .iter()
        .enumerate()
        {
            let issue = if matches!(*op, "delete" | "dep_remove") {
                serde_json::Value::Null
            } else {
                serde_json::json!({"id":"test-1"})
            };
            let record =
                serde_json::json!({"seq":index + 1,"op":op,"issue_id":"test-1","issue":issue});
            assert!(accept_event(record.clone(), &mut state).is_ok());
            state.update.changed = false;
            assert!(accept_event(record, &mut state).is_ok());
            assert!(!state.update.changed);
        }
        assert_eq!(state.seen, 7);
        assert_eq!(state.cursor, 0);
        let gap =
            serde_json::json!({"seq":9,"op":"update","issue_id":"test-1","issue":{"id":"test-1"}});
        assert!(matches!(
            accept_event(gap, &mut state),
            Err(FeedEnd::Failed(_))
        ));
        assert_eq!(state.seen, 7);
        assert_eq!(state.cursor, 0);
    }

    #[test]
    fn initial_and_streaming_truncation_rebaseline_without_skipping_silently() {
        for input in [
            "{\n  \"code\": \"events_journal_truncated\",\n  \"head\": 42,\n  \"schema_version\": 1\n}\n",
            "{\"code\":\"events_journal_truncated\",\"head\":42}\n",
        ] {
            let state = std::sync::Mutex::new(EventState::default());
            read_event_output(input.as_bytes(), &state);
            assert!(matches!(
                state.lock().unwrap().end,
                Some(FeedEnd::Rebaseline(42))
            ));
        }
    }

    #[test]
    fn malformed_incomplete_oversized_and_unknown_records_fail_closed() {
        for input in [
            "not json\n".to_owned(),
            r#"{"seq":1,"op":{"update":null},"issue_id":"x","issue":{"id":"x"}}"#.to_owned() + "\n",
            "[1,\"update\",\"x\", [\"x\", false]]\n".to_owned(),
            "{\"seq\":1,\"op\":\"update\",\"issue_id\":\"x\",\"issue\":[\"x\",false]}\n".to_owned(),
            "{\"seq\":".to_owned(),
            "x".repeat(EVENT_RECORD_LIMIT as usize + 1),
            "{\"seq\":1,\"op\":\"future\",\"issue_id\":\"x\",\"issue\":{\"id\":\"x\"}}\n"
                .to_owned(),
            "{\"seq\":1,\"op\":\"update\",\"issue_id\":\"x\",\"issue\":null}\n".to_owned(),
        ] {
            let state = std::sync::Mutex::new(EventState::default());
            read_event_output(input.as_bytes(), &state);
            assert!(matches!(
                state.lock().unwrap().end,
                Some(FeedEnd::Failed(_))
            ));
            let state = state.lock().unwrap();
            assert_eq!(state.seen, 0);
            assert!(!state.update.changed);
        }
    }

    #[test]
    fn unsupported_and_disabled_feeds_are_normal_fallbacks() {
        for text in [
            "Error: unknown command \"events\" for \"bd\"\n",
            "note: the events journal is disabled for this workspace\n",
        ] {
            let state = std::sync::Mutex::new(EventState::default());
            read_event_errors(text.as_bytes(), &state);
            assert!(matches!(
                state.lock().unwrap().end,
                Some(FeedEnd::Unavailable)
            ));
        }
        let state = std::sync::Mutex::new(EventState::default());
        read_event_output(b"".as_slice(), &state);
        assert!(!state.lock().unwrap().update.changed);
        assert_eq!(state.lock().unwrap().cursor, 0);
    }

    #[cfg(unix)]
    #[test]
    fn failed_event_spawn_preserves_diagnostic() {
        use std::sync::{Arc, Mutex, mpsc};

        let state = Arc::new(Mutex::new(EventState {
            update: EventUpdate {
                changed: false,
                affected: None,
                error: Some("previous feed failed".into()),
            },
            ..EventState::default()
        }));
        let (_stop, stopped) = mpsc::channel();
        let missing = std::env::temp_dir()
            .join(format!("btui-missing-events-{}", std::process::id()))
            .join("bd");
        let outcome = follow_events(Command::new(missing), &state, &stopped);
        assert!(
            matches!(outcome, Some(FeedEnd::Failed(error)) if error.contains("could not start bd events"))
        );
        assert_eq!(
            state.lock().unwrap().update.error.as_deref(),
            Some("previous feed failed")
        );
    }

    #[cfg(unix)]
    #[test]
    fn event_retry_clears_old_error_without_new_events() {
        use std::{
            sync::{
                atomic::{AtomicBool, Ordering},
                mpsc,
            },
            time::{Duration, Instant},
        };

        for (diagnostic, expected_cursor) in [
            ("printf 'feed failed\\n' >&2", 0),
            (
                "printf '%s\\n' '{\"code\":\"events_journal_truncated\",\"head\":42}'",
                42,
            ),
        ] {
            let (resume, resumed) = mpsc::channel();
            let first = AtomicBool::new(true);
            let monitor = EventMonitor::spawn(
                move |cursor| {
                    let mut command = Command::new("sh");
                    if first.swap(false, Ordering::SeqCst) {
                        command.args(["-c", diagnostic]);
                    } else {
                        assert_eq!(cursor, expected_cursor);
                        resumed.recv_timeout(Duration::from_secs(3)).unwrap();
                        command.args(["-c", "exec sleep 60"]);
                    }
                    command
                },
                Duration::from_millis(100),
            )
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while monitor.poll().error.is_none() {
                assert!(
                    Instant::now() < deadline,
                    "initial feed error was not reported"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            monitor.begin_list();
            if expected_cursor != 0 {
                // Leave the first list unacknowledged past the retry deadline.
                std::thread::sleep(Duration::from_millis(150));
                assert!(monitor.state.lock().unwrap().rebaselining);
                monitor.begin_list();
            }
            monitor.acknowledge_list();
            resume.send(()).unwrap();
            while monitor.poll().error.is_some() {
                assert!(
                    Instant::now() < deadline,
                    "idle retry retained the old error"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            let state = monitor.state.lock().unwrap();
            assert_eq!(state.cursor, expected_cursor);
            assert!(
                !state.update.changed,
                "idle retry should not invent an event"
            );
            drop(state);
            drop(monitor);
        }
    }

    #[cfg(unix)]
    #[test]
    fn truncated_child_restarts_at_head_and_recovers() {
        use std::time::{Duration, Instant};
        let monitor = EventMonitor::spawn(|cursor| {
            let mut command = Command::new("sh");
            if cursor == 0 {
                command.args(["-c", "printf '{\n\"code\":\"events_journal_truncated\",\n\"head\":42\n}\n'"]);
            } else {
                assert_eq!(cursor, 42);
                command.args(["-c", "printf '%s\n' '{\"seq\":43,\"op\":\"update\",\"issue_id\":\"x\",\"issue\":{\"id\":\"x\"}}'; exec sleep 60"]);
            }
            command
        }, Duration::from_millis(10)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while monitor.state.lock().unwrap().seen != 43 {
            if monitor.poll().changed {
                monitor.begin_list();
                monitor.acknowledge_list();
            }
            assert!(
                Instant::now() < deadline,
                "feed did not resume from truncation head"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let update = monitor.poll();
        monitor.begin_list();
        monitor.acknowledge_list();
        assert_eq!(monitor.state.lock().unwrap().cursor, 43);
        assert!(update.error.is_none());
        drop(monitor);
    }

    #[cfg(unix)]
    #[test]
    fn event_child_is_reaped_on_drop_and_failing_children_back_off() {
        use std::{
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
            time::{Duration, Instant},
        };
        // Shell exists only as a controlled test child. Production directly execs bd.
        let path = std::env::temp_dir().join(format!("btui-event-child-{}", std::process::id()));
        let child_path = path.clone();
        let monitor = EventMonitor::spawn(move |_| {
            let mut command = Command::new("sh");
            command.args(["-c", "echo $$ > \"$1\"; printf '%s\\n' '{\"seq\":1,\"op\":\"update\",\"issue_id\":\"x\",\"issue\":{\"id\":\"x\"}}'; exec sleep 60", "fixture"]);
            command.arg(&child_path);
            command
        }, Duration::from_secs(30)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !monitor.poll().changed {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let pid = std::fs::read_to_string(&path).unwrap();
        let before = Instant::now();
        drop(monitor);
        assert!(before.elapsed() < Duration::from_secs(2));
        let alive = Command::new("kill")
            .args(["-0", pid.trim()])
            .output()
            .unwrap();
        assert!(!alive.status.success(), "event child survived monitor drop");
        std::fs::remove_file(path).unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&calls);
        let monitor = EventMonitor::spawn(
            move |_| {
                count.fetch_add(1, Ordering::SeqCst);
                let mut command = Command::new("sh");
                command.args([
                    "-c",
                    "while :; do printf 'diagnostic pressure\\n' >&2; done",
                ]);
                command
            },
            Duration::from_secs(30),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while monitor.poll().error.is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let before = Instant::now();
        drop(monitor);
        assert!(before.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn list_uses_readonly_json_command_and_parses_fixture() {
        let runner = FakeRunner::succeeds(LIST_FIXTURE);

        let issues = list_with(&runner, ListOptions::default()).unwrap();

        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].id, "btui-1");
        assert_eq!(issues[0].labels, ["ui"]);
        assert_eq!(issues[0].dependency_count, 1);
        assert!(issues[0].dependencies.is_empty());
        assert_eq!(issues[0].comment_count, 0);
        assert_eq!(issues[1].description, "");
        assert_eq!(
            runner.calls.into_inner(),
            [[
                "--readonly",
                "list",
                "--json",
                "--limit",
                "0",
                "--status",
                "open,in_progress,blocked",
                "--sort",
                "priority"
            ]]
        );
    }

    #[test]
    fn show_uses_safe_id_argument_and_parses_fixture() {
        let mut fixture: serde_json::Value = serde_json::from_slice(SHOW_FIXTURE).unwrap();
        fixture[0]["id"] = "btui--flag-like".into();
        let runner = FakeRunner::succeeds(&serde_json::to_vec(&fixture).unwrap());

        let issue = show_with(&runner, "btui--flag-like").unwrap();

        assert_eq!(issue.title, "Polish the browser");
        assert_eq!(issue.acceptance_criteria, "Navigation remains readable.");
        assert_eq!(issue.dependencies[0].id, "btui-0");
        assert_eq!(issue.dependents[0].id, "btui-2");
        assert_eq!(issue.comments[0].text, "This needs to stay readable.");
        assert_eq!(
            runner.calls.into_inner(),
            [[
                "--readonly",
                "show",
                "--id=btui--flag-like",
                "--json",
                "--include-comments",
                "--include-dependents"
            ]]
        );
    }

    #[test]
    fn revision_uses_supported_readonly_version_control_status() {
        let runner =
            FakeRunner::succeeds(br#"{"branch":"main","commit":"abc123","schema_version":1}"#);

        let revision = revision_with(&runner).unwrap();

        assert_eq!(revision, "main:abc123");
        assert_eq!(
            runner.calls.into_inner(),
            [["--readonly", "vc", "status", "--json"]]
        );
    }

    #[test]
    fn missing_executable_has_actionable_context() {
        let runner = FakeRunner::returns(Err(io::Error::new(
            io::ErrorKind::NotFound,
            "No such file or directory",
        )));

        let error = list_with(&runner, ListOptions::default())
            .unwrap_err()
            .to_string();

        assert!(error.contains("could not start bd"));
        assert!(error.contains("on PATH"));
    }

    #[test]
    fn workspace_error_preserves_bd_diagnostic() {
        let runner = FakeRunner::exits_with(
            "Error: No active beads workspace found.\nHint: run 'bd init' to create a new database",
        );

        let error = list_with(&runner, ListOptions::default())
            .unwrap_err()
            .to_string();

        assert!(error.contains("No active beads workspace found"));
        assert!(error.contains("bd init"));
    }

    #[test]
    fn nonzero_exit_without_stderr_is_still_explained() {
        let runner = FakeRunner::exits_with("");

        let error = list_with(&runner, ListOptions::default())
            .unwrap_err()
            .to_string();

        assert_eq!(error, "bd failed without a diagnostic");
    }

    #[test]
    fn wrong_or_ambiguous_show_identity_cannot_supply_launch_status() {
        assert!(show_with(&FakeRunner::succeeds(SHOW_FIXTURE), "other").is_err());
        let rows: Vec<serde_json::Value> = serde_json::from_slice(SHOW_FIXTURE).unwrap();
        let duplicate = serde_json::to_vec(&[&rows[0], &rows[0]]).unwrap();
        assert!(show_with(&FakeRunner::succeeds(&duplicate), "btui-1").is_err());
    }

    #[test]
    fn empty_show_output_is_rejected() {
        let runner = FakeRunner::succeeds(b"[]");

        let error = show_with(&runner, "btui-1").unwrap_err().to_string();

        assert!(error.starts_with("bd show returned unexpected JSON:"));
    }

    #[test]
    fn missing_required_identity_field_is_rejected() {
        let malformed =
            br#"[{"title":"No identity","status":"open","priority":2,"issue_type":"task"}]"#;

        let error = parse_issues(malformed).unwrap_err().to_string();

        assert!(error.contains("missing field `id`"));
    }

    #[test]
    fn ready_and_recently_updated_options_become_bd_flags() {
        let runner = FakeRunner::succeeds(b"[]");

        list_with(
            &runner,
            ListOptions {
                view: ListView::Ready,
                sort: ListSort::Updated,
            },
        )
        .unwrap();

        assert_eq!(
            runner.calls.into_inner(),
            [[
                "--readonly",
                "list",
                "--json",
                "--limit",
                "0",
                "--ready",
                "--sort",
                "updated",
                "--reverse"
            ]]
        );
    }

    #[test]
    fn closed_view_is_requested_explicitly() {
        let runner = FakeRunner::succeeds(b"[]");

        list_with(
            &runner,
            ListOptions {
                view: ListView::Closed,
                sort: ListSort::Created,
            },
        )
        .unwrap();

        assert_eq!(
            runner.calls.into_inner(),
            [[
                "--readonly",
                "list",
                "--json",
                "--limit",
                "0",
                "--status",
                "closed",
                "--sort",
                "created",
                "--reverse"
            ]]
        );
    }
}
