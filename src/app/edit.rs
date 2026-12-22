use super::{App, Issue, Screen};
use crate::bd::write::{self, Action, Edit, Outcome};
use ratatui::crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use std::sync::mpsc::{self, Receiver, TryRecvError};

pub(crate) struct Editor {
    pub draft: Edit,
    pub step: Step,
    pub error: Option<&'static str>,
    pub scroll: u16,
    pub at_end: bool,
}

pub(crate) enum Step {
    Input,
    Review,
    Working(Receiver<Outcome>),
    Result(Outcome),
}

impl App {
    fn editable(&self) -> Result<&Issue, &'static str> {
        if self.screen != Screen::Issue || self.project.is_none() || self.editing() {
            return Err("");
        }
        let issue = self.detail.as_ref().ok_or("")?;
        write::allowed(&self.route, issue, write::agent_session())?;
        if self.loading_detail || !self.list_valid || self.read_error().is_some() {
            return Err("Waiting for current details");
        }
        Ok(issue)
    }

    pub(crate) fn edit_hint(&self) -> &'static str {
        let issue = match self.editable() {
            Ok(issue) => issue,
            Err(reason) => return reason,
        };
        if write::decision(issue) {
            "d answer · + add label · - remove label"
        } else {
            "c comment · + add label · - remove label"
        }
    }

    pub fn begin_edit(&mut self, key: char) {
        let Ok(issue) = self.editable() else { return };
        let action = match key {
            'c' if !write::decision(issue) => Action::Comment,
            'd' if write::decision(issue) => Action::Answer,
            '+' => Action::Add,
            '-' => Action::Remove,
            _ => return,
        };
        self.editor = Some(Editor::new(issue.clone(), action));
    }

    pub fn editing(&self) -> bool {
        self.editor.is_some()
    }

    /// The editor owns all input, including mouse and project shortcuts.
    /// Return true only for an explicit quit after a failed verification read.
    pub fn edit_input(&mut self, event: Event) -> bool {
        let Some(editor) = &mut self.editor else {
            return false;
        };
        let code = match event {
            Event::Key(k)
                if k.kind == KeyEventKind::Press
                    && (k.modifiers - KeyModifiers::SHIFT).is_empty() =>
            {
                k.code
            }
            Event::Paste(value) if matches!(editor.step, Step::Input) => {
                editor.append(&value);
                return false;
            }
            _ => return false,
        };
        match (&editor.step, code) {
            (Step::Working(_), _) => {}
            (Step::Result(Outcome::Uncertain(None)), KeyCode::Char('q')) => return true,
            (Step::Result(Outcome::Uncertain(_)), KeyCode::Char('r')) => {
                editor.start(self.route.clone(), true)
            }
            (Step::Result(Outcome::Uncertain(None)), _) => {}
            (_, KeyCode::Esc) => self.editor = None,
            (Step::Input, KeyCode::Char(c)) => editor.append(&c.to_string()),
            (Step::Input, KeyCode::Backspace) => {
                editor.draft.text.pop();
                editor.error = None;
            }
            (Step::Input, KeyCode::Enter) => {
                editor.draft.text = editor.draft.text.trim().to_owned();
                match editor.draft.validate() {
                    Ok(()) => {
                        editor.step = Step::Review;
                        editor.at_end = false;
                        editor.scroll = 0;
                        editor.error = None;
                    }
                    Err(reason) => editor.error = Some(reason),
                }
            }
            (Step::Review, KeyCode::Backspace) => editor.step = Step::Input,
            (Step::Review, KeyCode::Char('y')) if editor.at_end => {
                editor.start(self.route.clone(), false)
            }
            (Step::Review, KeyCode::Down) => editor.scroll = editor.scroll.saturating_add(1),
            (Step::Review, KeyCode::Up) => editor.scroll = editor.scroll.saturating_sub(1),
            _ => {}
        }
        false
    }

    pub(super) fn poll_edit(&mut self) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        let Step::Working(rx) = &editor.step else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Disconnected) => Outcome::Uncertain(None),
            Err(TryRecvError::Empty) => return,
        };
        editor.step = Step::Result(result);
        self.refresh();
    }
}

impl Editor {
    fn new(issue: Issue, action: Action) -> Self {
        Self {
            draft: Edit {
                issue,
                action,
                text: String::new(),
            },
            step: Step::Input,
            error: None,
            scroll: 0,
            at_end: false,
        }
    }

    fn append(&mut self, value: &str) {
        if value.contains(char::is_control) || value.contains(['\u{2028}', '\u{2029}']) {
            self.error = Some("Paste one line without control characters");
        } else if self.draft.text.len() + value.len() > 8192 {
            self.error = Some("Text too long · 8192 bytes maximum");
        } else {
            self.draft.text.push_str(value);
            self.error = None;
        }
    }

    fn start(&mut self, route: crate::bd::Route, check_only: bool) {
        let draft = self.draft.clone();
        let (tx, rx) = mpsc::channel();
        self.step = Step::Working(rx);
        std::thread::spawn(move || {
            let _ = tx.send(draft.run(route, check_only));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::tests::{test_app, wait_until},
        bd::registry::Location,
    };
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyEvent};
    use std::time::Duration;

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn drafting() -> App {
        let mut app = test_app(Duration::ZERO, false).app;
        wait_until(&mut app, |a| a.list_valid);
        app.open_selected_issue();
        wait_until(&mut app, |a| !a.loading_detail);
        app.begin_edit('c');
        assert!(!app.editing(), "direct remains read-only");
        // Exercise the state machine without changing this test process's agent markers.
        app.project = Some(Location {
            project: "demo".into(),
            checkout: "demo checkout".into(),
        });
        app.editor = Some(Editor::new(app.detail.clone().unwrap(), Action::Comment));
        app
    }

    #[test]
    fn paste_cannot_confirm_and_long_reviews_must_be_read() {
        let mut app = drafting();
        app.edit_input(Event::Paste("message\ny".into()));
        assert!(app.editor.as_ref().unwrap().draft.text.is_empty());
        app.edit_input(Event::Paste("a".repeat(200)));
        app.edit_input(key(KeyCode::Enter));
        let mut terminal = Terminal::new(TestBackend::new(36, 9)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app, None))
            .unwrap();
        assert!(!app.editor.as_ref().unwrap().at_end);
        app.edit_input(key(KeyCode::Char('y')));
        assert!(matches!(app.editor.as_ref().unwrap().step, Step::Review));
        for _ in 0..15 {
            app.edit_input(key(KeyCode::Down));
        }
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app, None))
            .unwrap();
        assert!(app.editor.as_ref().unwrap().at_end);
        app.edit_input(Event::Paste("y".into()));
        app.edit_input(key(KeyCode::Enter));
        assert!(matches!(app.editor.as_ref().unwrap().step, Step::Review));
        app.edit_input(key(KeyCode::Esc));
        assert!(!app.editing());
    }

    #[test]
    fn lost_worker_blocks_retries_until_checked_or_quit() {
        let mut app = drafting();
        let (tx, rx) = mpsc::channel();
        app.editor.as_mut().unwrap().step = Step::Working(rx);
        for code in [
            KeyCode::Char('p'),
            KeyCode::Char('q'),
            KeyCode::Esc,
            KeyCode::Char('y'),
        ] {
            assert!(!app.edit_input(key(code)));
        }
        drop(tx);
        app.poll_edit();
        for code in [KeyCode::Esc, KeyCode::Char('y'), KeyCode::Enter] {
            assert!(!app.edit_input(key(code)));
        }
        assert!(matches!(
            app.editor.as_ref().unwrap().step,
            Step::Result(Outcome::Uncertain(None))
        ));
        assert!(app.edit_input(key(KeyCode::Char('q'))));
    }
}
