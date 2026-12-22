use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use beads_tui::{
    agent::{AgentKind, AgentSelection},
    app::{App, Screen, ScrollPane, projects::Browser},
    bd::ListView,
    ui,
    work::{LaunchReport, LaunchTarget, WorkLauncher, WorkRequest},
};
use ratatui::{
    crossterm::{
        event::{
            self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste,
            EnableMouseCapture, Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind,
        },
        execute,
    },
    layout::Rect,
};

fn main() -> Result<()> {
    let route = beads_tui::bd::Route::configured()?;
    let mut terminal = ratatui::init();
    if let Err(error) = execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste) {
        ratatui::restore();
        return Err(error.into());
    }
    let result = run(&mut terminal, route);
    let mouse_result = execute!(
        std::io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture
    );
    ratatui::restore();
    result?;
    mouse_result?;
    Ok(())
}

fn project_input(browser: &mut Browser, area: Rect, input: Event) -> bool {
    let Some(picker) = &mut browser.picker else {
        return false;
    };
    match input {
        Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
            KeyCode::Char('q') => return true,
            KeyCode::Esc | KeyCode::Char('p') if browser.app.is_some() => browser.picker = None,
            KeyCode::Char('r') if !picker.loading() => browser.open_picker(),
            KeyCode::Up | KeyCode::Char('k') => picker.step(-1),
            KeyCode::Down | KeyCode::Char('j') => picker.step(1),
            KeyCode::Home => picker.step(isize::MIN),
            KeyCode::End => picker.step(isize::MAX),
            KeyCode::Enter => {
                let index = picker.selected;
                browser.choose(index);
            }
            _ => {}
        },
        Event::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollUp => picker.step(-1),
            MouseEventKind::ScrollDown => picker.step(1),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(index) = ui::project_at(area, picker, mouse.column, mouse.row) {
                    browser.choose(index);
                }
            }
            _ => {}
        },
        _ => {}
    }
    false
}

fn run(terminal: &mut ratatui::DefaultTerminal, route: beads_tui::bd::Route) -> Result<()> {
    let mut agents = AgentSelection::load(&route);
    let mut browser = Browser::new(route);
    if let Some(diagnostic) = agents.take_diagnostic()
        && let Some(app) = &mut browser.app
    {
        app.report_work_started(diagnostic, None);
    }
    let launcher = WorkLauncher::default();

    let mut last_click: Option<(String, u16, u16, Instant)> = None;
    loop {
        browser.poll();
        if let Some(picker) = &browser.picker {
            last_click = None;
            let area = terminal
                .draw(|frame| ui::draw_projects(frame, picker))?
                .area;
            if event::poll(Duration::from_millis(100))?
                && project_input(&mut browser, area, event::read()?)
            {
                return Ok(());
            }
            continue;
        }
        let app = browser.app.as_mut().expect("active project or picker");
        terminal.draw(|frame| ui::draw(frame, app, agents.selected()))?;

        if !event::poll(Duration::from_millis(250))? {
            continue;
        }

        let input = event::read()?;
        if app.in_work() {
            last_click = None;
            if app.work_input(input) {
                return Ok(());
            }
            continue;
        }
        if app.editing() {
            last_click = None;
            if app.edit_input(input) {
                return Ok(());
            }
            continue;
        }
        let (code, from_mouse) = match input {
            Event::Paste(value) => {
                if let Some(panel) = &mut app.panel {
                    if let beads_tui::app::Content::Filters { input, .. } = &mut panel.content {
                        input.extend(value.chars().filter(|c| !c.is_control()));
                    }
                } else if app.filtering && !app.update_info_open {
                    for c in value.chars().filter(|c| !c.is_control()) {
                        app.push_filter(c);
                    }
                }
                continue;
            }
            Event::Mouse(_) if app.panel.is_some() => continue,
            Event::Mouse(mouse) => {
                let size = terminal.size()?;
                let area = Rect::new(0, 0, size.width, size.height);
                if app.update_info_open {
                    match mouse.kind {
                        MouseEventKind::ScrollUp => {
                            app.update_info_scroll = app.update_info_scroll.saturating_sub(3)
                        }
                        MouseEventKind::ScrollDown => {
                            app.update_info_scroll = app.update_info_scroll.saturating_add(3)
                        }
                        _ => {}
                    }
                    last_click = None;
                    continue;
                }
                match mouse.kind {
                    MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                        last_click = None;
                        app.clear_work_success();
                        if let Some(pane) =
                            ui::scroll_target(area, app.screen, mouse.column, mouse.row)
                        {
                            let step = if pane == ScrollPane::Relationships {
                                1
                            } else {
                                3
                            };
                            app.scroll(
                                pane,
                                if mouse.kind == MouseEventKind::ScrollUp {
                                    -step
                                } else {
                                    step
                                },
                            );
                        }
                        continue;
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        let target =
                            ui::click_target(area, app, agents.selected(), mouse.column, mouse.row);
                        let identity = match &target {
                            Some(ui::ClickTarget::Issue(index)) => {
                                Some(format!("list:{}", app.issues[app.visible[*index]].id))
                            }
                            Some(ui::ClickTarget::Relationship(index)) => Some(format!(
                                "related:{}:{}",
                                app.detail.as_ref().map_or("", |issue| issue.id.as_str()),
                                app.relationships()[*index].1.id
                            )),
                            _ => None,
                        };
                        let now = Instant::now();
                        let double = identity.as_ref().is_some_and(|id| {
                            last_click
                                .as_ref()
                                .is_some_and(|(previous, column, row, at)| {
                                    previous == id
                                        && *column == mouse.column
                                        && *row == mouse.row
                                        && now.duration_since(*at) <= Duration::from_millis(400)
                                })
                        });
                        last_click = if double {
                            None
                        } else {
                            identity.map(|id| (id, mouse.column, mouse.row, now))
                        };
                        match target {
                            Some(ui::ClickTarget::Issue(index)) => {
                                app.clear_work_success();
                                app.select_issue_at(index);
                                if double {
                                    app.open_selected_issue();
                                }
                                continue;
                            }
                            Some(ui::ClickTarget::Relationship(index)) => {
                                app.clear_work_success();
                                app.select_relationship_at(index);
                                if double {
                                    app.open_selected_relationship();
                                }
                                continue;
                            }
                            Some(ui::ClickTarget::Key(key)) => (key, true),
                            None => continue,
                        }
                    }
                    _ => continue,
                }
            }
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                last_click = None;
                (key.code, false)
            }
            Event::Resize(_, _) => {
                last_click = None;
                continue;
            }
            _ => continue,
        };
        if app.panel.is_some() {
            app.panel_key(code);
            continue;
        }
        match update_action(code, app.update_info_open, app.filtering && !from_mouse) {
            UpdateAction::Open => {
                app.update_info_open = true;
                app.update_info_scroll = 0;
                continue;
            }
            UpdateAction::Close => {
                app.update_info_open = false;
                continue;
            }
            UpdateAction::Recheck => {
                app.updates.recheck();
                continue;
            }
            UpdateAction::Scroll(step) => {
                app.update_info_scroll = app.update_info_scroll.saturating_add_signed(step);
                continue;
            }
            UpdateAction::Quit => {
                if app.ensure_no_pending_launch() {
                    return Ok(());
                }
                continue;
            }
            UpdateAction::Ignore => continue,
            UpdateAction::PassThrough => {}
        }
        if code == KeyCode::Char('w') && app.project.is_some() && (!app.filtering || from_mouse) {
            app.filtering = false;
            app.open_work();
            continue;
        }
        if code == KeyCode::Char('p') && app.project.is_some() && (!app.filtering || from_mouse) {
            app.filtering = false;
            browser.open_picker();
            continue;
        }
        app.clear_work_success();
        if code == KeyCode::Esc && app.dismiss_work_error() {
            continue;
        }

        if (!app.filtering || from_mouse)
            && let KeyCode::Char(key @ ('y' | 't' | 'h')) = code
        {
            app.filtering = false;
            app.inspect(key);
            continue;
        }
        if app.screen == Screen::Issue {
            match code {
                KeyCode::Char('q') if app.ensure_no_pending_launch() => return Ok(()),
                KeyCode::Esc | KeyCode::Backspace => app.close_issue(),
                KeyCode::Down | KeyCode::Char('j') => app.scroll(ScrollPane::IssueBody, 2),
                KeyCode::Up | KeyCode::Char('k') => app.scroll(ScrollPane::IssueBody, -2),
                KeyCode::PageDown => app.scroll(ScrollPane::IssueBody, 8),
                KeyCode::PageUp => app.scroll(ScrollPane::IssueBody, -8),
                KeyCode::Tab => app.select_next_relationship(),
                KeyCode::BackTab => app.select_previous_relationship(),
                KeyCode::Enter => app.open_selected_relationship(),
                KeyCode::Char('r') => app.reload_issue(),
                KeyCode::Char(key @ ('c' | 'd' | '+' | '-')) => app.begin_edit(key),
                KeyCode::Char('w') => {
                    start_work(app, terminal, &launcher, agents.selected(), false)?
                }
                KeyCode::Char('W') => {
                    start_work(app, terminal, &launcher, agents.selected(), true)?
                }
                KeyCode::Char('a') => shift_agent(app, &mut agents, true),
                KeyCode::Char('A') => shift_agent(app, &mut agents, false),
                _ => {}
            }
            continue;
        }

        if from_mouse {
            app.filtering = false;
        }
        if app.filtering {
            match code {
                KeyCode::Esc | KeyCode::Enter => app.filtering = false,
                KeyCode::Backspace => app.pop_filter(),
                KeyCode::Char(character) => app.push_filter(character),
                _ => {}
            }
            continue;
        }

        match code {
            KeyCode::Char('q') if app.ensure_no_pending_launch() => return Ok(()),
            KeyCode::Char('f') => app.edit_filters(),
            KeyCode::Char('/') => app.filtering = true,
            KeyCode::Char('r') => app.refresh(),
            KeyCode::Enter => app.open_selected_issue(),
            KeyCode::Char('w') => start_work(app, terminal, &launcher, agents.selected(), false)?,
            KeyCode::Char('W') => start_work(app, terminal, &launcher, agents.selected(), true)?,
            KeyCode::Char('a') => shift_agent(app, &mut agents, true),
            KeyCode::Char('A') => shift_agent(app, &mut agents, false),
            KeyCode::Char('x') => app.clear_filter(),
            KeyCode::Char('s') => app.cycle_sort(),
            KeyCode::Char('1') => app.set_view(ListView::Active),
            KeyCode::Char('2') => app.set_view(ListView::Ready),
            KeyCode::Char('3') => app.set_view(ListView::Closed),
            KeyCode::Down | KeyCode::Char('j') => app.select_next(),
            KeyCode::Up | KeyCode::Char('k') => app.select_previous(),
            KeyCode::Home | KeyCode::Char('g') => app.select_first(),
            KeyCode::End | KeyCode::Char('G') => app.select_last(),
            KeyCode::PageDown => app.scroll(ScrollPane::Preview, 8),
            KeyCode::PageUp => app.scroll(ScrollPane::Preview, -8),
            _ => {}
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum UpdateAction {
    PassThrough,
    Open,
    Close,
    Recheck,
    Scroll(i16),
    Quit,
    Ignore,
}

fn update_action(code: KeyCode, open: bool, filtering: bool) -> UpdateAction {
    if open {
        return match code {
            KeyCode::Esc | KeyCode::Char('u') => UpdateAction::Close,
            KeyCode::Char('r') => UpdateAction::Recheck,
            KeyCode::Up | KeyCode::Char('k') => UpdateAction::Scroll(-2),
            KeyCode::Down | KeyCode::Char('j') => UpdateAction::Scroll(2),
            KeyCode::PageUp => UpdateAction::Scroll(-8),
            KeyCode::PageDown => UpdateAction::Scroll(8),
            KeyCode::Char('q') => UpdateAction::Quit,
            _ => UpdateAction::Ignore,
        };
    }
    if code == KeyCode::Char('u') && !filtering {
        UpdateAction::Open
    } else {
        UpdateAction::PassThrough
    }
}

fn start_work(
    app: &mut App,
    terminal: &mut ratatui::DefaultTerminal,
    launcher: &WorkLauncher,
    agent: Option<AgentKind>,
    force_foreground: bool,
) -> Result<()> {
    app.clear_work_success();
    let Some(agent) = agent else {
        app.report_work_error("Agent launcher disabled or unavailable. In Vega, ask the UAC.");
        return Ok(());
    };
    let Some(issue) = app.work_issue().cloned() else {
        app.report_work_error("no issue is selected");
        return Ok(());
    };
    let repository =
        std::env::current_dir().context("could not determine the current workspace")?;
    let request = match WorkRequest::for_issue(&issue, repository, app.launch_flag()) {
        Ok(request) => request,
        Err(error) => {
            app.report_work_error(error);
            return Ok(());
        }
    };

    let target = if force_foreground {
        LaunchTarget::Foreground
    } else {
        LaunchTarget::detect()
    };
    let result = match target {
        LaunchTarget::Foreground => {
            if !app.ensure_no_pending_launch() {
                return Ok(());
            }
            app.stop_event_monitor();
            let result = launch_foreground(terminal, launcher, &request, agent);
            app.start_event_monitor();
            result
        }
        LaunchTarget::Herdr { workspace_id } => {
            app.start_managed_work(request, agent, workspace_id);
            return Ok(());
        }
    };
    match result {
        Ok(LaunchReport { message, warning }) => {
            app.report_work_started(message, warning);
            app.refresh();
        }
        Err(error) => {
            app.report_work_error(format!("{error:#}"));
            app.refresh();
        }
    }
    Ok(())
}

fn launch_foreground(
    terminal: &mut ratatui::DefaultTerminal,
    launcher: &WorkLauncher,
    request: &WorkRequest,
    agent: AgentKind,
) -> Result<LaunchReport> {
    while_terminal_suspended(
        || {
            execute!(
                std::io::stdout(),
                DisableBracketedPaste,
                DisableMouseCapture
            )
            .context("could not release mouse capture before starting the agent")?;
            ratatui::restore();
            Ok(())
        },
        || launcher.launch_foreground(request, agent),
        || {
            *terminal = ratatui::init();
            execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste)
                .context("could not restore mouse capture after the agent exited")?;
            Ok(())
        },
    )
}

fn shift_agent(app: &mut App, agents: &mut AgentSelection, forward: bool) {
    app.clear_work_success();
    let result = if forward {
        agents.next_agent()
    } else {
        agents.previous_agent()
    };
    match result {
        Ok(Some(agent)) => {
            app.report_work_started(format!("Default agent: {}", agent.display_name()), None)
        }
        Ok(None) => {
            app.report_work_error("Agent launcher disabled or unavailable. In Vega, ask the UAC.")
        }
        Err(error) => app.report_work_error(format!("could not save default agent: {error}")),
    }
}

fn while_terminal_suspended<T>(
    suspend: impl FnOnce() -> Result<()>,
    operation: impl FnOnce() -> Result<T>,
    resume: impl FnOnce() -> Result<()>,
) -> Result<T> {
    suspend()?;
    let result = operation();
    resume()?;
    result
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use anyhow::bail;

    use super::while_terminal_suspended;

    #[test]
    fn update_overlay_preserves_filter_typing_and_captures_other_actions() {
        use super::{UpdateAction, update_action};
        use ratatui::crossterm::event::KeyCode;
        assert_eq!(
            update_action(KeyCode::Char('u'), false, true),
            UpdateAction::PassThrough
        );
        assert_eq!(
            update_action(KeyCode::Char('u'), false, false),
            UpdateAction::Open
        );
        assert_eq!(
            update_action(KeyCode::Esc, true, false),
            UpdateAction::Close
        );
        assert_eq!(
            update_action(KeyCode::Char('u'), true, false),
            UpdateAction::Close
        );
        assert_eq!(
            update_action(KeyCode::Char('r'), true, false),
            UpdateAction::Recheck
        );
        assert_eq!(
            update_action(KeyCode::Char('q'), true, false),
            UpdateAction::Quit
        );
        assert_eq!(
            update_action(KeyCode::PageDown, true, false),
            UpdateAction::Scroll(8)
        );
        for key in [
            KeyCode::Char('w'),
            KeyCode::Enter,
            KeyCode::Char('1'),
            KeyCode::Tab,
        ] {
            assert_eq!(update_action(key, true, false), UpdateAction::Ignore);
        }
        assert_eq!(
            update_action(KeyCode::Char('r'), false, false),
            UpdateAction::PassThrough
        );
    }

    #[test]
    fn terminal_is_resumed_when_the_child_cannot_start() {
        let suspended = Cell::new(false);
        let resumed = Cell::new(false);

        let result: anyhow::Result<()> = while_terminal_suspended(
            || {
                suspended.set(true);
                Ok(())
            },
            || bail!("spawn failed"),
            || {
                resumed.set(true);
                Ok(())
            },
        );

        assert!(result.is_err());
        assert!(suspended.get());
        assert!(resumed.get());
    }
}
