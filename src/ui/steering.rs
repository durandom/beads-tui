use super::*;
use crate::{
    app::steering::Work,
    bd::{
        steering::{Board, Policy, Preview, Status, Ticket},
        write::agent_session,
    },
};
use std::time::Instant;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

fn fact(value: &Option<String>) -> &str {
    value
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("unknown")
}
fn entries(values: impl Iterator<Item = String>) -> String {
    let text = values.collect::<Vec<_>>().join(", ");
    if text.is_empty() { "none".into() } else { text }
}
fn list(values: &Option<Vec<String>>) -> String {
    values
        .as_ref()
        .map_or_else(|| "unknown".into(), |items| entries(items.iter().cloned()))
}
fn line(name: &str, value: impl ToString) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{name}  "), Style::default().fg(BLUE)),
        Span::raw(value.to_string().replace(['\n', '\r'], " ")),
    ])
}

fn edited(text: &str) -> String {
    let Ok(at) = OffsetDateTime::parse(text, &Rfc3339) else {
        return "unknown".into();
    };
    let mins = (OffsetDateTime::now_utc() - at).whole_minutes().max(0);
    match mins {
        0..60 => format!("{mins}m ago"),
        60..1440 => format!("{}h ago", mins / 60),
        _ => format!("{}d ago", mins / 1440),
    }
}
fn utc(ms: Option<i64>) -> String {
    ms.and_then(|ms| OffsetDateTime::from_unix_timestamp(ms / 1000).ok())
        .map_or_else(
            || "unknown".into(),
            |d| format!("{} {:02}:{:02} UTC", d.date(), d.hour(), d.minute()),
        )
}

fn unresolved(policy: &Policy) -> Vec<Line<'static>> {
    if !policy.steering_blocked {
        return Vec::new();
    }
    let mut lines = vec![Line::styled(
        "Steering blocked",
        Style::default().fg(RED).bold(),
    )];
    lines.extend(
        policy
            .unresolved_actions
            .iter()
            .map(|u| line(&u.bead, format!("{} · {}", u.outcome, u.id))),
    );
    lines
}

fn card(board: &Board) -> Vec<Line<'static>> {
    let mut lines = if let Some(c) = &board.card {
        vec![
            line("ELI5", &c.eli5),
            line("TLDR", &c.tldr),
            line("Evidence", &c.evidence),
            line("Next decision", &c.next_decision),
            line("Edited", format!("{} · {}", edited(&c.edited_at), c.editor)),
        ]
    } else {
        vec![Line::styled(
            board
                .card_error
                .clone()
                .unwrap_or_else(|| "Project card unknown".into()),
            Style::default().fg(YELLOW),
        )]
    };
    lines.extend([
        line("Tracker", &board.tracker),
        line("Mode", &board.mode),
        line(
            if board.dispatch_stale {
                "Dispatcher stale"
            } else {
                "Last dispatch check"
            },
            utc(board.last_dispatch_success),
        ),
        line("Next check", utc(board.next_check)),
    ]);
    lines.extend(unresolved(&board.policy));
    lines
}

fn title(t: &Ticket) -> String {
    format!(
        "P{} · {} · {}",
        t.priority.map_or_else(|| "?".into(), |n| n.to_string()),
        t.id,
        fact(&t.title)
    )
}
fn detail(t: &Ticket) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::styled(title(t), Style::default().fg(MAUVE).bold()),
        line(
            "Intent",
            format!(
                "{} · from {}",
                fact(&t.effective_intent),
                fact(&t.intent_source)
            ),
        ),
        line(
            "Status",
            format!(
                "{} · {} · owner {}",
                fact(&t.issue_type),
                fact(&t.status),
                fact(&t.owner)
            ),
        ),
        line("Blockers", list(&t.blockers)),
        line("Reasons", list(&t.reasons)),
        line("Selection", list(&t.selection_reasons)),
        line("Branch", fact(&t.branch)),
        line("Head", fact(&t.head)),
        line("Gate", fact(&t.gate_verdict)),
        line("Tested SHA", fact(&t.tested_sha)),
        line("Last action", fact(&t.last_action)),
    ];
    if t.checkpoint_pending == Some(true) {
        lines.push(line("Checkpoint", "pending"));
    }
    lines.extend(unresolved(&t.policy));
    lines.extend(Text::from(fact(&t.description).to_owned()).lines);
    lines
}
fn preview(p: &Preview) -> Vec<Line<'static>> {
    vec![
        Line::styled(
            format!("{:?} · {} · {:?}", p.action, p.bead, p.status),
            Style::default().fg(YELLOW).bold(),
        ),
        line("Project", &p.project),
        line("Remove", entries(p.old_labels.iter().cloned())),
        line("Add", entries(p.new_labels.iter().cloned())),
        line(
            "Affected children",
            entries(p.children.iter().map(|c| c.id.clone())),
        ),
        line(
            "Exclusions",
            entries(
                p.exclusions
                    .iter()
                    .map(|c| format!("{} ({})", c.id, c.reason)),
            ),
        ),
        line(
            "Excluded batches",
            entries(p.batch_exclusions.iter().cloned()),
        ),
        line(
            "Blockers",
            entries(
                p.blockers
                    .iter()
                    .map(|b| format!("{} needs {}", b.id, b.blockers.join(", "))),
            ),
        ),
        line(
            "Running workers",
            entries(
                p.running_workers
                    .iter()
                    .map(|w| format!("{} · {} ({})", w.id, fact(&w.owner), fact(&w.status))),
            ),
        ),
        line(
            "Go restored",
            entries(
                p.reemerging_go
                    .iter()
                    .map(|g| format!("{} from {}", g.id, g.source)),
            ),
        ),
        line(
            "Unresolved",
            entries(
                p.unresolved_actions
                    .iter()
                    .map(|u| format!("{} · {} ({})", u.bead, u.outcome, u.id)),
            ),
        ),
        line("Preview ID", &p.id),
    ]
}

fn lanes(frame: &mut Frame, work: &Work, b: &Board, area: Rect) {
    let [pinned, tabs, rows] = Layout::vertical([
        Constraint::Length(5.min(area.height.saturating_sub(3))),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(Text::from(card(b))), pinned);
    let tabs_line = if tabs.width < 56 {
        let (name, tickets) = b.lanes()[work.lane];
        Line::styled(
            format!(" {} {name} {} · Tab next", work.lane + 1, tickets.len()),
            Style::default().fg(MAUVE).bold(),
        )
    } else {
        Line::from(
            b.lanes()
                .into_iter()
                .enumerate()
                .map(|(i, (label, tickets))| {
                    let style = if work.lane == i {
                        Style::default().bg(MAUVE).fg(Color::Black).bold()
                    } else {
                        Style::default().fg(INK)
                    };
                    Span::styled(format!(" {} {label} {} ", i + 1, tickets.len()), style)
                })
                .collect::<Vec<_>>(),
        )
    };
    frame.render_widget(tabs_line, tabs);
    if work.rows().is_empty() {
        frame.render_widget(
            Line::styled("No tickets here", Style::default().fg(MUTED)),
            rows,
        );
        return;
    }
    let top = (work.index + 1).saturating_sub(rows.height as usize);
    let visible = work
        .rows()
        .iter()
        .enumerate()
        .skip(top)
        .take(rows.height as usize)
        .map(|(i, t)| {
            let text = format!(" {} · {}", fact(&t.effective_intent), title(t));
            if i == work.index {
                Line::styled(text, Style::default().bg(SURFACE).fg(INK).bold())
            } else {
                Line::raw(text)
            }
        });
    frame.render_widget(Paragraph::new(visible.collect::<Text>()), rows);
}

pub(super) fn draw(frame: &mut Frame, work: &mut Work) {
    let now = Instant::now();
    let [header, body, notice, status, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    let age = work.last_good.map_or_else(
        || "no read".into(),
        |t| format!("read {}s ago", now.saturating_duration_since(t).as_secs()),
    );
    let stale = work.stale(now);
    let state = if stale {
        "STALE · "
    } else if work.error.is_some() {
        "Read failed · "
    } else {
        ""
    };
    frame.render_widget(
        Line::styled(
            format!("Work · {state}{age} · {}", work.location.project),
            Style::default()
                .fg(if stale || work.error.is_some() {
                    RED
                } else {
                    MAUVE
                })
                .bold(),
        ),
        header,
    );
    let page = if let Some(p) = &work.preview {
        Some(preview(p))
    } else if let Some(t) = &work.ticket {
        Some(detail(t))
    } else if let Some(b) = &work.board {
        if work.card {
            Some(card(b))
        } else {
            lanes(frame, work, b, body);
            None
        }
    } else {
        None
    };
    if let Some(lines) = page {
        let text = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false });
        let max = text
            .line_count(body.width)
            .saturating_sub(body.height.into())
            .min(u16::MAX as usize) as u16;
        work.scroll = work.scroll.min(max);
        work.reviewed = work.scroll == max && body.width >= 24 && body.height > 0;
        frame.render_widget(text.scroll((work.scroll, 0)), body);
    }
    let disabled = work.disabled(now, agent_session());
    let msg = if !work.notice.is_empty() {
        work.notice.as_str()
    } else if work
        .board
        .as_ref()
        .is_some_and(|b| b.policy.steering_blocked)
    {
        "Steering blocked · v for unresolved actions"
    } else {
        ""
    };
    frame.render_widget(
        Line::styled(
            msg,
            Style::default().fg(if msg.starts_with("Applied") {
                GREEN
            } else {
                YELLOW
            }),
        ),
        notice,
    );
    if let Some(reason) = disabled {
        frame.render_widget(
            Line::styled(
                format!("Controls off · {reason}"),
                Style::default().fg(YELLOW),
            ),
            status,
        );
    }
    let help = if work.mutating() {
        "Please wait"
    } else if let Some(p) = &work.preview {
        if disabled.is_some() || p.status == Status::Conflict {
            "↑↓ review · r refresh · Esc cancel"
        } else if !work.reviewed {
            "↓ read to end or enlarge · Esc cancel"
        } else if p.status == Status::Pending {
            "y retry same ID · r refresh · Esc cancel"
        } else {
            "y confirm · ↑↓ review · Esc cancel"
        }
    } else if work.ticket.is_some() {
        if disabled.is_none() {
            "g Go · h Hold · c Clear · b bead · r refresh · Esc back"
        } else {
            "↑↓ scroll · b bead · r refresh · Esc back"
        }
    } else if work.card {
        "↑↓ scroll · r refresh · Esc back"
    } else if work.board.is_none() {
        "r refresh · Esc back"
    } else if keys.width < 68 {
        "1–4 list · Enter ticket · v card · Esc back"
    } else {
        "1–4 list · ↑↓ select · Enter ticket · v card · r refresh · Esc back"
    };
    frame.render_widget(Line::styled(help, Style::default().fg(BLUE)), keys);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ticket_displays_missing_facts_as_unknown_and_empty_blockers_as_none() {
        let t: Ticket = serde_json::from_value(json!({
            "schema":1,"kind":"TicketV1","id":"demo-1","revision":"rev","blockers":[],
            "effective_intent":"hold","intent_source":"demo-epic","checkpoint_pending":true
        }))
        .unwrap();
        let text = detail(&t)
            .into_iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        for label in [
            "Branch",
            "Head",
            "Gate",
            "Tested SHA",
            "Last action",
            "Selection",
            "Reasons",
        ] {
            assert!(text.contains(&format!("{label}  unknown")));
        }
        assert!(text.contains("Blockers  none"));
        assert!(text.contains("hold · from demo-epic"));
        assert!(text.contains("Checkpoint  pending"));
    }

    #[test]
    fn preview_shows_the_scope_of_an_epic_change() {
        let p: Preview = serde_json::from_value(json!({
            "schema":1,"project":"sample/app","id":"second","bead":"demo","action":"clear",
            "status":"changed","revision":"new","old_labels":["steer:hold"],"new_labels":[],
            "children":[{"id":"child"}],"exclusions":[{"id":"nested","reason":"nested epic"}],
            "batch_exclusions":["batch"],"blockers":[{"id":"child","blockers":["dependency"]}],
            "running_workers":[{"id":"worker","owner":"owner","status":"in_progress"}],
            "reemerging_go":[{"id":"other","source":"earlier"}],
            "unresolved_actions":[{"id":"event","bead":"child","outcome":"pending"}]
        }))
        .unwrap();
        let text = preview(&p)
            .into_iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        for item in [
            "Clear · demo · Changed",
            "sample/app",
            "Remove  steer:hold",
            "Add  none",
            "Affected children  child",
            "nested epic",
            "batch",
            "child needs dependency",
            "worker · owner",
            "other from earlier",
            "pending (event)",
            "Preview ID  second",
        ] {
            assert!(text.contains(item), "{item}");
        }
    }

    #[test]
    fn edit_time_is_not_the_dispatcher_clock() {
        assert_eq!(edited("invalid"), "unknown");
        assert_ne!(edited("2026-01-02T03:04:05Z"), "unknown");
        assert_eq!(utc(None), "unknown");
        assert_eq!(utc(Some(60_000)), "1970-01-01 00:01 UTC");
    }
}
