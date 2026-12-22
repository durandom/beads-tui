use super::*;
use crate::bd::optional::Reader;
use crate::bd::{
    self,
    capability::{Capabilities, Feature, Unavailable},
    readiness::{Explanation, Flags},
};
use ratatui::crossterm::event::KeyCode;

type Job = Box<dyn FnOnce(&mut Reader) + Send>;
pub struct Reply<T> {
    rx: Receiver<Result<T, Unavailable>>,
    _active: Arc<()>,
}

// Optional probes and diagnostics never occupy the list, show or revision
// queues. Replacing a reply channel invalidates even a late successful read.
pub(super) struct Optional {
    owner: Option<Arc<()>>,
    workers: Vec<thread::JoinHandle<()>>,
    eligibility: Sender<Job>,
    jobs: Sender<Job>,
    caps: Arc<std::sync::OnceLock<Capabilities>>,
}
impl Drop for Optional {
    fn drop(&mut self) {
        self.owner.take();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}
impl Optional {
    pub(super) fn start(route: &bd::Route) -> Self {
        let caps = Arc::default();
        let owner = Arc::new(());
        let spawn = |name: &str| {
            let (jobs, rx) = mpsc::channel::<Job>();
            let mut reader = Reader {
                route: route.clone(),
                owner: Arc::downgrade(&owner),
                request: Arc::downgrade(&owner),
            };
            let worker = thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    while reader.owner.strong_count() > 0 {
                        match rx.recv_timeout(Duration::from_millis(30)) {
                            Ok(job) => job(&mut reader),
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                        }
                    }
                })
                .expect("start optional reader");
            (jobs, worker)
        };
        let (jobs, worker) = spawn("btui-bd-inspector");
        let (eligibility, flags) = spawn("btui-bd-flags");
        Self {
            eligibility,
            jobs,
            caps,
            owner: Some(owner),
            workers: vec![worker, flags],
        }
    }
    pub(super) fn probe_failed(&self) -> bool {
        self.caps.get().is_some_and(Capabilities::failed)
    }

    // Share one attempt across both queues. A successful list gives a
    // failed probe one more chance, even when there are no visible rows.
    pub(super) fn list_loaded(&mut self) {
        if self.probe_failed() {
            self.caps = Arc::default();
        }
        if self.caps.get().is_none() {
            let caps = self.caps.clone();
            let _ = self.eligibility.send(Box::new(move |reader| {
                reader.request = reader.owner.clone();
                caps.get_or_init(|| Capabilities::detect(reader));
            }));
        }
    }

    fn submit<T: Send + 'static>(
        &self,
        queue: &Sender<Job>,
        job: impl FnOnce(&Capabilities, &Reader) -> Result<T, Unavailable> + Send + 'static,
    ) -> Reply<T> {
        let (tx, rx) = mpsc::channel();
        let active = Arc::new(());
        let request = Arc::downgrade(&active);
        let caps = self.caps.clone();
        let _ = queue.send(Box::new(move |reader| {
            if request.strong_count() == 0 {
                return;
            }
            reader.request = reader.owner.clone();
            let caps = caps.get_or_init(|| Capabilities::detect(reader));
            reader.request = request;
            if reader.request.strong_count() > 0 {
                let _ = tx.send(job(caps, reader));
            }
        }));
        Reply {
            rx,
            _active: active,
        }
    }
}
fn receive<T>(rx: &Reply<T>) -> Option<Result<T, Unavailable>> {
    match rx.rx.try_recv() {
        Ok(result) => Some(result),
        Err(mpsc::TryRecvError::Empty) => None,
        Err(_) => Some(Err(Unavailable::Failed("optional reader stopped".into()))),
    }
}

#[derive(Default)]
pub(super) struct Blocking {
    pending: Option<Reply<Flags>>,
    flags: Flags,
    error: Option<String>,
    checked: HashSet<String>,
    veto: HashSet<String>,
}

impl Blocking {
    fn poll(&mut self) {
        if let Some(result) = self.pending.as_ref().and_then(receive) {
            self.pending = None;
            match result {
                Ok(flags) => self.flags = flags,
                Err(error) => self.error = Some(error.to_string()),
            }
        }
    }
}

impl App {
    pub(super) fn reset_eligibility(&mut self) {
        self.blocking = Blocking::default();
    }
    pub(super) fn invalidate_optional(&mut self) {
        self.reset_eligibility();
        for panel in self
            .panel
            .iter_mut()
            .chain(self.back.iter_mut().map(|b| &mut b.panel))
        {
            if panel.action.is_some() {
                panel.content =
                    Content::Message("Workspace refreshed. Press r to reload this view".into());
                panel.index = 0;
                panel.horizontal = 0;
            }
        }
    }
    pub(super) fn check_flags(&mut self) {
        let Some(reader) = &self.optional else { return };
        if !self.list_valid || self.loading_list || self.refresh_after_load {
            return;
        }
        let visible_ids = self.visible.iter().map(|&i| &self.issues[i].id);
        let linked = self
            .detail
            .as_ref()
            .filter(|_| self.screen == Screen::Issue)
            .map(|issue| &issue.id);
        if visible_ids
            .clone()
            .chain(linked)
            .all(|id| self.blocking.checked.contains(id))
        {
            return;
        }
        let mut ids: Vec<_> = visible_ids.cloned().collect();
        if let Some(id) = linked
            && !ids.contains(id)
        {
            ids.push(id.clone());
        }
        self.blocking = Blocking {
            veto: std::mem::take(&mut self.blocking.veto),
            checked: ids.iter().cloned().collect(),
            pending: Some(reader.submit(&reader.eligibility, move |caps, reader| {
                bd::readiness::flags(reader, caps, &ids)
            })),
            ..Default::default()
        };
    }
    pub fn blocked(&self, id: &str) -> Option<bool> {
        if self.blocking.veto.contains(id) {
            Some(true)
        } else {
            self.blocking.flags.get(id).copied()
        }
    }
    pub fn dependency_status(&self) -> String {
        let Some(issue) = self.work_issue() else {
            return String::new();
        };
        match self.blocked(&issue.id) {
            Some(true) => "Dependency blocked · y why".into(),
            Some(false) => "No blocking flag".into(),
            None if self.blocking.pending.is_some() || self.loading_list => {
                "Checking dependencies…".into()
            }
            None if self.blocking.error.is_some() => self.blocking.error.clone().unwrap(),
            None => "Readiness unknown · no flag or absent from legacy ready list".into(),
        }
    }
    pub fn launch_flag(&self) -> Result<bool, String> {
        if !self.list_valid
            || self.loading_list
            || self.loading_detail
            || self.error.is_some()
            || self.refresh_after_load
            || (self.screen == Screen::Issue && self.force_detail_refresh)
        {
            return Err("Issue data unavailable or refreshing. Retry after refresh".into());
        }
        if let Some(issue) = self.work_issue()
            && let Some(status) = self.status_vetoes.get(&issue.id)
            && issue.status != *status
        {
            WorkRequest::check_status(&issue.id, status)?;
        }
        self.work_issue()
            .and_then(|i| self.blocked(&i.id))
            .ok_or_else(|| self.dependency_status())
    }
    pub(super) fn poll_optional(&mut self) {
        self.blocking.poll();
        if let Some(panel) = &self.panel
            && let Content::Loading(rx) = &panel.content
            && let Some(mut result) = receive(rx)
        {
            // A whole-graph diagnostic can veto a stale negative flag.
            // It can never grant permission or clear a positive flag.
            if let Ok(Content::Why(why)) = &mut result {
                self.blocking.veto.extend(why.blocked_ids.drain(..));
            }
            if let Ok(Content::Tree(tree)) = &mut result {
                for (id, status) in tree.take_statuses() {
                    self.observe_status(&id, &status);
                }
            }
            self.panel.as_mut().expect("loading panel").content =
                result.unwrap_or_else(|e| Content::Message(e.to_string()));
        }
    }
}

pub enum Content {
    Filters {
        draft: Vec<String>,
        input: String,
        error: String,
    },
    Loading(Reply<Content>),
    Message(String),
    Why(Explanation),
    Tree(bd::tree::Tree),
    History(bd::history::History),
}
pub struct Panel {
    pub action: Option<(char, String)>,
    pub title: String,
    pub index: usize,
    pub content: Content,
    pub horizontal: u16,
}
impl Panel {
    pub fn rows(&self) -> Vec<String> {
        match &self.content {
            Content::Filters { draft, .. } => draft.clone(),
            Content::Loading(_) => vec!["Loading…".into()],
            Content::Message(msg) => msg.lines().map(String::from).collect(),
            Content::Why(why) => why.links.iter().map(|(_, label)| label.clone()).collect(),
            Content::Tree(tree) => tree.rows(),
            Content::History(history) => history.rows(),
        }
    }
    pub fn hint(&self) -> &'static str {
        match self.content {
            Content::Filters { .. } => "Enter add/apply · Del remove · x reset",
            Content::Why(_) => "Enter open",
            Content::Tree(_) => "← collapse  → expand  Enter open/jump",
            Content::History(_) => "Space base  Enter inspect  Backspace return",
            _ => "",
        }
    }
}
pub(super) struct Back {
    panel: Panel,
    pub(super) issue: Option<Issue>,
    relationship: usize,
    relationship_scroll: usize,
    scroll: u16,
}

impl App {
    pub fn edit_filters(&mut self) {
        let Some(reader) = &self.optional else { return };
        let content = match reader.caps.get().map(|caps| caps.require(Feature::Filters)) {
            None => Content::Message("Checking bd version. Retry shortly".into()),
            Some(Err(e)) => Content::Message(e.to_string()),
            Some(Ok(())) => return self.open_filter_editor(String::new()),
        };
        self.show_filter_panel(content);
    }

    pub(super) fn open_filter_editor(&mut self, error: String) {
        self.show_filter_panel(Content::Filters {
            draft: self.server_filters.clone(),
            input: String::new(),
            error,
        });
    }

    fn show_filter_panel(&mut self, content: Content) {
        self.panel = Some(Panel {
            action: None,
            title: "Filters · status=open or state=open · id=issue-id".into(),
            index: 0,
            horizontal: 0,
            content,
        });
    }
    pub fn inspect(&mut self, key: char) {
        let Some(id) = self.work_issue().map(|issue| issue.id.clone()) else {
            return;
        };
        self.inspect_id(key, id);
    }
    fn inspect_id(&mut self, key: char, id: String) {
        let Some(reader) = &self.optional else { return };
        let action = Some((key, id.clone()));
        let label = match key {
            'y' => "Why",
            't' => "Dependency tree",
            'h' => "History",
            _ => return,
        };
        let title = format!("{label} · {id}");
        let pending = reader.submit(&reader.jobs, move |caps, reader| match key {
            'y' => bd::readiness::explain(reader, caps, &id).map(Content::Why),
            't' => bd::dependency_tree(reader, caps, &id).map(Content::Tree),
            _ => bd::versions(reader, caps, &id).map(Content::History),
        });
        self.panel = Some(Panel {
            action,
            title,
            index: 0,
            content: Content::Loading(pending),
            horizontal: 0,
        });
    }
    pub fn panel_key(&mut self, key: KeyCode) {
        let Some(mut panel) = self.panel.take() else {
            return;
        };
        if let Content::Filters {
            draft,
            input,
            error,
        } = &mut panel.content
        {
            error.clear();
            match key {
                KeyCode::Esc => return,
                KeyCode::Enter if input.is_empty() => {
                    self.server_filters = std::mem::take(draft);
                    self.refresh();
                    return;
                }
                KeyCode::Enter => {
                    if !draft.contains(input) {
                        draft.push(input.clone());
                        if let Err(e) = bd::validate_filters(self.view, draft) {
                            draft.pop();
                            *error = e.to_string();
                        } else {
                            input.clear();
                            panel.index = draft.len() - 1;
                        }
                    } else {
                        input.clear();
                    }
                }
                KeyCode::Delete if !draft.is_empty() => {
                    draft.remove(panel.index);
                }
                KeyCode::Char('x') if input.is_empty() => draft.clear(),
                KeyCode::Char(c) => input.push(c),
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Down => panel.index += 1,
                KeyCode::Up => panel.index = panel.index.saturating_sub(1),
                _ => {}
            }
            panel.index = panel.index.min(draft.len().saturating_sub(1));
            self.panel = Some(panel);
            return;
        }
        if key == KeyCode::Char('r')
            && let Some((action, id)) = panel.action.take()
        {
            self.inspect_id(action, id);
            return;
        }
        let mut target = None;
        match key {
            KeyCode::Esc => return,
            KeyCode::Char('j') | KeyCode::Down => panel.index += 1,
            KeyCode::Char('k') | KeyCode::Up => panel.index = panel.index.saturating_sub(1),
            KeyCode::PageDown => panel.index += 10,
            KeyCode::PageUp => panel.index = panel.index.saturating_sub(10),
            KeyCode::Char('>') => panel.horizontal = panel.horizontal.saturating_add(12),
            KeyCode::Char('<') => panel.horizontal = panel.horizontal.saturating_sub(12),
            _ => match &mut panel.content {
                Content::Why(why) if key == KeyCode::Enter => {
                    target = why.links.get(panel.index).map(|(id, _)| id.clone())
                }
                Content::Tree(tree) => target = tree.key(&mut panel.index, key),
                Content::History(history) => {
                    history.key(&mut panel.index, key);
                }
                _ => {}
            },
        }
        panel.index = panel.index.min(panel.rows().len().saturating_sub(1));
        if let Some(id) = target.filter(|id| {
            !id.is_empty() && !id.starts_with('-') && !id.contains(char::is_whitespace)
        }) {
            self.back.push(Back {
                panel,
                issue: if self.screen == Screen::Issue {
                    self.detail.as_ref().map(|issue| {
                        if self.force_detail_refresh {
                            Self::identity_preview(&issue.id)
                        } else {
                            issue.clone()
                        }
                    })
                } else {
                    None
                },
                relationship: self.relationship_index,
                relationship_scroll: self.relationship_scroll,
                scroll: self.issue_scroll,
            });
            let issue = self
                .issues
                .iter()
                .find(|i| i.id == id)
                .cloned()
                .unwrap_or_else(|| Self::identity_preview(&id));
            self.open_issue(issue);
        } else {
            self.panel = Some(panel);
        }
    }
    pub(super) fn restore_panel(&mut self) -> bool {
        let Some(back) = self.back.pop() else {
            return false;
        };
        if let Some(issue) = back.issue {
            self.open_issue(issue);
            self.relationship_index = back
                .relationship
                .min(self.relationships().len().saturating_sub(1));
            self.relationship_scroll = back.relationship_scroll;
            self.issue_scroll = back.scroll;
            self.ensure_selected_relationship_visible();
        } else {
            self.return_to_browser();
        }
        self.panel = Some(back.panel);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{test_app, wait_until};
    fn pending<T>() -> (Sender<Result<T, Unavailable>>, Reply<T>) {
        let (tx, rx) = mpsc::channel();
        (
            tx,
            Reply {
                rx,
                _active: Arc::new(()),
            },
        )
    }
    fn loaded() -> App {
        let mut app = test_app(Duration::ZERO, false).app;
        wait_until(&mut app, |a| a.list_valid);
        app
    }
    #[test]
    fn captured_open_dependency_blocked_issue_cannot_launch_from_list_or_detail() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/bd-1.4.0-json-unset.json"
        ))
        .unwrap();
        let rows = |name: &str| -> Vec<Issue> {
            let capture = fixture["captures"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == name)
                .unwrap();
            serde_json::from_str(capture["stdout"].as_str().unwrap()).unwrap()
        };
        let mut app = loaded();
        app.issues = rows("active-priority");
        app.rebuild_visible_preserving(Some("compat-blocked".into()));
        assert!(
            !rows("ready-priority")
                .iter()
                .any(|i| i.id == "compat-blocked")
        );
        app.blocking.flags.insert("compat-blocked".into(), true);
        for screen in [Screen::Browser, Screen::Issue] {
            app.screen = screen;
            if screen == Screen::Issue {
                app.detail = rows("show").pop();
            }
            let issue = app.work_issue().unwrap();
            assert_eq!(issue.id, "compat-blocked");
            assert_eq!(issue.status, "open");
            let error =
                WorkRequest::for_issue(issue, "/repo".into(), app.launch_flag()).unwrap_err();
            assert!(error.contains("dependency blocked"));
        }
    }

    #[test]
    fn following_dirty_relationship_then_canceling_cannot_write_a_veto() {
        let mut app = loaded();
        let (send, responses) = mpsc::channel();
        let _worker_replies = std::mem::replace(&mut app.loader.responses, responses);
        for c in "open".chars() {
            app.push_filter(c);
        }
        app.open_selected_issue();
        let mut stale = app.issues[0].clone();
        stale.dependencies.push(RelatedIssue {
            id: "btui-2".into(),
            title: "Stale title".into(),
            status: "blocked".into(),
            priority: 1,
            issue_type: "task".into(),
            dependency_type: "blocks".into(),
        });
        app.event_monitor = Some(EventMonitor::fixture());
        for (i, id) in ["other-a", "other-b"].into_iter().enumerate() {
            app.event_monitor
                .as_ref()
                .unwrap()
                .feed_update(i as u64 + 1, id);
        }
        send.send(LoadResponse::Detail {
            generation: app.detail_generation,
            id: stale.id.clone(),
            result: Box::new(Ok(stale)),
        })
        .unwrap();
        app.poll();
        assert!(app.force_detail_refresh);
        assert!(app.loading_list);
        assert_eq!(app.relationships()[0].1.status, "blocked");
        app.open_selected_relationship();
        assert!(app.loading_detail);
        assert_eq!(app.work_issue().unwrap().id, "btui-2");
        assert_eq!(app.work_issue().unwrap().status, "unknown");
        assert!(app.launch_flag().is_err());
        app.close_issue();
        assert_eq!(app.visible, [0, 1]);
        send.send(LoadResponse::List {
            generation: app.generation,
            result: Ok(app.issues.clone()),
        })
        .unwrap();
        app.poll();
        app.select_next();
        app.blocking.flags.insert("btui-2".into(), false);
        assert_eq!(app.launch_flag(), Ok(false));
        assert!(
            WorkRequest::for_issue(app.work_issue().unwrap(), "/repo".into(), app.launch_flag())
                .is_ok()
        );
    }

    #[test]
    fn late_prefetch_cannot_reinstate_direct_or_linked_veto_after_show() {
        let mut app = loaded();
        let (send, responses) = mpsc::channel();
        let _worker_replies = std::mem::replace(&mut app.loader.responses, responses);
        let deliver = |app: &mut App, issue: Issue| {
            send.send(LoadResponse::Detail {
                generation: app.detail_generation,
                id: issue.id.clone(),
                result: Box::new(Ok(issue)),
            })
            .unwrap();
            app.poll();
        };
        let mut parent = app.issues[0].clone();
        let child = app.issues[1].clone();
        parent.dependencies.push(RelatedIssue {
            id: child.id.clone(),
            title: child.title.clone(),
            status: "open".into(),
            priority: 1,
            issue_type: "task".into(),
            dependency_type: "blocks".into(),
        });
        app.open_selected_issue();
        deliver(&mut app, parent.clone());
        let generation = app.prefetch_generation;
        app.open_selected_relationship();
        deliver(&mut app, child.clone());
        let mut stale = child.clone();
        stale.status = "blocked".into();
        parent.id = "other".into();
        parent.dependencies[0].status = "deferred".into();
        app.blocking.flags.insert(child.id.clone(), false);
        for issue in [stale, parent] {
            send.send(LoadResponse::Prefetch {
                generation,
                id: issue.id.clone(),
                result: Box::new(Ok(issue)),
            })
            .unwrap();
            app.poll();
            assert_eq!(app.launch_flag(), Ok(false));
            assert_eq!(app.detail_cache[&child.id].status, "open");
            assert!(!app.detail_cache.contains_key("other"));
        }
    }

    #[test]
    fn diagnostic_opened_after_selective_list_cannot_restore_obsolete_status() {
        let mut h = test_app(Duration::ZERO, false);
        let app = &mut h.app;
        wait_until(app, |a| a.list_valid);
        h.issues.lock().unwrap()[0].status = "blocked".into();
        app.open_selected_issue();
        wait_until(app, |a| a.detail_cache.contains_key("btui-2"));
        assert_eq!(app.detail.as_ref().unwrap().status, "blocked");
        let (send, responses) = mpsc::channel();
        let _worker_replies = std::mem::replace(&mut app.loader.responses, responses);
        app.apply_invalidation(Some("other"));
        let mut rows = app.issues.clone();
        rows[0].status = "open".into();
        send.send(LoadResponse::List {
            generation: app.generation,
            result: Ok(rows),
        })
        .unwrap();
        app.poll();
        assert!(app.loading_detail);
        for c in "open".chars() {
            app.push_filter(c);
        }
        let tree =
            bd::tree::parse(br#"[{"id":"btui-1"},{"id":"btui-2","depth":1}]"#, "btui-1").unwrap();
        app.panel = Some(Panel {
            action: Some(('t', "btui-1".into())),
            title: "Tree".into(),
            index: 0,
            horizontal: 0,
            content: Content::Tree(tree),
        });
        app.panel_key(KeyCode::Down);
        app.panel_key(KeyCode::Enter);
        assert_eq!(app.work_issue().unwrap().id, "btui-2");
        app.close_issue();
        assert!(app.loading_detail);
        app.panel_key(KeyCode::Esc);
        app.close_issue();
        assert_eq!(app.screen, Screen::Browser);
        assert_eq!(app.issues[0].status, "open");
        assert_eq!(app.visible, [0, 1]);
        // Only a clean show or full reconciliation may clear the launch veto.
        assert_eq!(app.status_vetoes["btui-1"], "blocked");
    }

    #[test]
    fn diagnostic_return_preserves_new_list_status_during_failed_or_superseded_show() {
        for failed in [true, false] {
            let mut h = test_app(Duration::ZERO, false);
            let app = &mut h.app;
            wait_until(app, |a| a.list_valid);
            h.issues.lock().unwrap()[0].status = "blocked".into();
            app.open_selected_issue();
            wait_until(app, |a| a.detail_cache.contains_key("btui-2"));
            let tree = bd::tree::parse(br#"[{"id":"btui-1"},{"id":"btui-2","depth":1}]"#, "btui-1")
                .unwrap();
            app.panel = Some(Panel {
                action: Some(('t', "btui-1".into())),
                title: "Tree".into(),
                index: 0,
                horizontal: 0,
                content: Content::Tree(tree),
            });
            app.panel_key(KeyCode::Down);
            app.panel_key(KeyCode::Enter);
            assert_eq!(app.work_issue().unwrap().id, "btui-2");
            h.issues.lock().unwrap()[0].status = "open".into();
            app.refresh();
            wait_until(app, |a| a.list_valid && !a.loading_detail);
            for c in "open".chars() {
                app.push_filter(c);
            }
            let (send, responses) = mpsc::channel();
            let _worker_replies = std::mem::replace(&mut app.loader.responses, responses);
            app.detail_cache.remove("btui-1");
            app.close_issue();
            assert!(app.loading_detail);
            assert_eq!(app.work_issue().unwrap().status, "open");
            assert_eq!(app.visible, [0, 1]);
            app.panel_key(KeyCode::Esc);
            let reply = LoadResponse::Detail {
                generation: app.detail_generation,
                id: "btui-1".into(),
                result: Box::new(Err("late failure".into())),
            };
            if !failed {
                app.close_issue();
            }
            send.send(reply).unwrap();
            app.poll();
            if failed {
                assert_eq!(app.read_error(), Some("late failure"));
                app.close_issue();
            }
            assert_eq!(app.screen, Screen::Browser);
            assert_eq!(app.visible, [0, 1]);
            assert_eq!(app.issues[0].status, "open");
            assert!(!app.status_vetoes.contains_key("btui-1"));
        }
    }

    #[test]
    fn retained_parent_cannot_restore_an_old_veto_after_child_confirmation() {
        let mut h = test_app(Duration::ZERO, false);
        let app = &mut h.app;
        wait_until(app, |a| a.list_valid);
        h.issues.lock().unwrap()[1].status = "blocked".into();
        app.open_selected_issue();
        wait_until(app, |a| a.detail_cache.contains_key("btui-2"));
        assert_eq!(app.relationships()[0].1.status, "blocked");
        app.close_issue();
        h.issues.lock().unwrap()[1].status = "open".into();
        app.event_monitor = Some(EventMonitor::fixture());
        app.event_monitor.as_ref().unwrap().feed_update(1, "other");
        app.poll();
        wait_until(app, |a| a.list_valid);
        assert_eq!(app.detail_cache["btui-1"].dependencies[0].status, "open");
        app.select_next();
        app.open_selected_issue();
        assert!(app.loading_detail);
        wait_until(app, |a| !a.loading_detail);
        app.close_issue();
        for c in "open".chars() {
            app.push_filter(c);
        }
        app.select_previous();
        app.open_selected_issue();
        assert!(!app.loading_detail);
        assert_eq!(app.relationships()[0].1.status, "open");
        app.open_selected_relationship();
        assert_eq!(app.work_issue().unwrap().id, "btui-2");
        app.close_issue();
        assert_eq!(app.visible, [0, 1]);
        app.select_next();
        app.blocking.flags.insert("btui-2".into(), false);
        let issue = app.work_issue().unwrap();
        assert_eq!(issue.id, "btui-2");
        assert_eq!(issue.status, "open");
        assert!(WorkRequest::for_issue(issue, "/repo".into(), app.launch_flag()).is_ok());
    }

    #[test]
    fn selective_list_replaces_cached_veto_even_with_equal_timestamps() {
        for status in ["open", "deferred"] {
            let mut h = test_app(Duration::ZERO, false);
            let app = &mut h.app;
            wait_until(app, |a| a.list_valid);
            h.issues.lock().unwrap()[0].status = "blocked".into();
            app.open_selected_issue();
            wait_until(app, |a| !a.loading_detail);
            app.close_issue();
            assert_eq!(app.detail_cache["btui-1"].status, "blocked");
            h.issues.lock().unwrap()[0].status = status.into();
            app.event_monitor = Some(EventMonitor::fixture());
            app.event_monitor.as_ref().unwrap().feed_update(1, "other");
            app.poll();
            wait_until(app, |a| a.list_valid);
            assert!(!app.detail_cache.contains_key("btui-1"));
            for c in status.chars() {
                app.push_filter(c);
            }
            app.blocking.flags.insert("btui-1".into(), false);
            assert_eq!(app.work_issue().unwrap().id, "btui-1");
            app.open_selected_issue();
            assert!(app.loading_detail);
            assert!(app.launch_flag().is_err());
            assert_eq!(app.issues[0].status, status);
            assert_eq!(app.visible[0], 0);
            wait_until(app, |a| !a.loading_detail);
            app.close_issue();
            let issue = app.work_issue().unwrap();
            assert_eq!(issue.status, status);
            assert_eq!(
                WorkRequest::for_issue(issue, "/repo".into(), app.launch_flag()).is_ok(),
                status == "open"
            );
        }
    }

    #[test]
    fn idle_reconciliation_preserves_comparison_and_nested_tree_until_change() {
        let mut h = test_app(Duration::ZERO, false);
        let app = &mut h.app;
        wait_until(app, |a| a.revision.is_some());
        let tree = bd::tree::parse(
            br#"[{"id":"btui-1"},{"id":"btui-2","depth":1},{"id":"leaf","depth":2}]"#,
            "btui-1",
        )
        .unwrap();
        app.panel = Some(Panel {
            action: Some(('t', "btui-1".into())),
            title: "Tree".into(),
            index: 0,
            horizontal: 0,
            content: Content::Tree(tree),
        });
        app.panel_key(KeyCode::Down);
        app.panel_key(KeyCode::Left);
        app.panel_key(KeyCode::Char('>'));
        let tree_rows = app.panel.as_ref().unwrap().rows();
        assert_eq!(tree_rows.len(), 2);
        app.panel_key(KeyCode::Enter);
        wait_until(app, |a| !a.loading_detail);
        let version = |n| {
            serde_json::json!({
                "issue_id":"btui-2", "local_revision":n, "epoch":1, "change_actor":"test",
                "change_at":"now", "change_message":format!("edit {n}"), "attribution_status":"claimed",
                "removed_reason":"", "removed_restriction":"", "state_bytes":42
            })
        };
        let data = serde_json::json!({"recording":true,"versions":[version(2),version(1)]});
        let history = bd::history::parse(data.to_string().as_bytes(), "btui-2").unwrap();
        app.panel = Some(Panel {
            action: Some(('h', "btui-2".into())),
            title: "History".into(),
            index: 0,
            horizontal: 0,
            content: Content::History(history),
        });
        app.panel_key(KeyCode::Char(' '));
        app.panel_key(KeyCode::Down);
        app.panel_key(KeyCode::Enter);
        let comparison = app.panel.as_ref().unwrap().rows();
        assert!(comparison.iter().any(|r| r.contains("compared with rev 2")));
        app.blocking.flags.insert("btui-2".into(), false);
        app.tick(app.next_reconciliation);
        assert!(app.loading_list);
        wait_until(app, |a| {
            a.list_valid && !a.loading_detail && !a.checking_revision
        });
        assert!(app.launch_flag().is_err());
        assert_eq!(app.panel.as_ref().unwrap().rows(), comparison);
        app.panel_key(KeyCode::Esc);
        app.close_issue();
        let tree = app.panel.as_ref().unwrap();
        assert_eq!((tree.index, tree.horizontal), (1, 12));
        assert_eq!(tree.rows(), tree_rows);
        h.issues.lock().unwrap()[0].title.push('!');
        app.tick(app.next_reconciliation);
        wait_until(app, |a| a.list_valid);
        assert!(app.panel.as_ref().unwrap().rows()[0].contains("reload"));
    }

    #[test]
    fn cached_relationship_status_guards_browser_launch() {
        for status in ["closed", "deferred", "blocked"] {
            let mut h = test_app(Duration::ZERO, false);
            let app = &mut h.app;
            wait_until(app, |a| a.list_valid);
            h.issues.lock().unwrap()[1].status = status.into();
            app.open_selected_issue();
            wait_until(app, |a| a.detail_cache.contains_key("btui-2"));
            assert_eq!(app.issues[1].status, "open");
            app.open_selected_relationship();
            assert!(!app.loading_detail);
            app.close_issue();
            app.select_next();
            app.blocking.flags.insert("btui-2".into(), false);
            assert_eq!(app.launch_flag(), Ok(false));
            let issue = app.work_issue().unwrap();
            assert_eq!(issue.id, "btui-2");
            let error =
                WorkRequest::for_issue(issue, "/repo".into(), app.launch_flag()).unwrap_err();
            assert!(error.contains(status), "{error}");
        }
    }

    #[test]
    fn prefetch_veto_guards_direct_return_without_following_relationship() {
        for status in ["deferred", "blocked", "closed"] {
            let mut h = test_app(Duration::from_millis(30), false);
            let app = &mut h.app;
            wait_until(app, |a| a.list_valid);
            app.open_selected_issue();
            wait_until(app, |a| !a.loading_detail);
            assert_eq!(app.detail.as_ref().unwrap().dependencies[0].status, "open");
            h.issues.lock().unwrap()[1].status = status.into();
            wait_until(app, |a| a.detail_cache.contains_key("btui-2"));
            app.close_issue();
            app.select_next();
            app.blocking.flags.insert("btui-2".into(), false);
            let issue = app.work_issue().unwrap();
            assert_eq!(issue.status, "open");
            assert_eq!(app.blocked(&issue.id), Some(false));
            assert!(
                WorkRequest::for_issue(issue, "/repo".into(), app.launch_flag())
                    .unwrap_err()
                    .contains(status)
            );
            h.issues.lock().unwrap()[1].status = "open".into();
            app.refresh();
            wait_until(app, |a| a.list_valid);
            app.blocking.flags.insert("btui-2".into(), false);
            assert_eq!(app.launch_flag(), Ok(false));
        }
    }

    #[test]
    fn tree_response_veto_survives_navigation_inside_and_outside_list() {
        for listed in [true, false] {
            for status in ["blocked", "deferred", "closed"] {
                let mut h = test_app(Duration::ZERO, false);
                let app = &mut h.app;
                wait_until(app, |a| a.list_valid);
                app.open_selected_issue();
                wait_until(app, |a| a.detail_cache.contains_key("btui-2"));
                assert_eq!(app.detail_cache["btui-2"].status, "open");
                if !listed {
                    app.issues.truncate(1);
                    app.rebuild_visible();
                }
                h.issues.lock().unwrap()[1].status = status.into();
                app.blocking.flags.insert("btui-2".into(), false);
                let (tx, rx) = pending();
                app.panel = Some(Panel {
                    action: Some(('t', "btui-1".into())),
                    content: Content::Loading(rx),
                    title: "Tree".into(),
                    index: 0,
                    horizontal: 0,
                });
                let json =
                    serde_json::json!([{"id":"btui-1"},{"id":"btui-2","status":status,"depth":1}]);
                let tree = bd::tree::parse(json.to_string().as_bytes(), "btui-1").unwrap();
                tx.send(Ok(Content::Tree(tree))).ok().unwrap();
                app.poll();
                app.panel_key(KeyCode::Down);
                app.panel_key(KeyCode::Enter);
                assert!(app.loading_detail);
                assert_eq!(app.work_issue().unwrap().status, status);
                wait_until(app, |a| !a.loading_detail);
                let issue = app.work_issue().unwrap();
                assert_eq!(issue.id, "btui-2");
                assert_eq!(app.blocked(&issue.id), Some(false));
                assert!(
                    WorkRequest::for_issue(issue, "/repo".into(), app.launch_flag())
                        .unwrap_err()
                        .contains(status)
                );
            }
        }
    }

    #[test]
    fn fresh_relationship_veto_overrides_cached_open_even_outside_list() {
        for visible in [true, false] {
            for status in ["deferred", "blocked", "closed"] {
                let mut h = test_app(Duration::ZERO, false);
                let app = &mut h.app;
                wait_until(app, |a| a.list_valid);
                app.open_selected_issue();
                wait_until(app, |a| a.detail_cache.contains_key("btui-2"));
                if !visible {
                    app.issues.truncate(1);
                    app.rebuild_visible();
                }
                h.issues.lock().unwrap()[1].status = status.into();
                app.reload_issue();
                wait_until(app, |a| !a.loading_detail);
                assert_eq!(app.detail_cache["btui-2"].status, "open");
                app.blocking.flags.insert("btui-2".into(), false);
                app.open_selected_relationship();
                assert!(app.loading_detail);
                assert_eq!(app.work_issue().unwrap().status, status);
                if visible {
                    assert_eq!(app.issues[1].status, status);
                }
                wait_until(app, |a| !a.loading_detail);
                assert_eq!(app.launch_flag(), Ok(false));
                let error = WorkRequest::for_issue(
                    app.work_issue().unwrap(),
                    "/repo".into(),
                    app.launch_flag(),
                )
                .unwrap_err();
                assert!(error.contains(status), "{error}");
            }
        }
    }

    #[test]
    fn dropped_filtered_row_requires_new_show_before_linked_launch() {
        let mut h = test_app(Duration::ZERO, false);
        let app = &mut h.app;
        app.server_filters = vec!["status=open".into()];
        app.refresh();
        wait_until(app, |a| a.list_valid);
        app.open_selected_issue();
        wait_until(app, |a| a.detail_cache.contains_key("btui-2"));
        assert_eq!(app.detail_cache["btui-2"].status, "open");
        h.issues.lock().unwrap()[1].status = "blocked".into();
        app.event_monitor = Some(EventMonitor::fixture());
        app.event_monitor.as_ref().unwrap().feed_update(1, "other");
        app.poll();
        wait_until(app, |a| a.list_valid);
        assert_eq!(app.issues.len(), 1);
        assert_eq!(app.detail.as_ref().unwrap().dependencies[0].status, "open");
        app.open_selected_relationship();
        app.blocking.flags.insert("btui-2".into(), false);
        assert!(app.loading_detail);
        assert!(app.launch_flag().is_err());
        wait_until(app, |a| !a.loading_detail);
        let issue = app.work_issue().unwrap();
        assert_eq!(issue.id, "btui-2");
        assert!(
            WorkRequest::for_issue(issue, "/repo".into(), app.launch_flag())
                .unwrap_err()
                .contains("is blocked")
        );
    }

    #[test]
    fn failed_show_does_not_disable_an_unrelated_cached_launch() {
        struct FailSecond(Vec<Issue>);
        impl crate::bd::IssueSource for FailSecond {
            fn list(&self, _: ListOptions) -> anyhow::Result<Vec<Issue>> {
                Ok(self.0.clone())
            }
            fn show(&self, id: &str) -> anyhow::Result<Issue> {
                anyhow::ensure!(id == "btui-1", "second show failed");
                Ok(self.0[0].clone())
            }
            fn revision(&self) -> anyhow::Result<String> {
                Ok("stable".into())
            }
        }
        let mut app = App::with_source(Box::new(FailSecond(loaded().issues)));
        wait_until(&mut app, |a| a.list_valid);
        app.open_selected_issue();
        wait_until(&mut app, |a| !a.loading_detail);
        app.close_issue();
        app.select_next();
        app.open_selected_issue();
        wait_until(&mut app, |a| !a.loading_detail);
        assert_eq!(app.read_error(), Some("second show failed"));
        app.close_issue();
        app.select_previous();
        app.open_selected_issue();
        assert!(!app.loading_detail);
        app.blocking.flags.insert("btui-1".into(), false);
        WorkRequest::for_issue(app.work_issue().unwrap(), "/repo".into(), app.launch_flag())
            .unwrap();
    }

    #[test]
    fn unchanged_timestamp_cannot_hide_new_list_veto_from_open_detail() {
        let mut h = test_app(Duration::ZERO, false);
        let app = &mut h.app;
        wait_until(app, |a| a.list_valid);
        app.open_selected_issue();
        wait_until(app, |a| !a.loading_detail);
        h.issues.lock().unwrap()[0].status = "blocked".into();
        app.apply_invalidation(Some("unrelated"));
        wait_until(app, |a| a.list_valid && !a.loading_detail);
        app.blocking.flags.insert("btui-1".into(), false);
        assert_eq!(app.launch_flag(), Ok(false));
        let issue = app.work_issue().unwrap();
        assert_eq!(issue.updated_at, "v1");
        assert!(
            WorkRequest::for_issue(issue, "/repo".into(), app.launch_flag())
                .unwrap_err()
                .contains("is blocked")
        );
    }

    #[test]
    fn incompatible_view_reopens_editor_without_work_retry() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = loaded();
        app.server_filters = vec!["id=btui-1".into()];
        app.blocking.flags.insert("btui-1".into(), false);
        assert_eq!(app.launch_flag(), Ok(false));
        app.set_view(ListView::Ready);
        assert_eq!(app.view, ListView::Active);
        assert!(app.work_error().is_none());
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app, None))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(screen.contains("Remove ID filters before using Ready"));
        assert!(!screen.contains("w retry"));
        app.panel_key(KeyCode::Char('x'));
        app.panel_key(KeyCode::Enter);
        wait_until(&mut app, |a| !a.loading_list);
        assert!(app.server_filters.is_empty());
        app.set_view(ListView::Ready);
        assert_eq!(app.view, ListView::Ready);
    }

    #[test]
    fn failed_filter_preserves_last_good_header_and_error_across_detail() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = loaded();
        app.applied_filters = vec!["id=btui-1".into(), "id=btui-2".into()];
        app.updates = crate::update::UpdateChecker::with_state(
            crate::update::UpdateState::Available(crate::update::ReleaseNotice {
                installed: "0.4.4".into(),
                available: "0.5.0".into(),
                url: "https://example.invalid".into(),
            }),
        );
        app.panel = Some(Panel {
            action: None,
            content: Content::Filters {
                draft: vec![],
                input: "status=closed".into(),
                error: String::new(),
            },
            title: "Filters".into(),
            index: 0,
            horizontal: 0,
        });
        app.panel_key(KeyCode::Enter);
        app.panel_key(KeyCode::Enter);
        wait_until(&mut app, |a| !a.loading_list);
        assert_eq!(app.server_filters, ["status=closed"]);
        assert_eq!(app.applied_filters, ["id=btui-1", "id=btui-2"]);
        app.open_selected_issue();
        wait_until(&mut app, |a| !a.loading_detail);
        app.close_issue();
        assert!(app.launch_flag().is_err());
        let mut terminal = Terminal::new(TestBackend::new(140, 42)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app, None))
            .unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(screen.contains("filters unsupported"));
        assert!(screen.contains("id=btui-1 id=btui-2"));
        assert!(screen.contains("u · btui 0.5.0 available"));
        assert!(screen.contains("2/2 issues · active"));
        assert!(!screen.contains("status=closed"));
        app.applied_filters
            .extend((3..50).map(|id| format!("id=btui-{id}")));
        for width in [28, 48, 80] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app, None))
                .unwrap();
            let header = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .skip(width as usize)
                .take(width as usize)
                .map(|c| c.symbol())
                .collect::<String>();
            assert!(header.contains("id=btui-1"), "{header}");
            assert!(
                header.contains(if width < 36 {
                    "u · update"
                } else {
                    "u · btui 0.5.0 available"
                }),
                "{header}"
            );
        }
        app.server_filters.clear();
        app.refresh();
        wait_until(&mut app, |a| a.list_valid);
        assert!(app.read_error().is_none());
    }

    #[test]
    fn late_or_missing_flags_cannot_allow_launch() {
        let mut app = loaded();
        let (tx, rx) = pending();
        app.blocking.pending = Some(rx);
        app.select_next();
        assert_eq!(app.work_issue().unwrap().id, "btui-2");
        assert!(app.launch_flag().is_err());
        app.refresh();
        assert!(
            tx.send(Ok(Flags::from([("btui-2".into(), false)])))
                .is_err()
        );
        wait_until(&mut app, |a| a.list_valid);
        assert!(app.launch_flag().is_err());
        let (tx, rx) = pending();
        app.blocking.pending = Some(rx);
        tx.send(Ok(Flags::from([("btui-1".into(), false)])))
            .unwrap();
        app.poll();
        assert!(app.launch_flag().is_err());
        app.select_previous();
        assert_eq!(app.launch_flag(), Ok(false));
        app.external_change();
        assert!(app.launch_flag().is_err());
    }
    #[test]
    fn why_vetoes_other_ids_on_follow_and_browser_return() {
        let mut app = loaded();
        app.blocking.flags.insert("btui-2".into(), false);
        app.blocking.checked.insert("btui-2".into());
        let (tx, rx) = pending();
        app.panel = Some(Panel {
            action: Some(('y', "btui-1".into())),
            content: Content::Loading(rx),
            title: "Why".into(),
            index: 0,
            horizontal: 0,
        });
        let report = br#"{"ready":[{"id":"btui-1","open_dependencies":["btui-2"]}],"blocked":[{"id":"btui-2"}]}"#;
        let why = bd::readiness::parse_explanation(report, "btui-1", true).unwrap();
        tx.send(Ok(Content::Why(why))).ok().unwrap();
        app.poll();
        assert!(app.launch_flag().is_err(), "Why cannot grant work");
        app.panel_key(KeyCode::Enter);
        wait_until(&mut app, |a| !a.loading_detail);
        for browser in [false, true] {
            if browser {
                app.close_issue();
                app.panel_key(KeyCode::Esc);
                app.select_next();
            }
            let issue = app.work_issue().unwrap();
            assert_eq!(issue.id, "btui-2");
            assert_eq!(issue.status, "open");
            assert_eq!(app.launch_flag(), Ok(true));
            assert!(
                WorkRequest::for_issue(issue, "/repo".into(), app.launch_flag())
                    .unwrap_err()
                    .contains("dependency blocked")
            );
        }
    }

    #[test]
    fn why_vetoes_a_negative_flag_even_if_the_batch_finishes_later() {
        let mut app = loaded();
        let (tx, rx) = pending();
        app.panel = Some(Panel {
            action: Some(('y', "btui-1".into())),
            content: Content::Loading(rx),
            title: "Why".into(),
            index: 0,
            horizontal: 0,
        });
        tx.send(Ok(Content::Why(Explanation {
            blocked_ids: vec!["btui-1".into()],
            summary: "Blocked".into(),
            links: vec![],
        })))
        .ok()
        .unwrap();
        app.poll();
        app.blocking.flags.insert("btui-1".into(), false);
        assert_eq!(app.launch_flag(), Ok(true));
        app.external_change();
        assert!(matches!(app.panel.unwrap().content, Content::Message(_)));
    }
    #[test]
    fn refresh_preserves_filter_draft_and_discards_late_explanation() {
        let mut app = loaded();
        let (tx, rx) = pending();
        app.panel = Some(Panel {
            action: Some(('y', "btui-1".into())),
            content: Content::Loading(rx),
            title: "Why".into(),
            index: 0,
            horizontal: 0,
        });
        app.refresh();
        assert!(tx.send(Ok(Content::Message("obsolete".into()))).is_err());
        app.panel = Some(Panel {
            action: None,
            content: Content::Filters {
                draft: vec!["id=a".into()],
                input: "id=b".into(),
                error: String::new(),
            },
            title: "Filters".into(),
            index: 0,
            horizontal: 0,
        });
        app.external_change();
        assert!(
            matches!(app.panel.unwrap().content,Content::Filters{draft,input,..} if draft==["id=a"]&&input=="id=b")
        );
    }
}
