//! Keep navigation across visits. Issue data and reply channels belong to one App.
use super::*;
use crate::bd::{
    optional::Reader,
    registry::{self, Entry, Inventory, Location},
};

#[derive(Default)]
pub(super) struct Bookmark {
    pub selected: Option<String>,
    pub filter: String,
    pub server_filters: Vec<String>,
    pub options: ListOptions,
}

impl App {
    fn bookmark(&self) -> Bookmark {
        Bookmark {
            selected: self
                .selected_issue()
                .map(|i| i.id.clone())
                .or_else(|| self.resume_selection.clone()),
            filter: self.filter.clone(),
            server_filters: self.server_filters.clone(),
            options: ListOptions {
                view: self.view,
                sort: self.sort,
            },
        }
    }
}

pub struct Picker {
    pub rows: Vec<Entry>,
    pub selected: usize,
    pub error: Option<String>,
    pending: Option<Receiver<Result<Inventory, String>>>,
    _owner: Arc<()>,
}

impl Picker {
    fn start(cwd: &std::path::Path) -> Self {
        let owner = Arc::new(());
        let reader = Reader {
            route: Route::Vega(cwd.to_owned()),
            owner: Arc::downgrade(&owner),
            request: Arc::downgrade(&owner),
        };
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("btui-registry".into())
            .spawn(move || {
                let _ = tx.send(registry::load(reader).map_err(|e| format!("{e:#}")));
            })
            .expect("start registry reader");
        Self {
            rows: vec![],
            selected: 0,
            error: None,
            pending: Some(rx),
            _owner: owner,
        }
    }

    pub fn loading(&self) -> bool {
        self.pending.is_some()
    }

    pub fn step(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.rows.len().saturating_sub(1));
    }

    fn poll(&mut self, active: Option<&Location>) -> Option<usize> {
        let reply = match self.pending.as_ref()?.try_recv() {
            Ok(reply) => reply,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(_) => Err("Registry reader stopped".into()),
        };
        self.pending = None;
        match reply {
            Ok(inventory) => {
                self.rows = inventory.entries;
                if let Some(location) = active {
                    self.selected = self
                        .rows
                        .iter()
                        .position(|e| e.location == *location)
                        .unwrap_or(0);
                } else {
                    return inventory.current;
                }
            }
            Err(error) => self.error = Some(error),
        }
        None
    }
}

pub struct Browser {
    pub app: Option<App>,
    pub picker: Option<Picker>,
    startup: Route,
    saved: HashMap<Location, Bookmark>,
}

impl Browser {
    pub fn new(startup: Route) -> Self {
        let mut browser = Self {
            app: None,
            picker: None,
            startup,
            saved: HashMap::new(),
        };
        match browser.startup {
            Route::Direct => browser.app = Some(App::load(Route::Direct, Bookmark::default())),
            Route::Vega(_) => browser.open_picker(),
        }
        browser
    }

    pub fn open_picker(&mut self) {
        if let Route::Vega(cwd) = &self.startup {
            self.picker = Some(Picker::start(cwd));
        }
    }

    pub fn poll(&mut self) {
        if let Some(picker) = &mut self.picker {
            let active = self.app.as_ref().and_then(|app| app.project.as_ref());
            if let Some(index) = picker.poll(active) {
                self.choose(index);
            }
        }
        if let Some(app) = &mut self.app {
            app.poll();
            app.tick(Instant::now());
        }
    }

    pub fn choose(&mut self, index: usize) {
        let Some(entry) = self
            .picker
            .as_ref()
            .and_then(|picker| picker.rows.get(index))
        else {
            return;
        };
        let location = entry.location.clone();
        self.picker = None;
        self.switch(location, App::load);
    }

    fn switch(&mut self, location: Location, load: impl FnOnce(Route, Bookmark) -> App) {
        if let Some(old) = self.app.take()
            && let Some(key) = &old.project
        {
            self.saved.insert(key.clone(), old.bookmark());
        }
        // The old App and all its receivers have been dropped before starting
        // new workers. Even identical IDs and generations cannot cross visits.
        let bookmark = self.saved.remove(&location).unwrap_or_default();
        let mut app = load(Route::Vega(location.checkout.clone()), bookmark);
        app.project = Some(location);
        self.app = Some(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::LoadResponse;
    use serde_json::json;

    struct Source(String);
    impl IssueSource for Source {
        fn list(&self, _: ListOptions) -> anyhow::Result<Vec<Issue>> {
            if self.0 == "denied" {
                anyhow::bail!("no access")
            }
            ["same-1", "same-2"]
                .into_iter()
                .map(|id| self.show(id))
                .collect()
        }
        fn show(&self, id: &str) -> anyhow::Result<Issue> {
            Ok(serde_json::from_value(json!({
                "id":id, "title":self.0, "status":"open", "priority":1, "issue_type":"task"
            }))?)
        }
        fn revision(&self) -> anyhow::Result<String> {
            Ok("v1".into())
        }
    }

    fn visit<'a>(browser: &'a mut Browser, name: &str, path: &str) -> &'a mut App {
        let location = Location {
            project: name.into(),
            checkout: path.into(),
        };
        browser.switch(location, |route, bookmark| {
            assert_eq!(route, Route::Vega(path.into()));
            App::new(Box::new(Source(path.into())), route, Arc::new(()), bookmark)
        });
        let app = browser.app.as_mut().unwrap();
        settle(app);
        app
    }

    fn settle(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while app.loading_list || app.loading_detail {
            app.poll();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn visits_isolate_collisions_caches_errors_and_late_replies() {
        let mut browser = Browser {
            app: None,
            picker: None,
            startup: Route::Vega("first".into()),
            saved: HashMap::new(),
        };
        let a = visit(&mut browser, "alpha", "first");
        a.set_view(ListView::Ready);
        a.cycle_sort();
        settle(a);
        a.push_filter('s');
        a.select_issue_at(1);
        a.open_selected_issue();
        settle(a);
        assert_eq!(a.detail.as_ref().unwrap().id, "same-2");
        assert!(a.detail_cache.contains_key("same-2"));
        let (late, rx) = mpsc::channel();
        a.loader.responses = rx;
        let owner = Arc::downgrade(&a._owner);
        let b = visit(&mut browser, "beta", "second");
        assert!(owner.upgrade().is_none());
        assert!(
            late.send(LoadResponse::Revision(Err("late".into())))
                .is_err()
        );
        assert!(b.detail_cache.is_empty());
        assert_eq!(b.view, ListView::Active);
        assert!(b.filter.is_empty());
        b.select_issue_at(1);
        b.open_selected_issue();
        settle(b);
        assert_eq!(b.detail.as_ref().unwrap().title, "second");
        let other = visit(&mut browser, "alpha", "another");
        assert_eq!(other.selected_issue().unwrap().id, "same-1");
        assert!(other.filter.is_empty());
        let denied = visit(&mut browser, "locked", "denied");
        assert_eq!(denied.read_error(), Some("no access"));
        assert!(denied.issues.is_empty() && denied.detail.is_none());
        let restored = visit(&mut browser, "alpha", "first");
        assert_eq!(restored.filter, "s");
        assert_eq!(
            restored.applied_options,
            ListOptions {
                view: ListView::Ready,
                sort: ListSort::Updated
            }
        );
        assert_eq!(restored.selected_issue().unwrap().id, "same-2");
        assert_eq!(restored.detail.as_ref().unwrap().title, "first");
        assert!(restored.auto_refresh_error.is_none());
    }

    #[test]
    fn short_picker_maps_clicks_to_scrolled_rows_and_keeps_denied_locations() {
        use crate::ui::project_at;
        let area = ratatui::layout::Rect::new(0, 0, 50, 5);
        let (tx, rx) = mpsc::channel();
        let rows: Vec<_> = (0..5)
            .map(|i| Entry {
                location: Location {
                    project: i.to_string(),
                    checkout: i.to_string().into(),
                },
                common_dir: "repo".into(),
                state: "central_unavailable".into(),
            })
            .collect();
        let active = rows[4].location.clone();
        let mut picker = Picker {
            rows: vec![],
            selected: 0,
            error: None,
            pending: Some(rx),
            _owner: Arc::new(()),
        };
        tx.send(Ok(Inventory {
            entries: rows,
            current: Some(0),
        }))
        .unwrap();
        assert_eq!(picker.poll(Some(&active)), None);
        assert_eq!(picker.selected, 4);
        assert_eq!(project_at(area, &picker, 4, 1), None);
        assert_eq!(project_at(area, &picker, 4, 2), Some(3));
        assert_eq!(project_at(area, &picker, 4, 3), Some(4));
        assert_eq!(project_at(area, &picker, 4, 4), None);
        picker.step(isize::MIN);
        assert_eq!(project_at(area, &picker, 4, 2), Some(0));
    }
}
