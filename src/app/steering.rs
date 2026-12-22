//! Work owns one checkout and one request at a time. Cancellation drops
//! the read channel. A confirmation never follows a project switch.
use super::{App, Route, Screen};
use crate::bd::{
    optional::Reader,
    registry::Location,
    steering::{Action, Board, Preview, Reply, Request, Status, Ticket},
    write::agent_session,
};
use ratatui::crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

pub(crate) const FRESH: Duration = Duration::from_secs(30);
const REFRESH: Duration = Duration::from_secs(15);

struct Pending {
    request: Request,
    result: Receiver<Result<Reply, &'static str>>,
    _owner: Arc<()>,
}
pub(crate) struct Work {
    pub location: Location,
    pub board: Option<Box<Board>>,
    pub lane: usize,
    pub index: usize,
    pub card: bool,
    pub ticket: Option<Box<Ticket>>,
    pub preview: Option<Box<Preview>>,
    pub scroll: u16,
    pub reviewed: bool,
    pub error: Option<&'static str>,
    pub notice: String,
    pub last_good: Option<Instant>,
    target: Option<String>,
    next: Instant,
    pending: Option<Pending>,
}

impl App {
    pub fn open_work(&mut self) {
        let Some(location) = self.project.clone() else {
            return;
        };
        let target = if self.screen == Screen::Issue {
            self.detail.as_ref().map(|t| t.id.clone())
        } else {
            None
        };
        self.work = Some(Work::new(location, target));
    }
    pub fn in_work(&self) -> bool {
        self.work.is_some()
    }

    pub fn work_input(&mut self, event: Event) -> bool {
        let Some(work) = self.work.as_mut() else {
            return false;
        };
        let key = match event {
            Event::Key(k) if k.kind == KeyEventKind::Press && k.modifiers == KeyModifiers::NONE => {
                k.code
            }
            Event::Mouse(m) => match m.kind {
                MouseEventKind::ScrollUp => KeyCode::Up,
                MouseEventKind::ScrollDown => KeyCode::Down,
                _ => return false,
            },
            _ => return false,
        };
        if work.mutating() {
            return false;
        }
        match key {
            KeyCode::Char('q') => return true,
            KeyCode::Esc if work.preview.is_some() => {
                work.preview = None;
                work.notice.clear();
                work.scroll = 0;
            }
            KeyCode::Esc if work.card => {
                work.card = false;
                work.scroll = 0;
            }
            KeyCode::Esc if work.target.is_some() => {
                let mut board = Work::new(work.location.clone(), None);
                board.lane = work.lane;
                board.index = work.index;
                self.work = Some(board);
            }
            KeyCode::Esc => self.work = None,
            KeyCode::Char('b') if work.preview.is_none() => {
                let Some(ticket) = &work.ticket else {
                    return false;
                };
                let id = &ticket.id;
                if let Some(issue) = self.issues.iter().find(|i| i.id == *id).cloned() {
                    self.work = None;
                    self.open_issue(issue);
                } else {
                    work.notice = "Bead outside current browser filters".into();
                }
            }
            _ => work.key(key),
        }
        false
    }
}

impl Work {
    fn new(location: Location, target: Option<String>) -> Self {
        Self {
            location,
            board: None,
            lane: 0,
            index: 0,
            card: false,
            ticket: None,
            preview: None,
            scroll: 0,
            reviewed: false,
            error: None,
            notice: String::new(),
            last_good: None,
            target,
            next: Instant::now(),
            pending: None,
        }
    }

    pub fn rows(&self) -> &[Ticket] {
        self.board.as_ref().map_or(&[], |b| b.lanes()[self.lane].1)
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn mutating(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| !matches!(p.request, Request::Get(_)))
    }

    pub fn stale(&self, now: Instant) -> bool {
        self.last_good
            .is_some_and(|at| now.saturating_duration_since(at) >= FRESH)
    }

    pub fn disabled(&self, now: Instant, agent: bool) -> Option<&str> {
        if self.mutating() {
            return Some("Waiting for owner…");
        }
        if let Some(error) = self.error {
            return Some(error);
        }
        if self.stale(now) {
            return Some("Work stale · refresh");
        }
        if self.last_good.is_none() {
            return Some("Reading Work…");
        }
        let policy = if let Some(ticket) = &self.ticket {
            &ticket.policy
        } else if let Some(board) = &self.board {
            &board.policy
        } else {
            return Some("No Work read");
        };
        if !policy.controls_available || policy.controls_error.is_some() {
            return Some(
                policy
                    .controls_error
                    .as_deref()
                    .unwrap_or("Owner controls unavailable"),
            );
        }
        if agent {
            return Some("Agent session · read-only");
        }
        if self.ticket.as_ref().is_some_and(|t| !t.steerable()) {
            return Some("Ticket is read-only");
        }
        if self.busy() {
            return Some("Waiting for owner…");
        }
        None
    }

    fn refresh(&mut self) {
        self.start(Request::Get(self.target.clone()));
    }

    fn start(&mut self, request: Request) {
        if self.busy() {
            return;
        }
        let expires = self.last_good.map(|at| at + FRESH);
        if !matches!(request, Request::Get(_))
            && self.disabled(Instant::now(), agent_session()).is_some()
        {
            return;
        }
        let owner = Arc::new(());
        let location = self.location.clone();
        let reader = Reader {
            route: Route::Vega(location.checkout.clone()),
            owner: Arc::downgrade(&owner),
            request: Arc::downgrade(&owner),
        };
        let (tx, rx) = mpsc::channel();
        self.pending = Some(Pending {
            request: request.clone(),
            result: rx,
            _owner: owner,
        });
        std::thread::spawn(move || {
            let _ = tx.send(request.call(&reader, &location, expires));
        });
    }

    pub(super) fn poll(&mut self) {
        if let Some(job) = &self.pending {
            let result = match job.result.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Disconnected) => Err("Work request interrupted"),
                Err(TryRecvError::Empty) => return,
            };
            let job = self.pending.take().unwrap();
            let apply = matches!(job.request, Request::Apply { .. });
            self.receive(job.request, result);
            if apply {
                self.refresh();
            }
        }
        if Instant::now() >= self.next && !self.busy() {
            self.refresh();
        }
    }

    fn receive(&mut self, request: Request, result: Result<Reply, &'static str>) {
        if matches!(request, Request::Get(_)) {
            let now = Instant::now();
            self.next = now + REFRESH;
            self.error = result.as_ref().err().copied();
            if result.is_ok() {
                self.last_good = Some(now);
            }
        }
        match result {
            Ok(Reply::Board(board)) => {
                let selected = self.rows().get(self.index).map(|t| &t.id);
                let rows = board.lanes()[self.lane].1;
                self.index = rows
                    .iter()
                    .position(|t| Some(&t.id) == selected)
                    .unwrap_or_else(|| self.index.min(rows.len().saturating_sub(1)));
                self.board = Some(board);
            }
            Ok(Reply::Ticket(ticket)) => self.ticket = Some(ticket),
            Ok(Reply::Preview(p)) => {
                self.reviewed = false;
                self.scroll = 0;
                self.notice = match p.status {
                    Status::Preview => "Review before confirming".into(),
                    Status::Changed => {
                        "Work changed · review the new preview and confirm again".into()
                    }
                    Status::Pending => "Pending · confirmation retries this ID".into(),
                    Status::Conflict => "Conflict · cancel and review a new preview".into(),
                    Status::Applied => format!("Applied · {:?} · {}", p.action, p.id),
                };
                self.preview = (p.status != Status::Applied).then_some(p);
            }
            Err(_) if matches!(request, Request::Apply { .. }) => {
                if let Some(p) = &mut self.preview {
                    p.status = Status::Pending;
                    self.notice = "Outcome uncertain · confirmation retries this ID".into();
                    self.reviewed = false;
                    self.scroll = 0;
                }
            }
            Err(reason) if matches!(request, Request::Preview { .. }) => {
                self.notice = "Preview failed · refresh before trying again".into();
                self.error = Some(reason);
            }
            Err(_) => {}
        }
    }

    fn key(&mut self, key: KeyCode) {
        if key == KeyCode::Char('r') {
            self.refresh();
            return;
        }
        if self.target.is_none() && !self.card {
            let last = self.rows().len().saturating_sub(1);
            match key {
                KeyCode::Char(c @ '1'..='4') => {
                    self.lane = c as usize - '1' as usize;
                    self.index = 0;
                }
                KeyCode::Tab => {
                    self.lane = (self.lane + 1) % 4;
                    self.index = 0;
                }
                KeyCode::Char('v') => self.card = true,
                KeyCode::Down | KeyCode::Char('j') => self.index = (self.index + 1).min(last),
                KeyCode::Up | KeyCode::Char('k') => self.index = self.index.saturating_sub(1),
                KeyCode::Home => self.index = 0,
                KeyCode::End => self.index = last,
                KeyCode::Enter => {
                    if let Some(t) = self.rows().get(self.index) {
                        let mut view = Self::new(self.location.clone(), Some(t.id.clone()));
                        view.lane = self.lane;
                        view.index = self.index;
                        *self = view;
                    }
                }
                _ => {}
            }
            return;
        }
        match key {
            KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(6),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(6),
            _ => {}
        }
        if let Some(request) = self.action(key, Instant::now(), agent_session()) {
            self.start(request);
        }
    }

    fn action(&self, key: KeyCode, now: Instant, agent: bool) -> Option<Request> {
        if self.disabled(now, agent).is_some() {
            return None;
        }
        let t = self.ticket.as_ref()?;
        if let Some(p) = &self.preview {
            return (key == KeyCode::Char('y')
                && self.reviewed
                && t.id == p.bead
                && matches!(
                    p.status,
                    Status::Preview | Status::Changed | Status::Pending
                ))
            .then(|| Request::Apply {
                bead: p.bead.clone(),
                action: p.action,
                id: p.id.clone(),
            });
        }
        let action = match key {
            KeyCode::Char('g') => Action::Go,
            KeyCode::Char('h') => Action::Hold,
            KeyCode::Char('c') => Action::Clear,
            _ => return None,
        };
        Some(Request::Preview {
            bead: t.id.clone(),
            action,
        })
    }
}
