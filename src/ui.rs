mod steering;
use ratatui::{
    Frame,
    crossterm::event::KeyCode,
    layout::{Constraint, Direction, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, List, ListItem, Padding, Paragraph, Wrap},
};

use crate::{
    agent::AgentKind,
    app::{App, Screen, ScrollPane, projects::Picker},
    bd::Issue,
    update::UpdateState,
};

const INK: Color = Color::Rgb(205, 214, 244);
const MUTED: Color = Color::Rgb(127, 132, 156);
const SURFACE: Color = Color::Rgb(49, 50, 68);
const MAUVE: Color = Color::Rgb(203, 166, 247);
const BLUE: Color = Color::Rgb(137, 180, 250);
const GREEN: Color = Color::Rgb(166, 227, 161);
const YELLOW: Color = Color::Rgb(249, 226, 175);
const RED: Color = Color::Rgb(243, 139, 168);

const WORK_KEY: &str = " w Work ";
const PROJECT_KEY: &str = " p projects ";

fn header(app: &App, line: Line<'static>) -> Text<'static> {
    let Some(location) = &app.project else {
        return Text::from(line);
    };
    Text::from(vec![
        Line::from(vec![
            Span::styled(
                PROJECT_KEY,
                Style::default().bg(MAUVE).fg(Color::Black).bold(),
            ),
            Span::styled(WORK_KEY, Style::default().bg(BLUE).fg(Color::Black).bold()),
            Span::styled(
                format!(" {} ", location.project),
                Style::default().fg(INK).bold(),
            ),
            Span::styled(" · Vega · polling only", Style::default().fg(MUTED)),
        ]),
        line,
    ])
}

fn project_rows(area: Rect, picker: &Picker) -> (Rect, usize) {
    let rows = Rect::new(
        area.x,
        area.y.saturating_add(2),
        area.width,
        area.height.saturating_sub(3),
    );
    let offset = (picker.selected + 1).saturating_sub(rows.height as usize);
    (rows, offset)
}

pub fn project_at(area: Rect, picker: &Picker, x: u16, y: u16) -> Option<usize> {
    let (rows, offset) = project_rows(area, picker);
    if !rows.contains(Position::new(x, y)) {
        return None;
    }
    let index = offset + usize::from(y - rows.y);
    (index < picker.rows.len()).then_some(index)
}

pub fn draw_projects(frame: &mut Frame, picker: &Picker) {
    let area = frame.area();
    let (rows, offset) = project_rows(area, picker);
    let status = if picker.loading() {
        "Reading the Vega registry…".to_owned()
    } else if let Some(error) = &picker.error {
        error.clone()
    } else if picker.rows.is_empty() {
        "No registered projects. Check vega bd status.".to_owned()
    } else {
        format!("{} / {}", picker.selected + 1, picker.rows.len())
    };
    frame.render_widget(
        Line::from(vec![
            Span::styled(" Projects   ", Style::default().fg(MAUVE).bold()),
            Span::styled(
                status,
                Style::default().fg(if picker.error.is_some() { RED } else { MUTED }),
            ),
        ]),
        area,
    );
    let items = picker
        .rows
        .iter()
        .enumerate()
        .skip(offset)
        .take(rows.height.into())
        .map(|(index, entry)| {
            let selected = picker.selected == index;
            let color = if entry.state == "ok" { GREEN } else { YELLOW };
            ListItem::new(Line::from(vec![
                Span::raw(if selected { " ▌ " } else { "   " }),
                Span::styled(&entry.location.project, Style::default().fg(INK).bold()),
                Span::styled(format!("   {}   ", entry.state), Style::default().fg(color)),
                Span::styled(
                    entry.location.checkout.display().to_string(),
                    Style::default().fg(MUTED),
                ),
            ]))
            .style(if selected {
                Style::default().bg(SURFACE)
            } else {
                Style::default()
            })
        });
    frame.render_widget(List::new(items), rows);
    if area.height > 1 {
        frame.render_widget(
            Line::styled(
                " ↑↓ choose   enter or click open   r reload   esc back   q quit",
                Style::default().fg(BLUE),
            ),
            Rect::new(area.x, area.bottom() - 1, area.width, 1),
        );
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, agent: Option<AgentKind>) {
    if let Some(work) = &mut app.work {
        steering::draw(frame, work);
        return;
    }
    if let Some(editor) = &mut app.editor {
        draw_editor(
            frame,
            editor,
            app.project.as_ref().expect("registered checkout"),
        );
        return;
    }
    if let Some(panel) = &app.panel {
        draw_panel(frame, panel);
        return;
    }
    if app.screen == Screen::Issue {
        draw_issue_screen(frame, app, agent);
    } else {
        draw_browser_screen(frame, app, agent);
    }
    if app.screen == Screen::Issue || app.applied_filters.is_empty() {
        draw_update_notice(frame, app.updates.state());
    }
    if app.update_info_open {
        draw_update_overlay(
            frame,
            app.updates.state(),
            app.updates.remaining_cooldown(),
            &mut app.update_info_scroll,
        );
    }
}

fn draw_editor(
    frame: &mut Frame,
    editor: &mut crate::app::edit::Editor,
    location: &crate::bd::registry::Location,
) {
    use crate::{
        app::edit::Step,
        bd::write::{Action, Outcome},
    };
    let [title, body, notice, help] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(2),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    let action = match editor.draft.action {
        Action::Comment => "Add comment",
        Action::Answer => "Answer as Slayer via Vega",
        Action::Add => "Add label",
        Action::Remove => "Remove label",
    };
    let issue = &editor.draft.issue;
    frame.render_widget(
        Line::styled(format!(" {action}"), Style::default().fg(MAUVE).bold()),
        title,
    );
    let mut lines = vec![
        Line::from(location.project.clone()),
        Line::styled(
            location.checkout.display().to_string(),
            Style::default().fg(MUTED),
        ),
        Line::from(format!("{} · {}", issue.id, issue.title)),
        Line::default(),
        Line::styled(editor.draft.text.clone(), Style::default().fg(BLUE).bold()),
    ];
    if matches!(editor.step, Step::Input) {
        lines.last_mut().unwrap().spans.push(Span::raw("▏"));
    }
    let text = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false });
    let max = text
        .line_count(body.width)
        .saturating_sub(body.height.into())
        .min(u16::MAX as usize) as u16;
    editor.scroll = if matches!(editor.step, Step::Input) {
        max
    } else {
        editor.scroll.min(max)
    };
    editor.at_end = editor.scroll == max && body.width >= 24 && body.height > 0;
    frame.render_widget(text.scroll((editor.scroll, 0)), body);
    let (message, color, keys) = match &editor.step {
        Step::Input => (editor.error.unwrap_or(""), RED, "Enter review · Esc cancel"),
        Step::Review if !editor.at_end => (
            "Read to the end or enlarge the window",
            YELLOW,
            "↑↓ scroll · Esc cancel",
        ),
        Step::Review => (
            "Send this change?",
            YELLOW,
            "y send · Backspace edit · Esc cancel",
        ),
        Step::Working(_) => ("Checking bead…", BLUE, "Please wait"),
        Step::Result(Outcome::Saved) => ("Saved · verified on bead", GREEN, "Esc return"),
        Step::Result(Outcome::Skipped(reason)) => (*reason, YELLOW, "Esc return"),
        Step::Result(Outcome::Uncertain(None)) => (
            "Write uncertain · cannot read bead. Check before retrying.",
            RED,
            "r check only · q quit",
        ),
        Step::Result(Outcome::Uncertain(Some(true))) => (
            "Write uncertain · change visible. Avoid sending twice.",
            YELLOW,
            "r check only · Esc return",
        ),
        Step::Result(Outcome::Uncertain(Some(false))) => (
            "Write uncertain · change not visible yet. Check before retrying.",
            YELLOW,
            "r check only · Esc return",
        ),
    };
    frame.render_widget(
        Paragraph::new(message)
            .style(Style::default().fg(color).bold())
            .wrap(Wrap { trim: true }),
        notice,
    );
    frame.render_widget(Line::styled(keys, Style::default().fg(INK)), help);
}

fn draw_browser_screen(frame: &mut Frame, app: &mut App, agent: Option<AgentKind>) {
    let page = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(8),
        Constraint::Length(2),
    ])
    .split(frame.area());

    draw_header(frame, page[0], app);

    let (list, detail) = browser_panes(page[1]);
    draw_list(frame, list, app);
    draw_detail(frame, detail, app);
    let (status_area, keybindings_area) = footer_areas(page[2]);
    draw_browser_status(frame, status_area, app);
    draw_keybindings(
        frame,
        keybindings_area,
        keybindings(Screen::Browser, agent, keybindings_area.width),
    );
}

fn draw_issue_screen(frame: &mut Frame, app: &mut App, agent: Option<AgentKind>) {
    let page = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(8),
        Constraint::Length(2),
    ])
    .split(frame.area());
    let issue_id = app.detail.as_ref().map_or("", |issue| issue.id.as_str());
    let loading = if app.loading_detail {
        " · loading…"
    } else {
        ""
    };
    frame.render_widget(
        Paragraph::new(header(
            app,
            Line::from(vec![
                Span::styled(" ◈ BEAD ", Style::default().fg(MAUVE).bold()),
                Span::styled(issue_id.to_owned(), Style::default().fg(INK).bold()),
                Span::styled(loading, Style::default().fg(BLUE)),
                Span::styled(format!("  {}", app.edit_hint()), Style::default().fg(BLUE)),
            ]),
        ))
        .block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(Style::default().fg(SURFACE)),
        ),
        page[0],
    );

    let (body_area, relationships_area) = issue_panes(page[1]);
    let text = app.detail.as_ref().map_or_else(
        || {
            Text::from(Line::styled(
                "No issue selected",
                Style::default().fg(MUTED),
            ))
        },
        issue_text,
    );
    let body_block = panel(" Issue detail ".to_owned());
    let body_inner = body_block.inner(body_area);
    let body_lines = Paragraph::new(text.clone())
        .wrap(Wrap { trim: false })
        .line_count(body_inner.width);
    app.update_issue_scroll_max(
        body_lines
            .saturating_sub(usize::from(body_inner.height))
            .min(usize::from(u16::MAX)) as u16,
    );
    frame.render_widget(
        Paragraph::new(text)
            .block(body_block)
            .wrap(Wrap { trim: false })
            .scroll((app.issue_scroll, 0)),
        body_area,
    );

    let relationship_block = panel(" Relationships ".to_owned());
    let relationship_inner = relationship_block.inner(relationships_area);
    app.update_relationship_viewport(usize::from(relationship_inner.height / 2).max(1));
    let relationships = app.relationships();
    let items: Vec<ListItem> = relationships
        .iter()
        .enumerate()
        .skip(app.relationship_scroll)
        .map(|(index, (direction, related))| {
            let style = if index == app.relationship_index {
                Style::default()
                    .bg(SURFACE)
                    .fg(INK)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(MUTED)
            };
            ListItem::new(vec![
                Line::styled(
                    format!("{} · {}", direction, related.dependency_type),
                    Style::default().fg(BLUE),
                ),
                Line::styled(format!("{}  {}", related.id, related.title), style),
            ])
        })
        .collect();
    let relationship_widget = if items.is_empty() {
        List::new([ListItem::new(Line::styled(
            "No relationships",
            Style::default().fg(MUTED),
        ))])
    } else {
        List::new(items)
    };
    frame.render_widget(
        relationship_widget.block(relationship_block),
        relationships_area,
    );

    let (status_area, keybindings_area) = footer_areas(page[2]);
    let status = if let Some(status) = work_status_line(app) {
        status
    } else if let Some(error) = app.read_error() {
        Line::styled(
            format!(" error · {error} · r retry "),
            Style::default().fg(RED),
        )
    } else if let Some(error) = &app.auto_refresh_error {
        Line::styled(
            format!(" Auto-refresh: {error} · r still refreshes "),
            Style::default().fg(RED),
        )
    } else if let Some(error) = &app.event_refresh_error {
        event_status_line(error)
    } else {
        Line::styled(app.dependency_status(), Style::default().fg(YELLOW))
    };
    frame.render_widget(Paragraph::new(status), status_area);
    draw_keybindings(
        frame,
        keybindings_area,
        keybindings(Screen::Issue, agent, keybindings_area.width),
    );
}

fn draw_update_notice(frame: &mut Frame, state: &UpdateState) {
    if let UpdateState::Available(notice) = state {
        let area = frame.area();
        if area.height >= 3 {
            frame.render_widget(
                Paragraph::new(format!(" u · btui {} available ", notice.available))
                    .style(Style::default().fg(GREEN)),
                Rect::new(area.x, area.y + 1, area.width, 1),
            );
        }
    }
}

fn update_text(state: &UpdateState, cooldown: std::time::Duration) -> Text<'static> {
    let mut lines = vec![Line::from(format!(
        "Installed: {}",
        env!("CARGO_PKG_VERSION")
    ))];
    match state {
        UpdateState::Disabled => {
            lines.push(Line::from(
                "Checks disabled. See docs/vega.md for fork upgrades.",
            ));
            return Text::from(lines);
        }
        UpdateState::Checking => {
            lines.push(Line::from("Checking GitHub for the latest stable release…"))
        }
        UpdateState::UpToDate => lines.push(Line::from("No newer stable release is available.")),
        UpdateState::Available(notice) => {
            lines[0] = Line::from(format!("Installed: {}", notice.installed));
            lines.push(Line::styled(
                format!("Available: {}", notice.available),
                Style::default().fg(GREEN),
            ));
            lines.push(Line::from(notice.url.clone()));
        }
        UpdateState::Failed(error) => {
            lines.push(Line::styled(
                "Update check failed; browsing remains available.",
                Style::default().fg(YELLOW),
            ));
            lines.push(Line::from(error.clone()));
        }
    }
    lines.push(Line::default());
    if !matches!(state, UpdateState::Disabled | UpdateState::Checking) {
        lines.push(Line::from(if cooldown.is_zero() {
            "r checks again".to_owned()
        } else {
            format!(
                "Recheck available in {} min (15 min between attempts).",
                cooldown.as_secs().div_ceil(60)
            )
        }));
    }
    lines.extend([
        Line::from("One startup check; no periodic checks or persistent cache."),
        Line::default(),
        Line::styled("Update manually", Style::default().fg(MAUVE).add_modifier(Modifier::BOLD)),
        Line::from("Releases: https://github.com/AndreasDellrud/beads-tui/releases/latest"),
        Line::from("Binary: download the matching archive and checksum, verify SHA-256, then replace your installed btui after exiting."),
        Line::from("Source: obtain the desired release checkout, then run cargo install --path . --locked there."),
        Line::from("Package manager: use the same manager that installed btui; availability may lag GitHub."),
        Line::from("btui never downloads or installs an update. Disable checks with BTUI_UPDATE_CHECK=0."),
    ]);
    Text::from(lines)
}

fn draw_update_overlay(
    frame: &mut Frame,
    state: &UpdateState,
    cooldown: std::time::Duration,
    scroll: &mut u16,
) {
    let area = frame.area();
    // Keep the information reachable even when the terminal cannot fit the whole panel.
    let width = area.width.min(88);
    let height = area.height.min(24);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    let block = panel(" btui updates ".to_owned());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let [content, help] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
    let paragraph = Paragraph::new(update_text(state, cooldown))
        .style(Style::default().fg(INK))
        .wrap(Wrap { trim: false });
    let max_scroll = paragraph
        .line_count(content.width)
        .saturating_sub(usize::from(content.height))
        .min(usize::from(u16::MAX)) as u16;
    *scroll = (*scroll).min(max_scroll);
    frame.render_widget(paragraph.scroll((*scroll, 0)), content);
    frame.render_widget(
        Paragraph::new(if matches!(state, UpdateState::Disabled) {
            "u/esc close · q quit"
        } else {
            "u/esc close · r recheck · ↑/↓ scroll · q quit"
        })
        .style(Style::default().fg(MUTED)),
        help,
    );
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let count = format!(
        " {}/{} issue{} · {} · {}{} ",
        app.visible.len(),
        app.issues.len(),
        if app.issues.len() == 1 { "" } else { "s" },
        if app.applied_options.view == crate::bd::ListView::Active
            && app
                .applied_filters
                .iter()
                .any(|token| !token.starts_with("id="))
        {
            "custom"
        } else {
            app.applied_options.view.label()
        },
        app.applied_options.sort.label(),
        if app.showing_refresh {
            " · refreshing…"
        } else {
            ""
        }
    );
    let mut spans = vec![
        Span::styled(
            " ◈ ",
            Style::default().fg(MAUVE).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "BEADS",
            Style::default().fg(INK).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  task browser", Style::default().fg(MUTED)),
        Span::styled(count, Style::default().fg(BLUE)),
    ];
    if app.project.is_some() && !app.applied_filters.is_empty() {
        spans.push(Span::styled(
            app.applied_filters.join(" "),
            Style::default().fg(YELLOW),
        ));
    }
    let title = header(app, Line::from(spans));
    frame.render_widget(
        Paragraph::new(title).block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(Style::default().fg(SURFACE)),
        ),
        area,
    );
    if app.project.is_none() && !app.applied_filters.is_empty() && area.height >= 3 {
        let mut summary = Rect::new(area.x, area.y + 1, area.width, 1);
        if let UpdateState::Available(notice) = app.updates.state() {
            let text = if area.width < 36 {
                " u · update".to_owned()
            } else {
                format!(" u · btui {} available ", notice.available)
            };
            let notice = Line::styled(text, Style::default().fg(GREEN));
            let width = (notice.width() as u16).min(area.width);
            summary.width -= width;
            frame.render_widget(notice, Rect::new(summary.right(), summary.y, width, 1));
        }
        frame.render_widget(
            Line::styled(app.applied_filters.join(" "), Style::default().fg(YELLOW)),
            summary,
        );
    }
}

fn draw_list(frame: &mut Frame, area: Rect, app: &mut App) {
    let block = panel(if app.filter.is_empty() {
        " Issues ".to_owned()
    } else {
        format!(" Issues · /{} · x clear ", app.filter)
    });
    let inner = block.inner(area);
    app.update_list_viewport(usize::from(inner.height));
    let selected = app.list_state.selected();
    let items = app
        .visible
        .iter()
        .enumerate()
        .skip(app.list_scroll)
        .map(|(position, index)| {
            let issue = &app.issues[*index];
            let is_selected = Some(position) == selected;
            let selected_style = if is_selected {
                Style::default()
                    .bg(SURFACE)
                    .fg(INK)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(vec![
                Span::styled(if is_selected { "▌" } else { " " }, selected_style),
                Span::styled(
                    format!("P{} ", issue.priority),
                    selected_row_style(priority_style(issue.priority), is_selected),
                ),
                Span::styled(
                    status_symbol(&issue.status),
                    selected_row_style(
                        Style::default().fg(status_color(&issue.status)),
                        is_selected,
                    ),
                ),
                Span::styled(
                    format!(
                        "{} {}  ",
                        match app.blocked(&issue.id) {
                            Some(true) => " !",
                            None => " ?",
                            _ => "",
                        },
                        issue.id
                    ),
                    selected_row_style(Style::default().fg(MUTED), is_selected),
                ),
                Span::styled(&issue.title, selected_style),
            ]))
        });

    frame.render_widget(List::new(items).block(block), area);
}

fn draw_detail(frame: &mut Frame, area: Rect, app: &mut App) {
    let text = match &app.detail {
        Some(issue) => issue_text(issue),
        None if app.read_error().is_some() => Text::from(Line::styled(
            "Beads is unavailable",
            Style::default().fg(RED),
        )),
        None => Text::from(Line::styled(
            "No issues match this view",
            Style::default().fg(MUTED),
        )),
    };
    let block = panel(" Details ".to_owned());
    let inner = block.inner(area);
    let lines = Paragraph::new(text.clone())
        .wrap(Wrap { trim: false })
        .line_count(inner.width);
    app.update_preview_scroll_max(
        lines
            .saturating_sub(usize::from(inner.height))
            .min(usize::from(u16::MAX)) as u16,
    );
    frame.render_widget(
        Paragraph::new(text)
            .block(block)
            .wrap(Wrap { trim: false })
            .scroll((app.preview_scroll, 0)),
        area,
    );
}

pub fn scroll_target(area: Rect, screen: Screen, column: u16, row: u16) -> Option<ScrollPane> {
    let page = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(8),
        Constraint::Length(2),
    ])
    .split(area);
    let position = Position::new(column, row);
    let (first, second) = match screen {
        Screen::Browser => browser_panes(page[1]),
        Screen::Issue => issue_panes(page[1]),
    };
    if first.contains(position) {
        Some(match screen {
            Screen::Browser => ScrollPane::IssueList,
            Screen::Issue => ScrollPane::IssueBody,
        })
    } else if second.contains(position) {
        Some(match screen {
            Screen::Browser => ScrollPane::Preview,
            Screen::Issue => ScrollPane::Relationships,
        })
    } else {
        None
    }
}

fn browser_panes(area: Rect) -> (Rect, Rect) {
    split_panes(area, 42)
}

fn issue_panes(area: Rect) -> (Rect, Rect) {
    split_panes(area, 70)
}

fn split_panes(area: Rect, first_percentage: u16) -> (Rect, Rect) {
    let direction = if area.width >= 100 {
        Direction::Horizontal
    } else {
        Direction::Vertical
    };
    let panes = Layout::default()
        .direction(direction)
        .constraints([
            Constraint::Percentage(first_percentage),
            Constraint::Percentage(100 - first_percentage),
        ])
        .split(area);
    (panes[0], panes[1])
}

fn issue_text(issue: &Issue) -> Text<'static> {
    let mut lines = vec![
        Line::styled(
            issue.title.clone(),
            Style::default().fg(INK).add_modifier(Modifier::BOLD),
        ),
        Line::from(vec![
            Span::styled(
                format!(" {} ", issue.status.replace('_', " ")),
                Style::default()
                    .bg(status_color(&issue.status))
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(
                format!("P{}", issue.priority),
                priority_style(issue.priority),
            ),
            Span::styled(
                format!("  {}  {}", issue.issue_type, issue.id),
                Style::default().fg(MUTED),
            ),
        ]),
        Line::default(),
    ];

    section(&mut lines, "Description", &issue.description);
    section(&mut lines, "Acceptance", &issue.acceptance_criteria);
    section(&mut lines, "Design", &issue.design);
    section(&mut lines, "Notes", &issue.notes);

    if !issue.labels.is_empty() {
        section(&mut lines, "Labels", &issue.labels.join(" · "));
    }
    if !issue.assignee.is_empty() {
        section(&mut lines, "Assignee", &issue.assignee);
    }
    if !issue.owner.is_empty() {
        section(&mut lines, "Owner", &issue.owner);
    }

    if issue.comments.is_empty() {
        lines.push(Line::styled(
            "Comments",
            Style::default().fg(BLUE).add_modifier(Modifier::BOLD),
        ));
        lines.push(Line::styled("No comments", Style::default().fg(MUTED)));
        lines.push(Line::default());
    } else {
        lines.push(Line::styled(
            "Comments",
            Style::default().fg(BLUE).add_modifier(Modifier::BOLD),
        ));
        for comment in &issue.comments {
            lines.push(Line::styled(
                format!("{} · {}", comment.author, comment.created_at),
                Style::default().fg(MUTED),
            ));
            lines.push(Line::raw(comment.text.clone()));
            lines.push(Line::default());
        }
    }

    lines.push(Line::styled(
        format!(
            "{} dependencies · {} dependents · {} comments",
            issue.dependency_count, issue.dependent_count, issue.comment_count
        ),
        Style::default().fg(MUTED),
    ));
    if !issue.updated_at.is_empty() {
        lines.push(Line::styled(
            format!("Updated {}", issue.updated_at),
            Style::default().fg(MUTED),
        ));
    }
    if !issue.created_at.is_empty() {
        lines.push(Line::styled(
            format!("Created {}", issue.created_at),
            Style::default().fg(MUTED),
        ));
    }
    if !issue.closed_at.is_empty() {
        lines.push(Line::styled(
            format!("Closed {}", issue.closed_at),
            Style::default().fg(MUTED),
        ));
    }

    Text::from(lines)
}

fn section(lines: &mut Vec<Line<'static>>, heading: &str, body: &str) {
    if body.trim().is_empty() {
        return;
    }
    lines.push(Line::styled(
        heading.to_owned(),
        Style::default().fg(BLUE).add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::raw(body.to_owned()));
    lines.push(Line::default());
}

fn footer_areas(area: Rect) -> (Rect, Rect) {
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(area);
    (rows[0], rows[1])
}

fn work_status_line(app: &App) -> Option<Line<'static>> {
    let pending = app.pending_work_message();
    let error = app.work_error().map(|error| {
        if app.work_error_count() > 1 {
            format!("{} errors · {error}", app.work_error_count())
        } else {
            error.to_owned()
        }
    });
    let outcome = error.as_deref().or(app.work_message.as_deref());
    let message = match (pending.as_deref(), outcome) {
        (Some(pending), Some(outcome)) => Some(format!("{pending} · {outcome}")),
        (Some(pending), None) => Some(pending.to_owned()),
        (None, Some(outcome)) => Some(outcome.to_owned()),
        (None, None) => None,
    };
    if error.is_some() {
        launch_status_line(None, message.as_deref())
    } else {
        launch_status_line(message.as_deref(), None)
    }
}

fn launch_status_line(message: Option<&str>, error: Option<&str>) -> Option<Line<'static>> {
    if let Some(error) = error {
        Some(Line::from(vec![
            Span::styled(
                " Work error ",
                Style::default()
                    .bg(RED)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {error} · esc dismiss · w retry · shift-w retry here "),
                Style::default().fg(RED),
            ),
        ]))
    } else {
        message.map(|message| {
            Line::from(vec![
                Span::styled(
                    " Work ",
                    Style::default()
                        .bg(GREEN)
                        .fg(Color::Black)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" {message} "), Style::default().fg(GREEN)),
            ])
        })
    }
}

fn event_status_line(error: &str) -> Line<'static> {
    Line::styled(
        format!(" Event feed: {error} · periodic refresh continues "),
        Style::default().fg(RED),
    )
}

fn draw_browser_status(frame: &mut Frame, area: Rect, app: &App) {
    let line = if let Some(status) = work_status_line(app) {
        status
    } else if let Some(error) = app.read_error() {
        Line::from(vec![
            Span::styled(
                " error ",
                Style::default()
                    .bg(RED)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {error}"), Style::default().fg(RED)),
        ])
    } else if let Some(error) = &app.auto_refresh_error {
        Line::from(vec![
            Span::styled(
                " auto-refresh paused ",
                Style::default()
                    .bg(RED)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {error} · r still refreshes "),
                Style::default().fg(RED),
            ),
        ])
    } else if let Some(error) = &app.event_refresh_error {
        event_status_line(error)
    } else if app.filtering {
        Line::from(vec![
            Span::styled(
                " / ",
                Style::default()
                    .bg(MAUVE)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {}_", app.filter), Style::default().fg(INK)),
            Span::styled("   enter accept · esc close", Style::default().fg(MUTED)),
        ])
    } else if app.showing_refresh {
        Line::from(vec![
            Span::styled(
                " refreshing ",
                Style::default()
                    .bg(BLUE)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " bd list is loading in the background · navigation and q remain available ",
                Style::default().fg(MUTED),
            ),
        ])
    } else {
        Line::styled(app.dependency_status(), Style::default().fg(YELLOW))
    };
    frame.render_widget(Paragraph::new(line), area);
}

fn draw_keybindings(frame: &mut Frame, area: Rect, line: Line<'static>) {
    frame.render_widget(Paragraph::new(line), area);
}

// Labels are shared by rendering and hit testing, including Unicode cell widths.
fn controls(
    screen: Screen,
    agent: Option<AgentKind>,
    width: u16,
) -> (Vec<(String, KeyCode)>, &'static str) {
    let compact = width < 190;
    let label = |full: &str, short: &str| {
        if compact {
            short.to_owned()
        } else {
            full.to_owned()
        }
    };
    let mut controls = match screen {
        Screen::Browser => vec![
            (label("enter details", "enter"), KeyCode::Enter),
            ("1 active".into(), KeyCode::Char('1')),
            ("2 ready".into(), KeyCode::Char('2')),
            ("3 closed".into(), KeyCode::Char('3')),
            ("s sort".into(), KeyCode::Char('s')),
            ("f filters".into(), KeyCode::Char('f')),
            (label("/ filter", "/ find"), KeyCode::Char('/')),
            ("x clear".into(), KeyCode::Char('x')),
        ],
        Screen::Issue => vec![
            ("esc back".into(), KeyCode::Esc),
            ("enter follow".into(), KeyCode::Enter),
            ("tab next".into(), KeyCode::Tab),
            ("shift-tab previous".into(), KeyCode::BackTab),
        ],
    };
    controls.extend([
        ("y why".into(), KeyCode::Char('y')),
        ("t tree".into(), KeyCode::Char('t')),
        (label("h history", "h hist"), KeyCode::Char('h')),
    ]);
    if let Some(kind) = agent {
        let agent = match kind {
            AgentKind::Claude if compact => "Claude",
            _ => kind.display_name(),
        };
        controls.extend([
            (
                if compact {
                    format!("w {agent}")
                } else {
                    format!("w start {agent}")
                },
                KeyCode::Char('w'),
            ),
            (label("a/A agent", "a/A"), KeyCode::Char('a')),
        ]);
    }
    controls.extend([
        (label("r refresh", "r load"), KeyCode::Char('r')),
        ("q quit".into(), KeyCode::Char('q')),
        (label("u updates", "u info"), KeyCode::Char('u')),
    ]);
    (controls, if compact { " " } else { "   " })
}

fn keybindings(screen: Screen, agent: Option<AgentKind>, width: u16) -> Line<'static> {
    let (controls, gap) = controls(screen, agent, width);
    let mut spans = vec![Span::raw(" ")];
    for (index, (label, _)) in controls.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw(gap));
        }
        spans.push(Span::raw(label));
    }
    Line::from(spans).style(Style::default().fg(MUTED))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickTarget {
    Issue(usize),
    Relationship(usize),
    Key(KeyCode),
}

pub fn click_target(
    area: Rect,
    app: &App,
    agent: Option<AgentKind>,
    column: u16,
    row: u16,
) -> Option<ClickTarget> {
    let page = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(8),
        Constraint::Length(2),
    ])
    .split(area);
    if app.project.is_some()
        && row == area.y
        && area.width >= PROJECT_KEY.len() as u16
        && (area.x..area.x + PROJECT_KEY.len() as u16).contains(&column)
    {
        return Some(ClickTarget::Key(KeyCode::Char('p')));
    }
    let start = area.x.saturating_add(PROJECT_KEY.len() as u16);
    let end = start.saturating_add(WORK_KEY.len() as u16);
    if app.project.is_some()
        && row == area.y
        && area.right() >= end
        && (start..end).contains(&column)
    {
        return Some(ClickTarget::Key(KeyCode::Char('w')));
    }
    let position = Position::new(column, row);
    let (_, footer) = footer_areas(page[2]);
    if footer.contains(position) {
        let mut x = footer.x.saturating_add(1);
        let (controls, gap) = controls(app.screen, agent, footer.width);
        for (label, key) in controls {
            let width = Span::raw(label).width() as u16;
            let end = x.saturating_add(width);
            // A clipped control must not activate a partially hidden action.
            if end <= footer.right() && column >= x && column < end {
                return Some(ClickTarget::Key(key));
            }
            x = end.saturating_add(gap.len() as u16);
        }
        return None;
    }
    let (pane, offset, count, height) = match app.screen {
        Screen::Browser => (
            browser_panes(page[1]).0,
            app.list_scroll,
            app.visible.len(),
            1,
        ),
        Screen::Issue => (
            issue_panes(page[1]).1,
            app.relationship_scroll,
            app.relationships().len(),
            2,
        ),
    };
    let inner = panel(String::new()).inner(pane);
    if !inner.contains(position) {
        return None;
    }
    let visible_row = (row - inner.y) / height;
    if visible_row >= inner.height / height {
        return None;
    }
    let index = offset + usize::from(visible_row);
    if index >= count {
        return None;
    }
    Some(match app.screen {
        Screen::Browser => ClickTarget::Issue(index),
        Screen::Issue => ClickTarget::Relationship(index),
    })
}

fn panel(title: String) -> Block<'static> {
    Block::bordered()
        .title(title)
        .title_style(Style::default().fg(MAUVE).add_modifier(Modifier::BOLD))
        .border_style(Style::default().fg(SURFACE))
        .padding(Padding::horizontal(1))
}

fn status_symbol(status: &str) -> &'static str {
    match status {
        "in_progress" => "◆",
        "blocked" => "■",
        "closed" => "✓",
        "deferred" => "◷",
        _ => "●",
    }
}

fn status_color(status: &str) -> Color {
    match status {
        "in_progress" => BLUE,
        "blocked" => RED,
        "closed" => GREEN,
        "deferred" => MUTED,
        _ => YELLOW,
    }
}

fn priority_style(priority: u8) -> Style {
    let color = match priority {
        0 => RED,
        1 => Color::Rgb(250, 179, 135),
        2 => YELLOW,
        3 => BLUE,
        _ => MUTED,
    };
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

fn selected_row_style(style: Style, selected: bool) -> Style {
    if selected { style.bg(SURFACE) } else { style }
}

fn draw_panel(frame: &mut Frame, panel_state: &crate::app::Panel) {
    use crate::app::Content;
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(2),
    ])
    .areas(frame.area());
    frame.render_widget(Clear, frame.area());
    let mut heading = vec![Line::styled(
        &*panel_state.title,
        Style::default().fg(MAUVE).bold(),
    )];
    if let Content::Why(why) = &panel_state.content {
        heading.push(Line::styled(
            why.summary
                .chars()
                .skip(usize::from(panel_state.horizontal))
                .collect::<String>(),
            Style::default().fg(YELLOW),
        ));
    }
    if let Content::Filters { input, error, .. } = &panel_state.content {
        heading.push(Line::styled(
            format!("> {input}_  {error}"),
            Style::default().fg(YELLOW),
        ));
    }
    if matches!(panel_state.content, Content::History(_)) {
        heading.push(Line::styled(
            "Revision metadata · snapshot contents unavailable from bd",
            Style::default().fg(MUTED),
        ));
    }
    frame.render_widget(Paragraph::new(heading), header);
    let offset = panel_state
        .index
        .saturating_add(1)
        .saturating_sub(body.height.into());
    let rows: Vec<_> = panel_state
        .rows()
        .into_iter()
        .enumerate()
        .skip(offset)
        .take(body.height.into())
        .map(|(i, row)| {
            Line::styled(
                row,
                selected_row_style(Style::default().fg(INK), i == panel_state.index),
            )
        })
        .collect();
    frame.render_widget(
        Paragraph::new(rows).scroll((0, panel_state.horizontal)),
        body,
    );
    frame.render_widget(
        Paragraph::new(format!(
            "Esc back  ↑↓ move  {} {}",
            match (&panel_state.content, &panel_state.action) {
                (Content::Filters { .. }, _) => "",
                (_, None) => "<> pan",
                (Content::Loading(_) | Content::Message(_), _) => "<> pan  r reload",
                _ => "<> pan  Snapshot · r reload",
            },
            panel_state.hint()
        ))
        .wrap(Wrap { trim: true })
        .style(Style::default().fg(BLUE)),
        footer,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_keeps_the_selected_row_in_view_at_both_widths() {
        let panel=crate::app::Panel{
            action:Some(('t',"root".into())),title:"Dependency tree".into(),index:5,horizontal:0,
            content:crate::app::Content::Tree(crate::bd::tree::parse(
                br#"[{"id":"root"},{"id":"a"},{"id":"b"},{"id":"c"},{"id":"d"},{"id":"e","title":"Last child"}]"#,"root").unwrap()),
        };
        for width in [36, 140] {
            let backend = ratatui::backend::TestBackend::new(width, 8);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal.draw(|frame| draw_panel(frame, &panel)).unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains("Last child") && text.contains("Esc back"));
        }
    }

    fn rendered_updates(state: &UpdateState, width: u16, height: u16, scroll: &mut u16) -> String {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                draw_update_overlay(frame, state, std::time::Duration::from_secs(900), scroll)
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn overlay_explains_every_checker_state_without_an_install_action() {
        let cases = [
            (UpdateState::Disabled, "Checks disabled"),
            (UpdateState::Checking, "Checking GitHub"),
            (UpdateState::UpToDate, "No newer stable"),
            (
                UpdateState::Failed("network offline".into()),
                "network offline",
            ),
            (
                UpdateState::Available(crate::update::ReleaseNotice {
                    installed: "0.4.3".into(),
                    available: "0.5.0".into(),
                    url: "https://github.com/AndreasDellrud/beads-tui/releases/tag/v0.5.0".into(),
                }),
                "Available: 0.5.0",
            ),
        ];
        for (state, expected) in cases {
            let text = rendered_updates(&state, 100, 30, &mut 0);
            assert!(text.contains(expected), "missing {expected}");
            assert!(text.contains("Installed:"));
            assert_eq!(
                text.contains("Update manually"),
                state != UpdateState::Disabled
            );
            assert!(text.contains("u/esc close"));
            assert!(!text.contains("press i"));
        }
    }

    #[test]
    fn available_release_link_and_recheck_cooldown_are_visible() {
        let url = "https://github.com/AndreasDellrud/beads-tui/releases/tag/v0.5.0";
        let state = UpdateState::Available(crate::update::ReleaseNotice {
            installed: "0.4.3".into(),
            available: "0.5.0".into(),
            url: url.into(),
        });
        let text = rendered_updates(&state, 100, 30, &mut 0);
        assert!(text.contains(url));
        assert!(text.contains("Recheck available in 15 min"));
    }

    #[test]
    fn short_overlay_scroll_reaches_manual_guidance_and_clamps() {
        let state = UpdateState::Failed("offline".into());
        let mut scroll = u16::MAX;
        let text = rendered_updates(&state, 55, 12, &mut scroll);
        assert!(text.contains("BTUI_UPDATE_CHECK=0"));
        assert!(scroll > 0 && scroll < u16::MAX);
        for (width, height) in [(1, 1), (10, 3), (40, 8)] {
            rendered_updates(&state, width, height, &mut scroll);
        }
    }

    #[test]
    fn only_available_releases_show_a_header_notice() {
        for state in [
            UpdateState::Failed("offline".into()),
            UpdateState::UpToDate,
            UpdateState::Available(crate::update::ReleaseNotice {
                installed: "0.4.3".into(),
                available: "0.5.0".into(),
                url: "https://example.invalid".into(),
            }),
        ] {
            let backend = ratatui::backend::TestBackend::new(70, 20);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| draw_update_notice(frame, &state))
                .unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert_eq!(
                text.contains("u · btui 0.5.0 available"),
                matches!(state, UpdateState::Available(_))
            );
        }
    }

    #[test]
    fn launch_status_is_separate_from_persistent_keybindings() {
        let success = launch_status_line(Some("Started Codex"), None).unwrap();
        let error = launch_status_line(None, Some("could not focus")).unwrap();

        assert!(success.to_string().contains("Started Codex"));
        assert!(error.to_string().contains("esc dismiss"));
        assert!(
            keybindings(Screen::Browser, Some(AgentKind::Claude), 200)
                .to_string()
                .contains("w start Claude Code")
        );
        for screen in [Screen::Browser, Screen::Issue] {
            for width in [100, 200] {
                assert!(
                    controls(screen, None, width)
                        .0
                        .iter()
                        .all(|(_, key)| !matches!(key, KeyCode::Char('w' | 'a')))
                );
            }
        }
        assert!(
            keybindings(Screen::Issue, Some(AgentKind::Codex), 200)
                .to_string()
                .contains("esc back")
        );
    }

    #[test]
    fn footer_rows_stay_inside_short_terminals() {
        let area = Rect::new(0, 0, 60, 1);
        let (status, keybindings) = footer_areas(area);

        assert!(status.bottom() <= area.bottom());
        assert!(keybindings.bottom() <= area.bottom());
    }

    #[test]
    fn mouse_target_tracks_wide_browser_panes() {
        let area = Rect::new(0, 0, 120, 40);

        assert_eq!(
            scroll_target(area, Screen::Browser, 10, 10),
            Some(ScrollPane::IssueList)
        );
        assert_eq!(
            scroll_target(area, Screen::Browser, 100, 10),
            Some(ScrollPane::Preview)
        );
        assert_eq!(scroll_target(area, Screen::Browser, 10, 1), None);
    }

    #[test]
    fn mouse_target_tracks_stacked_narrow_issue_panes() {
        let area = Rect::new(0, 0, 70, 40);

        assert_eq!(
            scroll_target(area, Screen::Issue, 10, 8),
            Some(ScrollPane::IssueBody)
        );
        assert_eq!(
            scroll_target(area, Screen::Issue, 10, 32),
            Some(ScrollPane::Relationships)
        );
    }
}
