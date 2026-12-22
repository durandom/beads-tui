pub(crate) mod edit;
mod optional;
pub mod projects;
pub(crate) mod steering;
pub use optional::{Content, Panel};
use projects::Bookmark;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Condvar, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use ratatui::widgets::ListState;

use crate::bd::{
    CliSource, EventMonitor, Issue, IssueSource, ListOptions, ListSort, ListView, RelatedIssue,
    Route,
};
use crate::{
    agent::AgentKind,
    work::{ManagedLaunch, WorkRequest},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Screen {
    #[default]
    Browser,
    Issue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollPane {
    IssueList,
    Preview,
    IssueBody,
    Relationships,
}

enum LoadRequest {
    List {
        generation: u64,
        options: ListOptions,
        filters: Vec<String>,
    },
    Detail {
        generation: u64,
        id: String,
    },
}

enum LoadResponse {
    List {
        generation: u64,
        result: Result<Vec<Issue>, String>,
    },
    Detail {
        generation: u64,
        id: String,
        result: Box<Result<Issue, String>>,
    },
    Prefetch {
        generation: u64,
        id: String,
        result: Box<Result<Issue, String>>,
    },
    Revision(Result<String, String>),
}

struct Loader {
    requests: Sender<LoadRequest>,
    responses: Receiver<LoadResponse>,
    prefetcher: Prefetcher,
    revision_requests: Sender<()>,
}

impl Loader {
    fn new(source: Box<dyn IssueSource>) -> Self {
        let source: Arc<dyn IssueSource> = Arc::from(source);
        let (request_tx, request_rx) = mpsc::channel();
        let (response_tx, response_rx) = mpsc::channel();
        let loader_source = Arc::clone(&source);
        let loader_responses = response_tx.clone();

        thread::Builder::new()
            .name("btui-bd-loader".to_owned())
            .spawn(move || {
                while let Ok(request) = request_rx.recv() {
                    match request {
                        LoadRequest::List {
                            generation,
                            options,
                            filters,
                        } => {
                            let result = loader_source
                                .filtered(options, &filters)
                                .map_err(|error| format!("{error:#}"));
                            if loader_responses
                                .send(LoadResponse::List { generation, result })
                                .is_err()
                            {
                                break;
                            }
                        }
                        LoadRequest::Detail { generation, id } => {
                            let result = loader_source
                                .show(&id)
                                .map_err(|error| format!("{error:#}"));
                            if loader_responses
                                .send(LoadResponse::Detail {
                                    generation,
                                    id,
                                    result: Box::new(result),
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            })
            .expect("failed to start the bd loader thread");

        let (revision_tx, revision_rx) = mpsc::channel();
        let revision_source = Arc::clone(&source);
        let revision_responses = response_tx.clone();
        thread::Builder::new()
            .name("btui-bd-revision".to_owned())
            .spawn(move || {
                while revision_rx.recv().is_ok() {
                    let result = revision_source
                        .revision()
                        .map_err(|error| format!("{error:#}"));
                    if revision_responses
                        .send(LoadResponse::Revision(result))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .expect("failed to start the bd revision thread");

        Self {
            requests: request_tx,
            responses: response_rx,
            prefetcher: Prefetcher::new(source, response_tx),
            revision_requests: revision_tx,
        }
    }

    fn request_list(
        &self,
        generation: u64,
        options: ListOptions,
        filters: Vec<String>,
    ) -> Result<(), String> {
        self.requests
            .send(LoadRequest::List {
                generation,
                options,
                filters,
            })
            .map_err(|_| "the bd loader stopped unexpectedly".to_owned())
    }

    fn request_detail(&self, generation: u64, id: String) -> Result<(), String> {
        self.requests
            .send(LoadRequest::Detail { generation, id })
            .map_err(|_| "the bd loader stopped unexpectedly".to_owned())
    }

    fn warm_details(&self, ids: Vec<String>) {
        self.prefetcher.replace_pending(ids);
    }

    fn prioritize_detail(&self, id: String) {
        self.prefetcher.prioritize(id);
    }

    fn request_revision(&self) -> Result<(), String> {
        self.revision_requests
            .send(())
            .map_err(|_| "the bd revision monitor stopped unexpectedly".to_owned())
    }
}

#[derive(Default)]
struct PrefetchState {
    pending: VecDeque<String>,
    in_flight: HashSet<String>,
    stopped: bool,
    generation: u64,
}

struct Prefetcher {
    state: Arc<(Mutex<PrefetchState>, Condvar)>,
}

impl Prefetcher {
    fn new(source: Arc<dyn IssueSource>, responses: Sender<LoadResponse>) -> Self {
        let state = Arc::new((Mutex::new(PrefetchState::default()), Condvar::new()));
        for worker in 0..2 {
            let worker_state = Arc::clone(&state);
            let worker_source = Arc::clone(&source);
            let worker_responses = responses.clone();
            thread::Builder::new()
                .name(format!("btui-bd-prefetch-{worker}"))
                .spawn(move || {
                    loop {
                        let (id, generation) = {
                            let (lock, ready) = &*worker_state;
                            let mut state = lock.lock().expect("prefetch state poisoned");
                            while state.pending.is_empty() && !state.stopped {
                                state = ready.wait(state).expect("prefetch state poisoned");
                            }
                            if state.stopped {
                                break;
                            }
                            let id = state
                                .pending
                                .pop_front()
                                .expect("prefetch request disappeared");
                            state.in_flight.insert(id.clone());
                            (id, state.generation)
                        };
                        let result = worker_source
                            .show(&id)
                            .map_err(|error| format!("{error:#}"));
                        {
                            let (lock, _) = &*worker_state;
                            lock.lock()
                                .expect("prefetch state poisoned")
                                .in_flight
                                .remove(&id);
                        }
                        if worker_responses
                            .send(LoadResponse::Prefetch {
                                generation,
                                id,
                                result: Box::new(result),
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .expect("failed to start a bd prefetch thread");
        }
        Self { state }
    }

    fn invalidate(&self) -> u64 {
        let (lock, _) = &*self.state;
        let mut state = lock.lock().expect("prefetch state poisoned");
        state.generation = state.generation.wrapping_add(1);
        state.pending.clear();
        state.generation
    }

    fn replace_pending(&self, ids: Vec<String>) {
        let (lock, ready) = &*self.state;
        let mut state = lock.lock().expect("prefetch state poisoned");
        if !state.stopped {
            let mut seen = state.in_flight.clone();
            state.pending = ids
                .into_iter()
                .filter(|id| seen.insert(id.clone()))
                .collect();
            ready.notify_all();
        }
    }

    fn prioritize(&self, id: String) {
        let (lock, ready) = &*self.state;
        let mut state = lock.lock().expect("prefetch state poisoned");
        if !state.stopped && !state.in_flight.contains(&id) {
            state.pending.retain(|pending| pending != &id);
            state.pending.push_front(id);
            ready.notify_one();
        }
    }
}

impl Drop for Prefetcher {
    fn drop(&mut self) {
        let (lock, ready) = &*self.state;
        let mut state = lock.lock().expect("prefetch state poisoned");
        state.stopped = true;
        state.pending.clear();
        ready.notify_all();
    }
}

pub struct App {
    pub route: Route,
    pub project: Option<crate::bd::registry::Location>,
    resume_selection: Option<String>,
    _owner: Arc<()>,
    optional: Option<optional::Optional>,
    blocking: optional::Blocking,
    pub panel: Option<Panel>,
    pub(crate) editor: Option<edit::Editor>,
    pub(crate) work: Option<steering::Work>,
    back: Vec<optional::Back>,
    list_valid: bool,
    pub updates: crate::update::UpdateChecker,
    pub update_info_open: bool,
    pub update_info_scroll: u16,
    pub issues: Vec<Issue>,
    pub visible: Vec<usize>,
    pub detail: Option<Issue>,
    pub list_state: ListState,
    pub filter: String,
    server_filters: Vec<String>,
    pub applied_filters: Vec<String>,
    pub applied_options: ListOptions,
    list_error: Option<String>,
    pub filtering: bool,
    pub list_scroll: usize,
    pub preview_scroll: u16,
    pub issue_scroll: u16,
    pub relationship_scroll: usize,
    pub error: Option<String>,
    pub loading_list: bool,
    pub showing_refresh: bool,
    pub auto_refresh_error: Option<String>,
    pub event_refresh_error: Option<String>,
    pub view: ListView,
    pub sort: ListSort,
    pub screen: Screen,
    pub loading_detail: bool,
    pub relationship_index: usize,
    pub work_message: Option<String>,
    work_errors: VecDeque<String>,
    pending_launches: Vec<ManagedLaunch>,
    list_page_len: usize,
    relationship_page_len: usize,
    preview_scroll_max: u16,
    issue_scroll_max: u16,
    loader: Loader,
    generation: u64,
    detail_generation: u64,
    changed_during_detail: HashSet<String>,
    invalidated_during_detail: bool,
    detail_cache: HashMap<String, Issue>,
    status_vetoes: HashMap<String, String>,
    revision: Option<String>,
    checking_revision: bool,
    refresh_after_load: bool,
    next_revision_check: Instant,
    next_reconciliation: Instant,
    event_monitor: Option<EventMonitor>,
    prefetch_generation: u64,
    force_detail_refresh: bool,
}

const REVISION_POLL_INTERVAL: Duration = Duration::from_secs(2);
const RECONCILIATION_INTERVAL: Duration = Duration::from_secs(30);

impl App {
    fn load(route: Route, bookmark: Bookmark) -> Self {
        let owner = Arc::new(());
        let source = CliSource {
            route: route.clone(),
            owner: Arc::downgrade(&owner),
        };
        let mut app = Self::new(Box::new(source), route, owner, bookmark);
        app.optional = Some(optional::Optional::start(&app.route));
        app.start_event_monitor();
        app.updates = crate::update::UpdateChecker::start(&app.route);
        app
    }

    #[cfg(test)]
    fn with_source(source: Box<dyn IssueSource>) -> Self {
        Self::new(source, Route::Direct, Arc::new(()), Bookmark::default())
    }

    fn new(source: Box<dyn IssueSource>, route: Route, owner: Arc<()>, bookmark: Bookmark) -> Self {
        let mut app = Self {
            route,
            _owner: owner,
            project: None,
            resume_selection: bookmark.selected,
            optional: None,
            blocking: Default::default(),
            panel: None,
            editor: None,
            work: None,
            back: vec![],
            list_valid: false,
            updates: crate::update::UpdateChecker::disabled(),
            update_info_open: false,
            update_info_scroll: 0,
            issues: Vec::new(),
            visible: Vec::new(),
            detail: None,
            list_state: ListState::default(),
            filter: bookmark.filter,
            server_filters: bookmark.server_filters,
            applied_filters: vec![],
            applied_options: ListOptions::default(),
            list_error: None,
            filtering: false,
            list_scroll: 0,
            preview_scroll: 0,
            issue_scroll: 0,
            relationship_scroll: 0,
            error: None,
            loading_list: false,
            showing_refresh: false,
            auto_refresh_error: None,
            event_refresh_error: None,
            view: bookmark.options.view,
            sort: bookmark.options.sort,
            screen: Screen::default(),
            loading_detail: false,
            relationship_index: 0,
            work_message: None,
            work_errors: VecDeque::new(),
            pending_launches: Vec::new(),
            list_page_len: 0,
            relationship_page_len: 0,
            preview_scroll_max: 0,
            issue_scroll_max: 0,
            loader: Loader::new(source),
            generation: 0,
            detail_generation: 0,
            changed_during_detail: HashSet::new(),
            invalidated_during_detail: false,
            detail_cache: HashMap::new(),
            status_vetoes: HashMap::new(),
            revision: None,
            checking_revision: false,
            refresh_after_load: false,
            next_revision_check: Instant::now(),
            next_reconciliation: Instant::now() + RECONCILIATION_INTERVAL,
            event_monitor: None,
            prefetch_generation: 0,
            force_detail_refresh: false,
        };
        app.refresh();
        app
    }

    pub fn poll(&mut self) {
        self.poll_edit();
        if let Some(work) = &mut self.work {
            work.poll();
        }
        self.updates.poll();
        self.poll_optional();
        self.poll_work_launches();
        if let Some(monitor) = &self.event_monitor {
            let update = monitor.poll();
            self.event_refresh_error = update.error;
            if update.changed {
                self.apply_invalidation(update.affected.as_deref());
            }
        }
        while let Ok(response) = self.loader.responses.try_recv() {
            match response {
                LoadResponse::List { generation, result } => {
                    if generation != self.generation {
                        continue;
                    }
                    self.loading_list = false;
                    // Publish each authoritative read even under continuous
                    // writes. Its checkpoint covers only the batch at dispatch.
                    let follow_up = self.refresh_after_load;
                    self.showing_refresh = false;
                    match result {
                        Ok(issues) => {
                            let selected_id = self
                                .resume_selection
                                .take()
                                .or_else(|| self.selected_issue().map(|issue| issue.id.clone()));
                            // A selective list can reveal a lost row or a changed
                            // timestamp or status even when the journal named another issue.
                            // Linked previews have no timestamp of their own.
                            self.prefetch_generation = self.loader.prefetcher.invalidate();
                            if !self.detail_cache.is_empty()
                                || self.screen == Screen::Issue
                                || !self.back.is_empty()
                            {
                                let listed: HashMap<_, _> =
                                    issues.iter().map(|row| (row.id.as_str(), row)).collect();
                                // A diagnostic opened before the replacement show
                                // completes must not save the old preview.
                                if self.screen == Screen::Issue
                                    && self.detail.as_ref().is_some_and(|current| {
                                        listed.get(current.id.as_str()).is_none_or(|row| {
                                            row.status != current.status
                                                || row.updated_at != current.updated_at
                                        })
                                    })
                                {
                                    self.mark_detail_dirty();
                                }
                                self.sync_saved_statuses(&listed);
                                self.detail_cache.retain(|id, cached| {
                                    listed.get(id.as_str()).is_some_and(|row| {
                                        row.updated_at == cached.updated_at
                                            && row.status == cached.status
                                    })
                                });
                            }
                            if self.issues != issues {
                                self.invalidate_optional();
                            }
                            self.issues = issues;
                            if let Some(monitor) = &self.event_monitor {
                                monitor.acknowledge_list();
                            }
                            if let Some(reader) = &mut self.optional {
                                reader.list_loaded();
                            }
                            self.list_valid = true;
                            self.list_error = None;
                            self.applied_filters.clone_from(&self.server_filters);
                            self.applied_options = ListOptions {
                                view: self.view,
                                sort: self.sort,
                            };
                            self.rebuild_visible_preserving(selected_id);
                            self.refresh_open_issue_if_stale();
                            if self.revision.is_none() && !self.checking_revision {
                                self.request_revision(Instant::now());
                            }
                        }
                        Err(error) => {
                            self.invalidate_optional();
                            self.list_valid = false;
                            self.list_error = Some(error);
                        }
                    }
                    if follow_up {
                        self.refresh_quietly();
                    }
                }
                LoadResponse::Detail {
                    generation,
                    id,
                    result,
                } => {
                    if generation != self.detail_generation {
                        continue;
                    }
                    self.loading_detail = false;
                    let changed = std::mem::take(&mut self.changed_during_detail);
                    match *result {
                        Ok(issue) => {
                            let dirty = self.invalidated_during_detail
                                || issue
                                    .dependencies
                                    .iter()
                                    .chain(&issue.dependents)
                                    .any(|related| changed.contains(&related.id));
                            self.force_detail_refresh = dirty;
                            if !dirty {
                                // Only a fresh foreground show may lift a veto
                                // between full reconciliations.
                                // Earlier speculative results (including their
                                // links) must not reinstate superseded vetoes.
                                self.prefetch_generation = self.loader.prefetcher.invalidate();
                                self.status_vetoes.remove(&id);
                                self.sync_saved_statuses(&HashMap::from([(id.as_str(), &issue)]));
                                self.observe_statuses(&issue);
                                self.detail_cache.insert(id.clone(), issue.clone());
                            }
                            if self.screen == Screen::Issue
                                && self.detail.as_ref().is_some_and(|current| current.id == id)
                            {
                                let selected = self
                                    .relationships()
                                    .get(self.relationship_index)
                                    .map(|(direction, related)| (*direction, related.id.clone()));
                                // Show progress during continuous writes, but never let
                                // an invalidated response update the launch guard or cache.
                                if dirty {
                                    self.detail = Some(issue);
                                } else {
                                    self.activate_detail(issue);
                                }
                                self.relationship_index = selected
                                    .and_then(|(direction, id)| {
                                        self.relationships().iter().position(
                                            |(new_direction, related)| {
                                                *new_direction == direction && related.id == id
                                            },
                                        )
                                    })
                                    .unwrap_or(0);
                                if dirty {
                                    if self.list_valid && !self.loading_list {
                                        self.refresh_open_issue_if_stale();
                                    }
                                    continue;
                                }
                                self.error = None;
                                self.check_flags();
                                self.warm_relationship_cache();
                            }
                        }
                        Err(error) => {
                            self.detail_cache.remove(&id);
                            self.prefetch_generation = self.loader.prefetcher.invalidate();
                            self.force_detail_refresh = true;
                            self.error = Some(error);
                        }
                    }
                }
                LoadResponse::Prefetch {
                    generation,
                    id,
                    result,
                } => {
                    if generation == self.prefetch_generation
                        && let Ok(issue) = *result
                    {
                        self.observe_statuses(&issue);
                        self.detail_cache.entry(id).or_insert(issue);
                    }
                }
                LoadResponse::Revision(result) => {
                    self.checking_revision = false;
                    self.next_revision_check = Instant::now() + REVISION_POLL_INTERVAL;
                    match result {
                        Ok(revision) => {
                            self.auto_refresh_error = None;
                            let changed = self
                                .revision
                                .as_ref()
                                .is_some_and(|current| current != &revision);
                            self.revision = Some(revision);
                            if changed {
                                self.external_change();
                            }
                        }
                        Err(error) => {
                            self.auto_refresh_error = Some(error);
                        }
                    }
                }
            }
        }
    }

    pub fn tick(&mut self, now: Instant) {
        if now >= self.next_reconciliation {
            self.next_reconciliation = now + RECONCILIATION_INTERVAL;
            // A timer is not evidence of a write. Recheck eligibility and
            // detail, but keep diagnostic snapshots until a change is seen.
            self.invalidate_details();
            self.queue_refresh();
        }
        if !self.checking_revision && now >= self.next_revision_check {
            self.request_revision(now);
        }
    }

    pub fn refresh(&mut self) {
        self.invalidate_optional();
        self.invalidate_details();
        self.request_list(true);
    }

    fn invalidate_details(&mut self) {
        self.detail_cache.clear();
        self.status_vetoes.clear();
        self.prefetch_generation = self.loader.prefetcher.invalidate();
        self.mark_detail_dirty();
    }

    fn mark_detail_dirty(&mut self) {
        self.invalidated_during_detail = self.loading_detail;
        self.force_detail_refresh = true;
    }

    fn external_change(&mut self) {
        self.apply_invalidation(None);
    }

    fn apply_invalidation(&mut self, affected: Option<&str>) {
        self.invalidate_optional();
        if let Some(id) = affected {
            let references = |issue: &Issue| {
                issue.id == id
                    || issue
                        .dependencies
                        .iter()
                        .chain(&issue.dependents)
                        .any(|related| related.id == id)
            };
            self.detail_cache.retain(|_, issue| !references(issue));
            self.prefetch_generation = self.loader.prefetcher.invalidate();
            // Check unknown relationships against the completed show. Bound
            // memory if the command stalls during a flood of distinct IDs.
            if self.detail.as_ref().is_some_and(references)
                || (self.loading_detail && self.changed_during_detail.len() >= 1024)
            {
                self.mark_detail_dirty();
            } else if self.loading_detail {
                self.changed_during_detail.insert(id.to_owned());
            }
        } else {
            self.invalidate_details();
        }
        self.queue_refresh();
    }

    fn queue_refresh(&mut self) {
        if self.loading_list {
            self.refresh_after_load = true;
        } else {
            self.refresh_quietly();
        }
    }

    pub fn stop_event_monitor(&mut self) {
        self.event_monitor = None;
    }

    pub fn start_event_monitor(&mut self) {
        self.stop_event_monitor();
        match EventMonitor::start(&self.route) {
            Ok(monitor) => self.event_monitor = monitor,
            Err(error) => self.event_refresh_error = Some(error.to_string()),
        }
    }

    pub fn read_error(&self) -> Option<&str> {
        self.list_error.as_deref().or(self.error.as_deref())
    }

    pub fn work_issue(&self) -> Option<&Issue> {
        match self.screen {
            Screen::Browser => self.selected_issue(),
            Screen::Issue => self.detail.as_ref(),
        }
    }

    fn poll_work_launches(&mut self) {
        let mut messages = Vec::new();
        let mut errors = Vec::new();
        let mut index = 0;
        while index < self.pending_launches.len() {
            let Some(result) = self.pending_launches[index].poll() else {
                index += 1;
                continue;
            };
            let launch = self.pending_launches.remove(index);
            match result {
                Ok(report) => {
                    messages.push(report.message);
                    if let Some(warning) = report.warning {
                        errors.push(format!("{}: {warning}", launch.issue_id()));
                    }
                }
                Err(error) => errors.push(format!("{}: {error}", launch.issue_id())),
            }
        }
        if !messages.is_empty() {
            self.work_message = Some(messages.join(" · "));
            self.refresh();
        }
        for error in errors {
            self.push_work_error(error);
        }
    }

    pub fn pending_work_message(&self) -> Option<String> {
        match self.pending_launches.as_slice() {
            [] => None,
            [launch] => Some(launch.message().to_owned()),
            launches => Some(format!(
                "Starting {} tasks in Herdr: {}",
                launches.len(),
                launches
                    .iter()
                    .map(ManagedLaunch::issue_id)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    // Do not abandon startup between worktree creation and prompt delivery.
    pub fn ensure_no_pending_launch(&mut self) -> bool {
        if let Some(message) = self.pending_work_message() {
            self.report_work_error(format!("{message} Wait for startup before quitting or handing over this terminal; resolve any confirmation in Herdr."));
            return false;
        }
        true
    }

    pub fn start_managed_work(
        &mut self,
        request: WorkRequest,
        agent: AgentKind,
        workspace_id: String,
    ) {
        if self
            .pending_launches
            .iter()
            .any(|launch| launch.issue_id() == request.issue_id)
        {
            self.report_work_error(format!(
                "{} is already starting; wait for its startup to finish",
                request.issue_id
            ));
            return;
        }
        self.clear_work_success();
        let issue_id = request.issue_id.clone();
        match ManagedLaunch::start(request, agent, workspace_id) {
            Ok(launch) => self.pending_launches.push(launch),
            Err(error) => self.report_work_error(format!("{issue_id}: {error:#}")),
        }
    }

    pub fn clear_work_success(&mut self) {
        self.work_message = None;
    }

    pub fn work_error(&self) -> Option<&str> {
        self.work_errors.front().map(String::as_str)
    }

    pub fn work_error_count(&self) -> usize {
        self.work_errors.len()
    }

    pub fn dismiss_work_error(&mut self) -> bool {
        self.work_errors.pop_front().is_some()
    }

    fn push_work_error(&mut self, error: String) {
        if !self.work_errors.contains(&error) {
            self.work_errors.push_back(error);
        }
    }

    pub fn report_work_started(&mut self, message: String, warning: Option<String>) {
        self.work_message = Some(message);
        if let Some(warning) = warning {
            self.push_work_error(warning);
        }
    }

    pub fn report_work_error(&mut self, error: impl Into<String>) {
        self.work_message = None;
        self.push_work_error(error.into());
    }

    fn refresh_quietly(&mut self) {
        self.request_list(false);
    }

    fn request_list(&mut self, show_activity: bool) {
        self.list_valid = false;
        self.reset_eligibility();
        if let Some(monitor) = &self.event_monitor {
            monitor.begin_list();
        }
        self.refresh_after_load = false;
        self.generation = self.generation.wrapping_add(1);
        self.loading_list = true;
        self.showing_refresh |= show_activity;
        let options = ListOptions {
            view: self.view,
            sort: self.sort,
        };
        if let Err(error) =
            self.loader
                .request_list(self.generation, options, self.server_filters.clone())
        {
            self.loading_list = false;
            self.showing_refresh = false;
            self.list_error = Some(error);
        }
    }

    fn request_revision(&mut self, now: Instant) {
        self.checking_revision = true;
        self.next_revision_check = now + REVISION_POLL_INTERVAL;
        if let Err(error) = self.loader.request_revision() {
            self.checking_revision = false;
            self.auto_refresh_error = Some(error);
        }
    }

    pub fn push_filter(&mut self, character: char) {
        self.filter.push(character);
        self.rebuild_visible();
    }

    pub fn pop_filter(&mut self) {
        self.filter.pop();
        self.rebuild_visible();
    }

    pub fn clear_filter(&mut self) {
        if !self.filter.is_empty() {
            self.filter.clear();
            self.rebuild_visible();
        }
    }

    pub fn set_view(&mut self, view: ListView) {
        if let Err(e) = crate::bd::validate_filters(view, &self.server_filters) {
            self.open_filter_editor(e.to_string());
            return;
        }
        if self.view != view {
            self.view = view;
            self.refresh();
        }
    }

    pub fn cycle_sort(&mut self) {
        self.sort = match self.sort {
            ListSort::Priority => ListSort::Updated,
            ListSort::Updated => ListSort::Created,
            ListSort::Created => ListSort::Priority,
        };
        self.refresh();
    }

    pub fn select_issue_at(&mut self, index: usize) {
        if index < self.visible.len() {
            self.filtering = false;
            self.list_state.select(Some(index));
            self.ensure_selected_issue_visible();
            self.select_detail();
        }
    }

    pub fn select_relationship_at(&mut self, index: usize) {
        if index < self.relationships().len() {
            self.relationship_index = index;
            self.ensure_selected_relationship_visible();
            self.prioritize_selected_relationship();
        }
    }

    pub fn select_next(&mut self) {
        if self.visible.is_empty() {
            return;
        }
        let next = self
            .list_state
            .selected()
            .map_or(0, |selected| (selected + 1).min(self.visible.len() - 1));
        self.list_state.select(Some(next));
        self.ensure_selected_issue_visible();
        self.select_detail();
    }

    pub fn select_previous(&mut self) {
        if self.visible.is_empty() {
            return;
        }
        let previous = self
            .list_state
            .selected()
            .map_or(0, |selected| selected.saturating_sub(1));
        self.list_state.select(Some(previous));
        self.ensure_selected_issue_visible();
        self.select_detail();
    }

    pub fn select_first(&mut self) {
        if !self.visible.is_empty() {
            self.list_state.select(Some(0));
            self.ensure_selected_issue_visible();
            self.select_detail();
        }
    }

    pub fn select_last(&mut self) {
        if !self.visible.is_empty() {
            self.list_state.select(Some(self.visible.len() - 1));
            self.ensure_selected_issue_visible();
            self.select_detail();
        }
    }

    pub fn scroll(&mut self, pane: ScrollPane, delta: i16) {
        match pane {
            ScrollPane::IssueList => {
                let max = self.visible.len().saturating_sub(self.list_page_len);
                self.list_scroll = add_signed_clamped(self.list_scroll, delta, max);
            }
            ScrollPane::Preview => {
                self.preview_scroll = add_signed_clamped(
                    usize::from(self.preview_scroll),
                    delta,
                    usize::from(self.preview_scroll_max),
                ) as u16;
            }
            ScrollPane::IssueBody => {
                self.issue_scroll = add_signed_clamped(
                    usize::from(self.issue_scroll),
                    delta,
                    usize::from(self.issue_scroll_max),
                ) as u16;
            }
            ScrollPane::Relationships => {
                let max = self
                    .relationships()
                    .len()
                    .saturating_sub(self.relationship_page_len);
                self.relationship_scroll = add_signed_clamped(self.relationship_scroll, delta, max);
            }
        }
    }

    pub fn update_list_viewport(&mut self, page_len: usize) {
        let changed = self.list_page_len != page_len;
        self.list_page_len = page_len;
        self.list_scroll = self
            .list_scroll
            .min(self.visible.len().saturating_sub(page_len));
        if changed {
            self.ensure_selected_issue_visible();
        }
    }

    pub fn update_preview_scroll_max(&mut self, max: u16) {
        self.preview_scroll_max = max;
        self.preview_scroll = self.preview_scroll.min(max);
    }

    pub fn update_issue_scroll_max(&mut self, max: u16) {
        self.issue_scroll_max = max;
        self.issue_scroll = self.issue_scroll.min(max);
    }

    pub fn update_relationship_viewport(&mut self, page_len: usize) {
        let changed = self.relationship_page_len != page_len;
        self.relationship_page_len = page_len;
        self.relationship_scroll = self
            .relationship_scroll
            .min(self.relationships().len().saturating_sub(page_len));
        if changed {
            self.ensure_selected_relationship_visible();
        }
    }

    pub fn open_selected_issue(&mut self) {
        if let Some(issue) = self.selected_issue().cloned() {
            self.open_issue(issue);
        }
    }

    pub fn close_issue(&mut self) {
        if !self.restore_panel() {
            self.return_to_browser();
        }
    }
    fn return_to_browser(&mut self) {
        self.detail_generation = self.detail_generation.wrapping_add(1);
        self.loading_detail = false;
        self.screen = Screen::Browser;
        self.relationship_index = 0;
        self.relationship_scroll = 0;
        self.issue_scroll = 0;
        self.loader.warm_details(Vec::new());
        self.select_detail();
        self.error = None;
    }

    pub fn reload_issue(&mut self) {
        if !self.list_valid
            || self
                .optional
                .as_ref()
                .is_some_and(optional::Optional::probe_failed)
        {
            self.refresh();
            return;
        }
        self.invalidate_optional();
        self.check_flags();
        if let Some(issue) = self.detail.clone() {
            self.detail_cache.remove(&issue.id);
            self.prefetch_generation = self.loader.prefetcher.invalidate();
            self.request_issue_detail(issue);
        }
    }

    pub fn select_next_relationship(&mut self) {
        let count = self.relationships().len();
        if count > 0 {
            self.relationship_index = (self.relationship_index + 1).min(count - 1);
            self.ensure_selected_relationship_visible();
            self.prioritize_selected_relationship();
        }
    }

    pub fn select_previous_relationship(&mut self) {
        self.relationship_index = self.relationship_index.saturating_sub(1);
        self.ensure_selected_relationship_visible();
        self.prioritize_selected_relationship();
    }

    pub fn open_selected_relationship(&mut self) {
        let related = self
            .relationships()
            .get(self.relationship_index)
            .map(|(_, issue)| (*issue).clone());
        if let Some(related) = related {
            // An invalidated response may provide navigation targets only.
            let preview = if self.force_detail_refresh {
                Self::identity_preview(&related.id)
            } else {
                Self::related_preview(related)
            };
            self.open_issue(preview);
        }
    }

    pub fn relationships(&self) -> Vec<(&'static str, &RelatedIssue)> {
        let Some(issue) = &self.detail else {
            return Vec::new();
        };
        issue
            .dependencies
            .iter()
            .map(|related| ("depends on", related))
            .chain(issue.dependents.iter().map(|related| ("blocks", related)))
            .collect()
    }

    // A speculative or diagnostic observation can deny work but cannot
    // grant it. Keep vetoes for linked IDs outside the browser snapshot too.
    fn observe_status(&mut self, id: &str, status: &str) {
        if WorkRequest::check_status(id, status).is_err() {
            self.status_vetoes.insert(id.into(), status.into());
            if self.loading_detail && self.detail.as_ref().is_some_and(|issue| issue.id == id) {
                self.mark_detail_dirty();
            }
        }
    }

    // A cached parent can outlive a newer read of its child. Navigation
    // must not replay the older relationship status as a fresh veto.
    fn sync_saved_statuses(&mut self, read: &HashMap<&str, &Issue>) {
        // Returning through a diagnostic reuses the saved issue as a
        // preview. Its identity must follow newer reads as well as its links.
        for saved in self.back.iter_mut().filter_map(|back| back.issue.as_mut()) {
            if let Some(newer) = read.get(saved.id.as_str()) {
                saved.status.clone_from(&newer.status);
                saved.updated_at.clone_from(&newer.updated_at);
            }
        }
        for parent in self
            .detail_cache
            .values_mut()
            .chain(self.detail.iter_mut())
            .chain(self.back.iter_mut().filter_map(|back| back.issue.as_mut()))
        {
            for link in parent.dependencies.iter_mut().chain(&mut parent.dependents) {
                if let Some(newer) = read.get(link.id.as_str()) {
                    link.status.clone_from(&newer.status);
                }
            }
        }
    }

    fn observe_statuses(&mut self, issue: &Issue) {
        self.observe_status(&issue.id, &issue.status);
        for related in issue.dependencies.iter().chain(&issue.dependents) {
            self.observe_status(&related.id, &related.status);
        }
    }

    fn activate_detail(&mut self, issue: Issue) {
        // Both foreground and prefetched shows can observe a status change
        // after list dispatch. Returning to the browser must retain that guard.
        self.reconcile_browser_status(&issue);
        self.detail = Some(issue);
    }

    fn reconcile_browser_status(&mut self, issue: &Issue) {
        if let Some(row) = self.issues.iter_mut().find(|row| row.id == issue.id)
            && row.status != issue.status
        {
            row.status.clone_from(&issue.status);
            if !self.filter.is_empty() {
                self.rebuild_visible();
            }
        }
    }

    fn open_issue(&mut self, mut preview: Issue) {
        self.screen = Screen::Issue;
        self.relationship_index = 0;
        self.relationship_scroll = 0;
        self.issue_scroll = 0;
        self.error = None;
        self.loader.warm_details(Vec::new());
        self.observe_status(&preview.id, &preview.status);
        // Keep a relationship veto even if the user goes back before show
        // completes or the fresh read fails.
        let preview_veto = if let Some(status) = self.status_vetoes.get(&preview.id) {
            // An earlier veto still guards work, but only the incoming
            // preview can provide a new observation for the browser row.
            if preview.status == *status {
                self.reconcile_browser_status(&preview);
            } else {
                preview.status.clone_from(status);
            }
            true
        } else {
            false
        };
        if let Some(cached) = self.detail_cache.get(&preview.id)
            && (preview.updated_at.is_empty() || cached.updated_at == preview.updated_at)
            // A relationship preview has no timestamp. A cache hit must
            // never lift a veto from the preview or browser list.
            && (!preview_veto || cached.status == preview.status)
            && !(WorkRequest::check_status(&cached.id, &cached.status).is_ok()
                && self.issues.iter().any(|row| row.id == cached.id && WorkRequest::check_status(&row.id, &row.status).is_err()))
        {
            self.detail_generation = self.detail_generation.wrapping_add(1);
            self.activate_detail(cached.clone());
            self.force_detail_refresh = false;
            self.check_flags();
            self.loading_detail = false;
            self.warm_relationship_cache();
            return;
        }
        self.detail = Some(preview.clone());
        self.check_flags();
        self.request_issue_detail(preview);
    }

    fn request_issue_detail(&mut self, issue: Issue) {
        self.detail_generation = self.detail_generation.wrapping_add(1);
        self.changed_during_detail.clear();
        self.invalidated_during_detail = false;
        self.loading_detail = true;
        if let Err(error) = self.loader.request_detail(self.detail_generation, issue.id) {
            self.loading_detail = false;
            self.force_detail_refresh = true;
            self.error = Some(error);
        }
    }

    fn prioritize_selected_relationship(&self) {
        let id = self
            .relationships()
            .get(self.relationship_index)
            .map(|(_, issue)| issue.id.clone());
        if let Some(id) = id
            && !self.detail_cache.contains_key(&id)
        {
            self.loader.prioritize_detail(id);
        }
    }

    fn warm_relationship_cache(&self) {
        self.loader
            .warm_details(self.uncached_relationships_by_proximity());
    }

    fn uncached_relationships_by_proximity(&self) -> Vec<String> {
        let relationships = self.relationships();
        let mut ids = Vec::with_capacity(relationships.len());
        for distance in 0..relationships.len() {
            if let Some((_, issue)) = relationships.get(self.relationship_index + distance)
                && !self.detail_cache.contains_key(&issue.id)
            {
                ids.push(issue.id.clone());
            }
            if distance > 0
                && let Some(index) = self.relationship_index.checked_sub(distance)
                && let Some((_, issue)) = relationships.get(index)
                && !self.detail_cache.contains_key(&issue.id)
            {
                ids.push(issue.id.clone());
            }
        }
        ids
    }

    fn identity_preview(id: &str) -> Issue {
        Self::related_preview(RelatedIssue {
            id: id.into(),
            title: "Loading linked issue".into(),
            status: "unknown".into(),
            priority: 0,
            issue_type: String::new(),
            dependency_type: String::new(),
        })
    }

    fn related_preview(related: RelatedIssue) -> Issue {
        Issue {
            id: related.id,
            title: related.title,
            status: related.status,
            priority: related.priority,
            issue_type: related.issue_type,
            description: String::new(),
            design: String::new(),
            acceptance_criteria: String::new(),
            assignee: String::new(),
            labels: Vec::new(),
            dependency_count: 0,
            dependent_count: 0,
            comment_count: 0,
            updated_at: String::new(),
            created_at: String::new(),
            closed_at: String::new(),
            owner: String::new(),
            notes: String::new(),
            dependencies: Vec::new(),
            dependents: Vec::new(),
            comments: Vec::new(),
        }
    }

    fn rebuild_visible(&mut self) {
        let selected_id = self.selected_issue().map(|issue| issue.id.clone());
        self.rebuild_visible_preserving(selected_id);
    }

    fn rebuild_visible_preserving(&mut self, selected_id: Option<String>) {
        let needle = self.filter.to_lowercase();
        self.visible = self
            .issues
            .iter()
            .enumerate()
            .filter(|(_, issue)| {
                needle.is_empty()
                    || issue.id.to_lowercase().contains(&needle)
                    || issue.title.to_lowercase().contains(&needle)
                    || issue.description.to_lowercase().contains(&needle)
                    || issue.assignee.to_lowercase().contains(&needle)
                    || issue.issue_type.to_lowercase().contains(&needle)
                    || issue.status.to_lowercase().contains(&needle)
                    || issue
                        .labels
                        .iter()
                        .any(|label| label.to_lowercase().contains(&needle))
            })
            .map(|(index, _)| index)
            .collect();

        self.check_flags();
        let selection = selected_id
            .and_then(|id| {
                self.visible
                    .iter()
                    .position(|index| self.issues[*index].id == id)
            })
            .or_else(|| (!self.visible.is_empty()).then_some(0));
        self.list_state.select(selection);
        self.list_scroll = selection.unwrap_or(0);
        self.ensure_selected_issue_visible();
        self.preview_scroll = 0;
        if self.screen == Screen::Browser {
            self.select_detail();
        }
    }

    fn refresh_open_issue_if_stale(&mut self) {
        if self.screen != Screen::Issue {
            self.force_detail_refresh = false;
            return;
        }
        if self.loading_detail {
            return;
        }
        let force = self.force_detail_refresh;
        let Some(current) = self.detail.as_ref() else {
            return;
        };
        let preview = self
            .issues
            .iter()
            .find(|issue| issue.id == current.id)
            .cloned();
        if force
            || preview.as_ref().is_none_or(|preview| {
                preview.updated_at != current.updated_at || preview.status != current.status
            })
        {
            let request = preview.unwrap_or_else(|| current.clone());
            self.detail_cache.remove(&request.id);
            self.request_issue_detail(request);
        }
    }

    fn select_detail(&mut self) {
        self.preview_scroll = 0;
        self.detail = self.selected_issue().cloned();
    }

    fn ensure_selected_issue_visible(&mut self) {
        let Some(selected) = self.list_state.selected() else {
            self.list_scroll = 0;
            return;
        };
        if self.list_page_len == 0 {
            return;
        }
        if selected < self.list_scroll {
            self.list_scroll = selected;
        } else if selected >= self.list_scroll + self.list_page_len {
            self.list_scroll = selected + 1 - self.list_page_len;
        }
    }

    fn ensure_selected_relationship_visible(&mut self) {
        if self.relationship_page_len == 0 {
            return;
        }
        if self.relationship_index < self.relationship_scroll {
            self.relationship_scroll = self.relationship_index;
        } else if self.relationship_index >= self.relationship_scroll + self.relationship_page_len {
            self.relationship_scroll = self.relationship_index + 1 - self.relationship_page_len;
        }
    }

    fn selected_issue(&self) -> Option<&Issue> {
        self.list_state
            .selected()
            .and_then(|selected| self.visible.get(selected))
            .and_then(|index| self.issues.get(*index))
    }
}

fn add_signed_clamped(value: usize, delta: i16, max: usize) -> usize {
    value.saturating_add_signed(isize::from(delta)).min(max)
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    use anyhow::{Result, bail};

    use super::*;

    struct FakeSource {
        issues: Arc<Mutex<Vec<Issue>>>,
        list_calls: Arc<AtomicUsize>,
        show_calls: Arc<AtomicUsize>,
        active_shows: Arc<AtomicUsize>,
        max_active_shows: Arc<AtomicUsize>,
        requested_shows: Arc<Mutex<Vec<String>>>,
        requested: Arc<Mutex<Vec<ListOptions>>>,
        revision: Arc<Mutex<String>>,
        revision_calls: Arc<AtomicUsize>,
        revision_failures: Arc<AtomicUsize>,
        delay: Duration,
        fail: bool,
    }

    impl IssueSource for FakeSource {
        fn filtered(&self, options: ListOptions, filters: &[String]) -> Result<Vec<Issue>> {
            let mut rows = self.list(options)?;
            if filters == ["status=open"] {
                rows.retain(|row| row.status == "open");
            } else if !filters.is_empty() {
                bail!("filters unsupported");
            }
            Ok(rows)
        }

        fn list(&self, options: ListOptions) -> Result<Vec<Issue>> {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            self.requested.lock().unwrap().push(options);
            let snapshot = self
                .issues
                .lock()
                .unwrap()
                .iter()
                .filter(|issue| match options.view {
                    ListView::Active | ListView::Ready => issue.status != "closed",
                    ListView::Closed => issue.status == "closed",
                })
                .cloned()
                .collect();
            thread::sleep(self.delay);
            if self.fail {
                bail!("simulated bd failure");
            }
            Ok(snapshot)
        }

        fn show(&self, id: &str) -> Result<Issue> {
            self.show_calls.fetch_add(1, Ordering::SeqCst);
            let active = self.active_shows.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active_shows.fetch_max(active, Ordering::SeqCst);
            self.requested_shows.lock().unwrap().push(id.to_owned());
            thread::sleep(self.delay);
            let issues = self.issues.lock().unwrap();
            let mut detail = issues
                .iter()
                .find(|issue| issue.id == id)
                .cloned()
                .unwrap_or_else(|| issue(id, "v1"));
            let related = issues
                .iter()
                .find(|issue| issue.id != id)
                .unwrap_or(&detail);
            detail.dependencies = vec![RelatedIssue {
                id: related.id.clone(),
                title: related.title.clone(),
                status: related.status.clone(),
                priority: related.priority,
                issue_type: related.issue_type.clone(),
                dependency_type: "blocks".to_owned(),
            }];
            detail.comments = vec![crate::bd::Comment {
                author: "Tester".to_owned(),
                text: "Extended context".to_owned(),
                created_at: "now".to_owned(),
            }];
            self.active_shows.fetch_sub(1, Ordering::SeqCst);
            Ok(detail)
        }

        fn revision(&self) -> Result<String> {
            self.revision_calls.fetch_add(1, Ordering::SeqCst);
            if self
                .revision_failures
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |failures| {
                    failures.checked_sub(1)
                })
                .is_ok()
            {
                bail!("simulated revision failure");
            }
            Ok(self.revision.lock().unwrap().clone())
        }
    }

    pub(super) struct TestHarness {
        pub(super) app: App,
        pub(super) issues: Arc<Mutex<Vec<Issue>>>,
        list_calls: Arc<AtomicUsize>,
        show_calls: Arc<AtomicUsize>,
        max_active_shows: Arc<AtomicUsize>,
        requested_shows: Arc<Mutex<Vec<String>>>,
        requested: Arc<Mutex<Vec<ListOptions>>>,
        revision: Arc<Mutex<String>>,
        revision_calls: Arc<AtomicUsize>,
        revision_failures: Arc<AtomicUsize>,
    }

    fn issue(id: &str, updated_at: &str) -> Issue {
        Issue {
            id: id.to_owned(),
            title: format!("Issue {id}"),
            description: format!("Detail for {id}"),
            design: String::new(),
            acceptance_criteria: String::new(),
            status: "open".to_owned(),
            priority: 1,
            issue_type: "task".to_owned(),
            assignee: String::new(),
            labels: Vec::new(),
            dependency_count: 0,
            dependent_count: 0,
            comment_count: 0,
            updated_at: updated_at.to_owned(),
            created_at: String::new(),
            closed_at: String::new(),
            owner: String::new(),
            notes: String::new(),
            dependencies: Vec::new(),
            dependents: Vec::new(),
            comments: Vec::new(),
        }
    }

    pub(super) fn test_app(delay: Duration, fail: bool) -> TestHarness {
        let issues = Arc::new(Mutex::new(vec![
            issue("btui-1", "v1"),
            issue("btui-2", "v1"),
        ]));
        let list_calls = Arc::new(AtomicUsize::new(0));
        let show_calls = Arc::new(AtomicUsize::new(0));
        let active_shows = Arc::new(AtomicUsize::new(0));
        let max_active_shows = Arc::new(AtomicUsize::new(0));
        let requested_shows = Arc::new(Mutex::new(Vec::new()));
        let requested = Arc::new(Mutex::new(Vec::new()));
        let revision = Arc::new(Mutex::new("revision-1".to_owned()));
        let revision_calls = Arc::new(AtomicUsize::new(0));
        let revision_failures = Arc::new(AtomicUsize::new(0));
        let source = FakeSource {
            issues: Arc::clone(&issues),
            list_calls: Arc::clone(&list_calls),
            show_calls: Arc::clone(&show_calls),
            active_shows,
            max_active_shows: Arc::clone(&max_active_shows),
            requested_shows: Arc::clone(&requested_shows),
            requested: Arc::clone(&requested),
            revision: Arc::clone(&revision),
            revision_calls: Arc::clone(&revision_calls),
            revision_failures: Arc::clone(&revision_failures),
            delay,
            fail,
        };

        TestHarness {
            app: App::with_source(Box::new(source)),
            issues,
            list_calls,
            show_calls,
            max_active_shows,
            requested_shows,
            requested,
            revision,
            revision_calls,
            revision_failures,
        }
    }

    pub(super) fn wait_until(app: &mut App, condition: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !condition(app) {
            assert!(Instant::now() < deadline, "timed out waiting for loader");
            app.poll();
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn held_launch(
        id: &str,
        outcome: Result<crate::work::LaunchReport>,
    ) -> (ManagedLaunch, Sender<()>) {
        let (release, wait) = mpsc::channel();
        let launch =
            ManagedLaunch::spawn(id.into(), format!("Starting Codex for {id}"), move || {
                wait.recv().unwrap();
                outcome
            })
            .unwrap();
        (launch, release)
    }

    fn started(id: &str) -> Result<crate::work::LaunchReport> {
        Ok(crate::work::LaunchReport {
            message: format!("Started {id}"),
            warning: None,
        })
    }

    #[test]
    fn managed_startup_keeps_navigation_and_both_screens_responsive() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut harness = test_app(Duration::ZERO, false);
        let app = &mut harness.app;
        wait_until(app, |app| !app.loading_list);
        let (launch, release) = held_launch("btui-1", started("btui-1"));
        app.pending_launches.push(launch);
        let generation = app.generation;
        app.select_next();
        assert_eq!(app.selected_issue().unwrap().id, "btui-2");
        app.push_filter('2');
        app.clear_work_success();
        app.poll();
        assert!(app.pending_work_message().unwrap().contains("btui-1"));
        assert!(!app.ensure_no_pending_launch());
        app.dismiss_work_error();
        let request =
            WorkRequest::for_issue(&issue("btui-1", "v1"), "/unused".into(), Ok(false)).unwrap();
        for agent in [AgentKind::Codex, AgentKind::Claude] {
            app.start_managed_work(request.clone(), agent, "unused".into());
            assert_eq!(app.pending_launches.len(), 1);
            assert!(
                app.work_error()
                    .unwrap()
                    .contains("btui-1 is already starting")
            );
        }
        app.dismiss_work_error();
        for screen in [Screen::Browser, Screen::Issue] {
            app.screen = screen;
            let mut terminal = Terminal::new(TestBackend::new(140, 30)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, app, None))
                .unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains("Starting Codex for btui-1"));
        }
        release.send(()).unwrap();
        wait_until(app, |app| app.pending_launches.is_empty());
        assert!(app.ensure_no_pending_launch());
        assert_eq!(app.work_message.as_deref(), Some("Started btui-1"));
        assert!(
            app.generation > generation,
            "successful startup must refresh Beads"
        );
    }

    #[test]
    fn remaining_startups_render_alongside_success_or_warning_on_both_screens() {
        use ratatui::{Terminal, backend::TestBackend};
        for warning in [None, Some("focus failed")] {
            let mut harness = test_app(Duration::ZERO, false);
            let app = &mut harness.app;
            wait_until(app, |app| !app.loading_list);
            let (first, release_first) = held_launch("btui-1", started("btui-1"));
            let (second, release_second) = held_launch(
                "btui-2",
                Ok(crate::work::LaunchReport {
                    message: "Started btui-2".into(),
                    warning: warning.map(str::to_owned),
                }),
            );
            app.pending_launches.extend([first, second]);
            release_second.send(()).unwrap();
            wait_until(app, |app| app.pending_launches.len() == 1);
            for screen in [Screen::Browser, Screen::Issue] {
                app.screen = screen;
                for width in [80, 140] {
                    let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
                    terminal
                        .draw(|frame| crate::ui::draw(frame, app, None))
                        .unwrap();
                    let text: String = terminal
                        .backend()
                        .buffer()
                        .content()
                        .iter()
                        .map(|cell| cell.symbol())
                        .collect();
                    assert!(text.contains("Starting Codex for btui-1"));
                    assert!(text.contains(warning.unwrap_or("Started btui-2")));
                }
            }
            release_first.send(()).unwrap();
            wait_until(app, |app| app.pending_launches.is_empty());
        }
    }

    #[test]
    fn managed_startups_complete_out_of_order_without_losing_another_tasks_error() {
        let mut harness = test_app(Duration::ZERO, false);
        let app = &mut harness.app;
        let (first, release_first) = held_launch("btui-1", started("btui-1"));
        let (second, release_second) = held_launch(
            "btui-2",
            Err(anyhow::anyhow!("startup failed; session preserved")),
        );
        app.pending_launches.extend([first, second]);
        let pending = app.pending_work_message().unwrap();
        assert!(pending.contains("2 tasks"));
        assert!(pending.contains("btui-1") && pending.contains("btui-2"));
        app.poll();
        assert_eq!(app.pending_launches.len(), 2);
        assert!(!app.ensure_no_pending_launch());
        app.dismiss_work_error();
        release_second.send(()).unwrap();
        wait_until(app, |app| app.pending_launches.len() == 1);
        let failure = "btui-2: startup failed; session preserved";
        assert_eq!(app.work_error(), Some(failure));
        assert!(app.pending_work_message().unwrap().contains("btui-1"));
        release_first.send(()).unwrap();
        wait_until(app, |app| app.pending_launches.is_empty());
        assert_eq!(app.work_message.as_deref(), Some("Started btui-1"));
        assert_eq!(app.work_error(), Some(failure));
        assert!(app.ensure_no_pending_launch());
        app.dismiss_work_error();
        let (retry, release_retry) = held_launch("btui-2", started("btui-2"));
        app.pending_launches.push(retry);
        release_retry.send(()).unwrap();
        wait_until(app, |app| app.pending_launches.is_empty());
        assert_eq!(app.work_message.as_deref(), Some("Started btui-2"));
        assert!(app.work_error().is_none());
    }

    #[test]
    fn concurrent_failures_and_warnings_are_individually_dismissible_on_both_screens() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut harness = test_app(Duration::ZERO, false);
        let app = &mut harness.app;
        let (first, release_first) = held_launch(
            "btui-1",
            Err(anyhow::anyhow!(
                "first failed {}",
                "long diagnostic ".repeat(30)
            )),
        );
        let (second, release_second) = held_launch(
            "btui-2",
            Ok(crate::work::LaunchReport {
                message: "Started btui-2".into(),
                warning: Some("focus failed".into()),
            }),
        );
        app.pending_launches.extend([first, second]);
        release_first.send(()).unwrap();
        release_second.send(()).unwrap();
        wait_until(app, |app| app.pending_launches.is_empty());
        assert_eq!(app.work_error_count(), 2);
        // Later success and transient-feedback clearing must not discard unseen outcomes.
        app.report_work_started("Another task started".into(), None);
        app.clear_work_success();
        let mut seen = Vec::new();
        while let Some(error) = app.work_error() {
            let id = error.split(':').next().unwrap().to_owned();
            seen.push(error.to_owned());
            for screen in [Screen::Browser, Screen::Issue] {
                app.screen = screen;
                for width in [80, 140] {
                    let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
                    terminal
                        .draw(|frame| crate::ui::draw(frame, app, None))
                        .unwrap();
                    let text: String = terminal
                        .backend()
                        .buffer()
                        .content()
                        .iter()
                        .map(|cell| cell.symbol())
                        .collect();
                    assert!(text.contains(&id));
                }
            }
            assert!(app.dismiss_work_error());
        }
        assert!(
            seen.iter()
                .any(|error| error.contains("btui-1: first failed"))
        );
        assert!(
            seen.iter()
                .any(|error| error.contains("btui-2: focus failed"))
        );
        assert_eq!(app.work_error_count(), 0);
        assert!(!app.dismiss_work_error());
    }

    #[test]
    fn feed_failure_is_visible_on_browser_and_issue_screens() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.event_refresh_error = Some("disconnected".into());
        for screen in [Screen::Browser, Screen::Issue] {
            harness.app.screen = screen;
            let mut terminal = Terminal::new(TestBackend::new(140, 30)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut harness.app, None))
                .unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains("Event feed: disconnected"));
            assert!(text.contains("periodic refresh continues"));
        }
    }

    #[test]
    fn event_refresh_keeps_the_selected_relationship() {
        struct Source;
        impl IssueSource for Source {
            fn list(&self, _: ListOptions) -> anyhow::Result<Vec<Issue>> {
                Ok(serde_json::from_str(include_str!(
                    "../tests/fixtures/bd-show.json"
                ))?)
            }
            fn show(&self, _: &str) -> anyhow::Result<Issue> {
                Ok(self.list(ListOptions::default())?.remove(0))
            }
            fn revision(&self) -> anyhow::Result<String> {
                Ok("stable".into())
            }
        }
        let mut app = App::with_source(Box::new(Source));
        wait_until(&mut app, |app| !app.loading_list);
        app.open_selected_issue();
        wait_until(&mut app, |app| !app.loading_detail);
        app.select_next_relationship();
        assert_eq!(app.relationship_index, 1);
        app.external_change();
        wait_until(&mut app, |app| !app.loading_list && !app.loading_detail);
        assert_eq!(app.relationship_index, 1);
        assert_eq!(app.relationships()[app.relationship_index].1.id, "btui-2");
    }

    #[test]
    fn reconciliation_reloads_unchanged_timestamps_and_preserves_selection() {
        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.select_next();
        harness.app.open_selected_issue();
        wait_until(&mut harness.app, |app| !app.loading_detail);
        let before = harness.show_calls.load(Ordering::SeqCst);
        // Dependency/comment changes can leave updated_at unchanged.
        harness.issues.lock().unwrap()[1].notes = "external change".into();
        harness.app.tick(harness.app.next_reconciliation);
        wait_until(&mut harness.app, |app| {
            !app.loading_list && !app.loading_detail
        });
        assert_eq!(harness.app.detail.as_ref().unwrap().id, "btui-2");
        assert_eq!(
            harness.app.detail.as_ref().unwrap().notes,
            "external change"
        );
        assert!(harness.show_calls.load(Ordering::SeqCst) > before);
    }

    #[test]
    fn event_bursts_coalesce_refreshes_and_invalidate_prefetch_generations() {
        let mut harness = test_app(Duration::from_millis(20), false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        let before = harness.list_calls.load(Ordering::SeqCst);
        let old = harness.app.prefetch_generation;
        harness.app.external_change();
        for _ in 0..100 {
            harness.app.external_change();
        }
        assert_ne!(harness.app.prefetch_generation, old);
        assert!(harness.app.refresh_after_load);
        wait_until(&mut harness.app, |app| !app.loading_list);
        assert_eq!(harness.list_calls.load(Ordering::SeqCst), before + 2);
        assert_eq!(harness.app.detail.as_ref().unwrap().id, "btui-1");
    }

    #[test]
    fn targeted_change_keeps_unrelated_enrichment_and_uses_server_order() {
        let mut h = test_app(Duration::from_millis(5), false);
        wait_until(&mut h.app, |a| !a.loading_list);
        h.app.open_selected_issue();
        wait_until(&mut h.app, |a| !a.loading_detail);
        let unrelated = issue("other", "same");
        h.app.detail_cache.insert("other".into(), unrelated.clone());
        {
            let mut rows = h.issues.lock().unwrap();
            rows.reverse();
            rows[1].comment_count = 3;
            rows[1].dependency_count = 2;
        }
        h.app.apply_invalidation(Some("btui-2"));
        assert!(!h.app.detail_cache.contains_key("btui-1"));
        assert_eq!(h.app.detail_cache.get("other"), Some(&unrelated));
        wait_until(&mut h.app, |a| !a.loading_list && !a.loading_detail);
        assert_eq!(h.app.issues, *h.issues.lock().unwrap());
        assert_eq!(h.app.selected_issue().unwrap().id, "btui-1");
        assert_eq!(h.app.detail.as_ref().unwrap().comment_count, 3);
        h.app.apply_invalidation(Some("btui-1"));
        assert!(!h.app.detail_cache.contains_key("btui-1"));
        h.app.refresh();
        assert!(h.app.detail_cache.is_empty());
    }

    #[test]
    fn unrelated_event_skips_show_but_failed_enrichment_stays_dirty() {
        let mut h = test_app(Duration::ZERO, false);
        wait_until(&mut h.app, |a| !a.loading_list);
        h.app.open_selected_issue();
        wait_until(&mut h.app, |a| a.detail_cache.len() == 2);
        let before = h.show_calls.load(Ordering::SeqCst);
        h.app.apply_invalidation(Some("unrelated"));
        wait_until(&mut h.app, |a| !a.loading_list);
        assert_eq!(h.show_calls.load(Ordering::SeqCst), before);

        let (send, responses) = mpsc::channel();
        let _worker_replies = std::mem::replace(&mut h.app.loader.responses, responses);
        for id in ["btui-1", "unrelated"] {
            h.app.apply_invalidation(Some(id));
            send.send(LoadResponse::List {
                generation: h.app.generation,
                result: Ok(h.app.issues.clone()),
            })
            .unwrap();
            h.app.poll();
            assert!(h.app.loading_detail);
            send.send(LoadResponse::Detail {
                generation: h.app.detail_generation,
                id: "btui-1".into(),
                result: Box::new(Err("show failed".into())),
            })
            .unwrap();
            h.app.poll();
            assert!(h.app.force_detail_refresh);
        }
    }

    #[test]
    fn failed_initial_show_retries_after_unrelated_list_with_same_timestamp() {
        let mut h = test_app(Duration::ZERO, false);
        wait_until(&mut h.app, |a| !a.loading_list);
        let (send, responses) = mpsc::channel();
        let _worker_replies = std::mem::replace(&mut h.app.loader.responses, responses);
        h.app.open_selected_issue();
        let first = h.app.detail_generation;
        send.send(LoadResponse::Detail {
            generation: first,
            id: "btui-1".into(),
            result: Box::new(Err("show failed".into())),
        })
        .unwrap();
        h.app.poll();
        assert_eq!(h.app.error.as_deref(), Some("show failed"));
        h.app.apply_invalidation(Some("unrelated"));
        send.send(LoadResponse::List {
            generation: h.app.generation,
            result: Ok(h.app.issues.clone()),
        })
        .unwrap();
        h.app.poll();
        assert!(h.app.loading_detail);
        assert_ne!(h.app.detail_generation, first);
        let mut detail = h.app.issues[0].clone();
        detail.notes = "retried".into();
        send.send(LoadResponse::Detail {
            generation: h.app.detail_generation,
            id: detail.id.clone(),
            result: Box::new(Ok(detail)),
        })
        .unwrap();
        h.app.poll();
        assert_eq!(h.app.detail.as_ref().unwrap().notes, "retried");
        assert!(!h.app.force_detail_refresh);
    }

    #[test]
    fn delayed_show_completes_during_continuous_unrelated_writes() {
        let mut h = test_app(Duration::from_millis(40), false);
        wait_until(&mut h.app, |a| !a.loading_list);
        h.app.open_selected_issue();
        let generation = h.app.detail_generation;
        let deadline = Instant::now() + Duration::from_secs(2);
        while h.app.detail.as_ref().unwrap().comments.is_empty() {
            assert!(Instant::now() < deadline);
            h.app.apply_invalidation(Some("unrelated"));
            h.app.poll();
            assert_eq!(h.app.detail_generation, generation);
            thread::sleep(Duration::from_millis(2));
        }
        assert!(h.app.detail_cache.contains_key("btui-1"));
    }

    #[test]
    fn cached_open_relationship_cannot_lift_a_newer_list_veto() {
        let mut h = test_app(Duration::ZERO, false);
        wait_until(&mut h.app, |a| a.list_valid);
        h.app.open_selected_issue();
        wait_until(&mut h.app, |a| a.detail_cache.contains_key("btui-2"));
        h.issues.lock().unwrap()[1].status = "deferred".into();
        h.app.apply_invalidation(Some("unrelated"));
        wait_until(&mut h.app, |a| a.list_valid);
        assert!(!h.app.detail_cache.contains_key("btui-2"));
        h.app.open_selected_relationship();
        assert!(h.app.loading_detail);
        assert!(h.app.launch_flag().is_err());
        wait_until(&mut h.app, |a| !a.loading_detail);
        assert_eq!(h.app.work_issue().unwrap().status, "deferred");
    }

    #[test]
    fn mixed_monitor_batches_and_revisions_publish_then_reconcile_a_delayed_show() {
        let mut h = test_app(Duration::from_millis(40), false);
        wait_until(&mut h.app, |a| a.revision.is_some());
        h.app.event_monitor = Some(EventMonitor::fixture());
        h.app.open_selected_issue();
        let mut seq = 0;
        let deadline = Instant::now() + Duration::from_secs(2);
        while h.app.detail.as_ref().unwrap().comments.is_empty() {
            assert!(Instant::now() < deadline);
            for id in ["other-a", "other-b"] {
                seq += 1;
                h.app.event_monitor.as_ref().unwrap().feed_update(seq, id);
            }
            if !h.app.checking_revision {
                *h.revision.lock().unwrap() = format!("commit-{seq}");
                h.app.request_revision(Instant::now());
            }
            h.app.poll();
            thread::sleep(Duration::from_millis(2));
        }
        assert!(h.app.force_detail_refresh);
        assert!(h.app.launch_flag().is_err());
        assert!(!h.app.detail_cache.contains_key("btui-1"));
        h.issues.lock().unwrap()[0].notes = "settled".into();
        wait_until(&mut h.app, |a| {
            !a.loading_detail && !a.loading_list && !a.checking_revision
        });
        assert_eq!(h.app.detail_cache["btui-1"].notes, "settled");
        assert!(!h.app.force_detail_refresh);
    }

    #[test]
    fn delayed_show_retries_if_newly_discovered_relationship_changed() {
        let mut h = test_app(Duration::from_millis(10), false);
        wait_until(&mut h.app, |a| !a.loading_list);
        h.app.open_selected_issue();
        assert!(h.app.detail.as_ref().unwrap().dependencies.is_empty());
        h.app.apply_invalidation(Some("btui-2"));
        wait_until(&mut h.app, |a| !a.loading_list && !a.loading_detail);
        assert_eq!(
            h.requested_shows
                .lock()
                .unwrap()
                .iter()
                .filter(|id| *id == "btui-1")
                .count(),
            2
        );
        assert_eq!(h.app.detail.as_ref().unwrap().dependencies[0].id, "btui-2");
    }

    #[test]
    fn continuous_invalidations_publish_progress_then_converge() {
        let mut h = test_app(Duration::from_millis(20), false);
        h.app.apply_invalidation(Some("btui-1"));
        h.issues.lock().unwrap().retain(|i| i.id == "btui-2");
        wait_until(&mut h.app, |_| h.list_calls.load(Ordering::SeqCst) >= 2);
        assert!(!h.app.issues.is_empty());
        for next in 3..6 {
            h.app.apply_invalidation(Some("btui-2"));
            wait_until(&mut h.app, |_| h.list_calls.load(Ordering::SeqCst) >= next);
            assert!(!h.app.issues.is_empty());
        }
        wait_until(&mut h.app, |a| !a.loading_list);
        assert_eq!(h.app.issues, *h.issues.lock().unwrap());
    }

    #[test]
    fn invalidation_prevents_late_prefetch_from_repopulating_cache() {
        let mut harness = test_app(Duration::from_millis(30), false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.loader.warm_details(vec!["btui-1".into()]);
        let deadline = Instant::now() + Duration::from_secs(2);
        while harness.show_calls.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        harness.app.external_change();
        wait_until(&mut harness.app, |app| !app.loading_list);
        // Both workers have completed; poll every queued response.
        thread::sleep(Duration::from_millis(40));
        harness.app.poll();
        assert!(!harness.app.detail_cache.contains_key("btui-1"));
    }

    #[test]
    fn status_search_tracks_foreground_and_prefetched_changes() {
        for linked in [false, true] {
            let mut h = test_app(Duration::ZERO, false);
            let app = &mut h.app;
            wait_until(app, |a| a.list_valid);
            for c in "open".chars() {
                app.push_filter(c);
            }
            assert_eq!(app.visible, [0, 1]);
            h.issues.lock().unwrap()[usize::from(linked)].status = "blocked".into();
            app.open_selected_issue();
            if linked {
                wait_until(app, |a| a.detail_cache.contains_key("btui-2"));
                app.open_selected_relationship();
                assert!(!app.loading_detail);
            } else {
                wait_until(app, |a| !a.loading_detail);
            }
            app.close_issue();
            assert_eq!(app.visible, [usize::from(!linked)]);
            assert_eq!(app.work_issue().unwrap().status, "open");
            app.clear_filter();
            assert_eq!(app.visible.len(), 2);
        }
    }

    #[test]
    fn compact_footer_exposes_agent_and_actions_at_common_widths() {
        use crate::{
            agent::AgentKind,
            ui::{self, ClickTarget},
        };
        use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyCode};
        let mut h = test_app(Duration::ZERO, false);
        let app = &mut h.app;
        wait_until(app, |a| a.list_valid);
        for width in [120, 140] {
            for (agent, name) in [
                (Some(AgentKind::Claude), "Claude"),
                (Some(AgentKind::Codex), "Codex"),
                (None, "no agent"),
            ] {
                let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
                terminal.draw(|frame| ui::draw(frame, app, agent)).unwrap();
                let buf = terminal.backend().buffer();
                let footer: String = (0..width).map(|x| buf[(x, 29)].symbol()).collect();
                assert_eq!(footer.contains(&format!("w {name}")), agent.is_some());
                for (key, label) in [
                    ('f', "f filters"),
                    ('y', "y why"),
                    ('t', "t tree"),
                    ('h', "h hist"),
                    ('w', "w "),
                    ('a', "a/A"),
                    ('r', "r load"),
                    ('q', "q quit"),
                    ('u', "u info"),
                ] {
                    if agent.is_none() && matches!(key, 'a' | 'w') {
                        assert!(!footer.contains(label));
                        continue;
                    }
                    let x = footer.find(label).unwrap() as u16;
                    for col in x..x + label.len() as u16 {
                        assert_eq!(
                            ui::click_target(buf.area, app, agent, col, 29),
                            Some(ClickTarget::Key(KeyCode::Char(key)))
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn clicks_match_rendered_rows_controls_and_scrolled_relationships() {
        use crate::ui::{self, ClickTarget};
        use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyCode};

        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        let app = &mut harness.app;
        // Verify hit testing against actual rendered text at both layout widths.
        for width in [69, 160] {
            let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
            terminal.draw(|frame| ui::draw(frame, app, None)).unwrap();
            let area = terminal.backend().buffer().area;
            let hit = |x, y| ui::click_target(area, app, None, x, y);
            assert_eq!(hit(2, 4), Some(ClickTarget::Issue(0)));
            assert_eq!(hit(2, 5), Some(ClickTarget::Issue(1)));
            assert_eq!(hit(2, 6), None); // blank list row
            assert_eq!(hit(0, 4), None); // border
            assert_eq!(hit(1, 4), None); // padding
            assert_eq!(hit(2, 3), None); // title
            assert_eq!(hit(2, 1), None); // header
            assert_eq!(hit(1, 29), Some(ClickTarget::Key(KeyCode::Enter)));
            assert_eq!(terminal.backend().buffer()[(1, 29)].symbol(), "e");
            assert_eq!(hit(6, 29), None); // gap between controls
            assert_eq!(hit(width, 29), None);
            if width == 69 {
                assert_eq!(hit(68, 29), None); // clipped control
            }
        }
        app.filtering = true;
        app.select_issue_at(1);
        assert_eq!(app.detail.as_ref().unwrap().id, "btui-2");
        assert!(!app.filtering);
        app.select_issue_at(99);
        assert_eq!(app.list_state.selected(), Some(1));
        app.update_list_viewport(1);
        let area = ratatui::layout::Rect::new(0, 0, 160, 30);
        assert_eq!(
            ui::click_target(area, app, None, 2, 4),
            Some(ClickTarget::Issue(1))
        );
        app.open_selected_issue();
        wait_until(app, |app| !app.loading_detail);
        app.detail.as_mut().unwrap().dependencies = (0..20)
            .map(|index| RelatedIssue {
                id: format!("related-{index}"),
                title: format!("Related {index}"),
                status: "open".into(),
                priority: 2,
                issue_type: "task".into(),
                dependency_type: "blocks".into(),
            })
            .collect();
        for width in [70, 160] {
            let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
            terminal.draw(|frame| ui::draw(frame, app, None)).unwrap();
            app.scroll(ScrollPane::Relationships, 3);
            terminal.draw(|frame| ui::draw(frame, app, None)).unwrap();
            let buffer = terminal.backend().buffer();
            let mut rows = Vec::new();
            for y in 0..30 {
                for x in 0..width {
                    if ui::click_target(buffer.area, app, None, x, y)
                        == Some(ClickTarget::Relationship(app.relationship_scroll))
                    {
                        rows.push((x, y));
                        break;
                    }
                }
            }
            assert_eq!(rows.len(), 2);
            assert_eq!(buffer[rows[0]].symbol(), "d"); // depends on
            assert_eq!(buffer[rows[1]].symbol(), "r"); // related ID
            app.select_relationship_at(app.relationship_scroll);
            assert_eq!(app.relationship_index, app.relationship_scroll);
            let selected = app.relationship_index;
            app.select_relationship_at(999);
            assert_eq!(app.relationship_index, selected);
        }
    }

    #[test]
    fn delayed_initial_load_returns_without_blocking() {
        let started = Instant::now();
        let mut harness = test_app(Duration::from_millis(100), false);

        assert!(started.elapsed() < Duration::from_millis(50));
        assert!(harness.app.loading_list);
        wait_until(&mut harness.app, |app| !app.loading_list);
        assert_eq!(harness.app.issues.len(), 2);
    }

    #[test]
    fn navigation_uses_pre_rendered_list_detail_and_never_calls_show() {
        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);

        harness.app.select_next();
        harness.app.select_previous();
        harness.app.select_last();

        assert_eq!(harness.list_calls.load(Ordering::SeqCst), 1);
        assert_eq!(harness.show_calls.load(Ordering::SeqCst), 0);
        assert_eq!(harness.app.detail.as_ref().unwrap().id, "btui-2");
    }

    #[test]
    fn refresh_retains_selection_and_ignores_stale_response() {
        let mut harness = test_app(Duration::from_millis(50), false);
        harness.issues.lock().unwrap()[1].updated_at = "v2".to_owned();
        harness.app.refresh();

        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.select_last();
        harness.issues.lock().unwrap().reverse();
        harness.app.refresh();
        wait_until(&mut harness.app, |app| !app.loading_list);

        assert_eq!(harness.app.detail.as_ref().unwrap().id, "btui-2");
        assert_eq!(harness.app.detail.as_ref().unwrap().updated_at, "v2");
        assert_eq!(harness.list_calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn revision_change_refreshes_once_and_preserves_selection() {
        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        wait_until(&mut harness.app, |app| app.revision.is_some());
        harness.app.select_last();
        harness
            .issues
            .lock()
            .unwrap()
            .insert(0, issue("btui-new", "v1"));
        *harness.revision.lock().unwrap() = "revision-2".to_owned();

        harness.app.tick(Instant::now() + REVISION_POLL_INTERVAL);
        wait_until(&mut harness.app, |app| {
            !app.loading_list && app.issues.len() == 3
        });

        assert_eq!(harness.list_calls.load(Ordering::SeqCst), 2);
        assert_eq!(harness.app.detail.as_ref().unwrap().id, "btui-2");
        assert!(!harness.app.showing_refresh);
    }

    #[test]
    fn unchanged_revision_does_not_run_another_list() {
        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        wait_until(&mut harness.app, |app| app.revision.is_some());

        harness.app.tick(Instant::now() + REVISION_POLL_INTERVAL);
        wait_until(&mut harness.app, |_| {
            harness.revision_calls.load(Ordering::SeqCst) >= 2
        });
        harness.app.poll();

        assert_eq!(harness.list_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn revision_failure_is_visible_and_the_next_probe_recovers() {
        let mut harness = test_app(Duration::from_millis(20), false);
        harness.revision_failures.store(1, Ordering::SeqCst);
        wait_until(&mut harness.app, |app| !app.loading_list);
        wait_until(&mut harness.app, |app| app.auto_refresh_error.is_some());

        assert_eq!(
            harness.app.auto_refresh_error.as_deref(),
            Some("simulated revision failure")
        );

        harness.app.tick(Instant::now() + REVISION_POLL_INTERVAL);
        wait_until(&mut harness.app, |app| {
            app.auto_refresh_error.is_none() && app.revision.is_some()
        });

        assert_eq!(harness.list_calls.load(Ordering::SeqCst), 1);
        assert_eq!(harness.revision_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn invalid_response_keeps_last_good_view_and_ignores_superseded_results() {
        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        let app = &mut harness.app;
        app.select_last();
        let issues = app.issues.clone();
        let detail = app.detail.clone();
        let (send, responses) = mpsc::channel();
        app.loader.responses = responses;
        app.generation += 1;
        let generation = app.generation;
        send.send(LoadResponse::List {
            generation,
            result: Err("unsupported bd schema_version 2; btui supports schema 1".into()),
        })
        .unwrap();
        send.send(LoadResponse::List {
            generation: generation - 1,
            result: Ok(Vec::new()),
        })
        .unwrap();
        app.poll();
        assert_eq!(app.issues, issues);
        assert_eq!(app.detail, detail);
        assert_eq!(app.selected_issue().unwrap().id, "btui-2");
        assert!(app.read_error().unwrap().contains("schema_version 2"));
        send.send(LoadResponse::List {
            generation,
            result: Ok(issues),
        })
        .unwrap();
        app.poll();
        assert!(app.read_error().is_none());
    }

    #[test]
    fn background_failure_is_recoverable_ui_state() {
        let mut harness = test_app(Duration::ZERO, true);

        wait_until(&mut harness.app, |app| !app.loading_list);

        assert_eq!(harness.app.read_error(), Some("simulated bd failure"));
    }

    #[test]
    fn view_and_sort_changes_request_matching_list_options() {
        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);

        harness.app.set_view(ListView::Closed);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.cycle_sort();
        wait_until(&mut harness.app, |app| !app.loading_list);

        assert_eq!(
            *harness.requested.lock().unwrap(),
            [
                ListOptions::default(),
                ListOptions {
                    view: ListView::Closed,
                    sort: ListSort::Priority,
                },
                ListOptions {
                    view: ListView::Closed,
                    sort: ListSort::Updated,
                },
            ]
        );
    }

    #[test]
    fn filter_matches_human_visible_fields_and_can_be_cleared() {
        let mut harness = test_app(Duration::ZERO, false);
        harness.issues.lock().unwrap()[1].labels = vec!["frontend".to_owned()];
        harness.app.refresh();
        wait_until(&mut harness.app, |app| !app.loading_list);

        for character in "frontend".chars() {
            harness.app.push_filter(character);
        }
        assert_eq!(harness.app.visible.len(), 1);
        assert_eq!(harness.app.detail.as_ref().unwrap().id, "btui-2");

        harness.app.clear_filter();
        assert_eq!(harness.app.visible.len(), 2);
        assert_eq!(harness.app.detail.as_ref().unwrap().id, "btui-2");
    }

    #[test]
    fn work_success_is_transient_but_errors_require_explicit_dismissal() {
        let mut harness = test_app(Duration::ZERO, false);
        harness
            .app
            .report_work_started("Started Codex".to_owned(), Some("focus warning".to_owned()));

        harness.app.clear_work_success();
        assert_eq!(harness.app.work_message, None);
        assert_eq!(harness.app.work_error(), Some("focus warning"));

        assert!(harness.app.dismiss_work_error());
        assert_eq!(harness.app.work_error(), None);
        assert!(!harness.app.dismiss_work_error());
    }

    #[test]
    fn pane_scrolling_is_bounded_and_does_not_change_issue_selection() {
        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.update_list_viewport(1);

        harness.app.scroll(ScrollPane::IssueList, 50);
        assert_eq!(harness.app.list_scroll, 1);
        assert_eq!(harness.app.list_state.selected(), Some(0));
        assert_eq!(harness.app.detail.as_ref().unwrap().id, "btui-1");

        harness.app.update_preview_scroll_max(7);
        harness.app.scroll(ScrollPane::Preview, 50);
        assert_eq!(harness.app.preview_scroll, 7);
        harness.app.scroll(ScrollPane::Preview, -50);
        assert_eq!(harness.app.preview_scroll, 0);

        harness.app.update_issue_scroll_max(11);
        harness.app.scroll(ScrollPane::IssueBody, 50);
        assert_eq!(harness.app.issue_scroll, 11);
        harness.app.update_issue_scroll_max(4);
        assert_eq!(harness.app.issue_scroll, 4);
    }

    #[test]
    fn keyboard_selection_and_relationship_navigation_keep_targets_visible() {
        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.update_list_viewport(1);
        harness.app.select_last();
        assert_eq!(harness.app.list_scroll, 1);

        harness.app.detail.as_mut().unwrap().dependencies = (0..4)
            .map(|index| RelatedIssue {
                id: format!("btui-related-{index}"),
                title: format!("Related {index}"),
                status: "open".to_owned(),
                priority: 2,
                issue_type: "task".to_owned(),
                dependency_type: "blocks".to_owned(),
            })
            .collect();
        harness.app.update_relationship_viewport(2);
        harness.app.select_next_relationship();
        harness.app.select_next_relationship();
        assert_eq!(harness.app.relationship_index, 2);
        assert_eq!(harness.app.relationship_scroll, 1);

        harness.app.scroll(ScrollPane::Relationships, 50);
        assert_eq!(harness.app.relationship_scroll, 2);
        assert_eq!(harness.app.relationship_index, 2);
    }

    #[test]
    fn issue_screen_loads_extended_detail_and_returns_to_preserved_browser() {
        let mut harness = test_app(Duration::from_millis(20), false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.select_last();

        harness.app.open_selected_issue();
        assert_eq!(harness.app.screen, Screen::Issue);
        assert!(harness.app.loading_detail);
        assert_eq!(harness.app.detail.as_ref().unwrap().id, "btui-2");
        wait_until(&mut harness.app, |app| !app.loading_detail);

        assert_eq!(harness.app.detail.as_ref().unwrap().comments.len(), 1);
        assert_eq!(harness.app.relationships()[0].1.id, "btui-1");
        wait_until(&mut harness.app, |app| {
            app.detail_cache.contains_key("btui-1")
        });
        assert_eq!(harness.show_calls.load(Ordering::SeqCst), 2);

        harness.app.close_issue();
        assert_eq!(harness.app.screen, Screen::Browser);
        assert_eq!(harness.app.detail.as_ref().unwrap().id, "btui-2");

        harness.app.open_selected_issue();
        assert!(!harness.app.loading_detail);
        assert_eq!(harness.show_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn detail_reload_keeps_status_guard_after_return_to_browser() {
        let mut harness = test_app(Duration::ZERO, false);
        let app = &mut harness.app;
        wait_until(app, |a| !a.loading_list);
        app.open_selected_issue();
        wait_until(app, |a| !a.loading_detail);
        harness.issues.lock().unwrap()[0].status = "closed".into();
        app.reload_issue();
        wait_until(app, |a| !a.loading_detail);
        app.close_issue();
        let row = app.work_issue().unwrap();
        assert_eq!(row.status, "closed");
        assert!(WorkRequest::for_issue(row, "/unused".into(), Ok(false)).is_err());
    }

    #[test]
    fn list_refresh_preserves_and_reloads_stale_open_issue_detail() {
        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.open_selected_issue();
        wait_until(&mut harness.app, |app| !app.loading_detail);
        assert_eq!(harness.app.detail.as_ref().unwrap().comments.len(), 1);

        harness.issues.lock().unwrap()[0].updated_at = "v2".to_owned();
        harness.app.refresh();
        wait_until(&mut harness.app, |app| {
            !app.loading_list && !app.loading_detail
        });

        assert_eq!(harness.app.screen, Screen::Issue);
        assert_eq!(harness.app.detail.as_ref().unwrap().updated_at, "v2");
        assert_eq!(harness.app.detail.as_ref().unwrap().comments.len(), 1);
    }

    #[test]
    fn list_refresh_revalidates_open_detail_that_disappears_after_close() {
        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.open_selected_issue();
        wait_until(&mut harness.app, |app| !app.loading_detail);
        let show_calls_before_refresh = harness
            .requested_shows
            .lock()
            .unwrap()
            .iter()
            .filter(|id| *id == "btui-1")
            .count();

        harness.issues.lock().unwrap()[0].status = "closed".to_owned();
        harness.app.refresh();
        wait_until(&mut harness.app, |app| {
            !app.loading_list && !app.loading_detail
        });

        assert_eq!(harness.app.screen, Screen::Issue);
        assert_eq!(harness.app.detail.as_ref().unwrap().id, "btui-1");
        assert_eq!(harness.app.detail.as_ref().unwrap().status, "closed");
        assert_eq!(
            harness
                .requested_shows
                .lock()
                .unwrap()
                .iter()
                .filter(|id| *id == "btui-1")
                .count(),
            show_calls_before_refresh + 1
        );
    }

    #[test]
    fn selected_relationship_opens_related_issue_without_blocking() {
        let mut harness = test_app(Duration::from_millis(20), false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.open_selected_issue();
        wait_until(&mut harness.app, |app| !app.loading_detail);
        wait_until(&mut harness.app, |app| {
            app.detail_cache.contains_key("btui-2")
        });

        harness.app.open_selected_relationship();

        assert_eq!(harness.app.detail.as_ref().unwrap().id, "btui-2");
        assert!(!harness.app.loading_detail);
        assert_eq!(harness.show_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn relationship_warming_deduplicates_and_bounds_concurrency() {
        let mut harness = test_app(Duration::from_millis(40), false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.detail.as_mut().unwrap().dependencies = [0, 1, 1, 2]
            .into_iter()
            .map(|index| RelatedIssue {
                id: format!("btui-related-{index}"),
                title: format!("Related {index}"),
                status: "open".to_owned(),
                priority: 2,
                issue_type: "task".to_owned(),
                dependency_type: "blocks".to_owned(),
            })
            .collect();

        harness.app.warm_relationship_cache();
        wait_until(&mut harness.app, |app| {
            [0, 1, 2].into_iter().all(|index| {
                app.detail_cache
                    .contains_key(&format!("btui-related-{index}"))
            })
        });

        let requested = harness.requested_shows.lock().unwrap();
        assert_eq!(requested.len(), 3);
        assert_eq!(requested.iter().collect::<HashSet<_>>().len(), 3);
        assert_eq!(harness.max_active_shows.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn relationship_warming_orders_uncached_ids_by_selection_proximity() {
        let mut harness = test_app(Duration::ZERO, false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.detail.as_mut().unwrap().dependencies = (0..5)
            .map(|index| RelatedIssue {
                id: format!("btui-related-{index}"),
                title: format!("Related {index}"),
                status: "open".to_owned(),
                priority: 2,
                issue_type: "task".to_owned(),
                dependency_type: "blocks".to_owned(),
            })
            .collect();
        harness.app.relationship_index = 2;
        harness
            .app
            .detail_cache
            .insert("btui-related-1".to_owned(), issue("btui-related-1", "v1"));

        assert_eq!(
            harness.app.uncached_relationships_by_proximity(),
            [
                "btui-related-2",
                "btui-related-3",
                "btui-related-4",
                "btui-related-0",
            ]
        );
    }

    #[test]
    fn failed_relationship_prefetch_does_not_replace_or_error_current_issue() {
        struct FailingPrefetchSource {
            calls: Arc<AtomicUsize>,
        }

        impl IssueSource for FailingPrefetchSource {
            fn list(&self, _options: ListOptions) -> Result<Vec<Issue>> {
                Ok(vec![issue("btui-1", "v1")])
            }

            fn show(&self, id: &str) -> Result<Issue> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if id == "btui-2" {
                    bail!("simulated prefetch failure");
                }
                let mut detail = issue("btui-1", "v1");
                detail.dependencies = vec![RelatedIssue {
                    id: "btui-2".to_owned(),
                    title: "Related issue".to_owned(),
                    status: "open".to_owned(),
                    priority: 2,
                    issue_type: "task".to_owned(),
                    dependency_type: "blocks".to_owned(),
                }];
                Ok(detail)
            }

            fn revision(&self) -> Result<String> {
                Ok("revision-1".to_owned())
            }
        }

        let calls = Arc::new(AtomicUsize::new(0));
        let mut app = App::with_source(Box::new(FailingPrefetchSource {
            calls: Arc::clone(&calls),
        }));
        wait_until(&mut app, |app| !app.loading_list);
        app.open_selected_issue();
        wait_until(&mut app, |app| !app.loading_detail);
        wait_until(&mut app, |_| calls.load(Ordering::SeqCst) == 2);
        thread::sleep(Duration::from_millis(5));
        app.poll();

        assert_eq!(app.detail.as_ref().unwrap().id, "btui-1");
        assert_eq!(app.error, None);
        assert!(!app.detail_cache.contains_key("btui-2"));
    }

    #[test]
    fn closing_issue_ignores_in_flight_detail_response() {
        let mut harness = test_app(Duration::from_millis(50), false);
        wait_until(&mut harness.app, |app| !app.loading_list);
        harness.app.open_selected_issue();

        harness.app.close_issue();
        thread::sleep(Duration::from_millis(60));
        harness.app.poll();

        assert_eq!(harness.app.screen, Screen::Browser);
        assert_eq!(harness.app.detail.as_ref().unwrap().comments.len(), 0);
    }

    #[test]
    fn issue_screen_keeps_preview_when_detail_loading_fails() {
        struct FailingDetailSource;

        impl IssueSource for FailingDetailSource {
            fn list(&self, _options: ListOptions) -> Result<Vec<Issue>> {
                Ok(vec![issue("btui-1", "v1")])
            }

            fn show(&self, _id: &str) -> Result<Issue> {
                bail!("simulated detail failure")
            }

            fn revision(&self) -> Result<String> {
                Ok("revision-1".to_owned())
            }
        }

        let mut app = App::with_source(Box::new(FailingDetailSource));
        wait_until(&mut app, |app| !app.loading_list);
        app.open_selected_issue();
        wait_until(&mut app, |app| !app.loading_detail);

        assert_eq!(app.screen, Screen::Issue);
        assert_eq!(app.detail.as_ref().unwrap().id, "btui-1");
        assert_eq!(app.error.as_deref(), Some("simulated detail failure"));
    }
}
