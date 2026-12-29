use crate::attendance::{AttendanceRecord, overall_summary};
use crate::client::{AumsClient, AumsError};
use crate::config::{
    Config, DashboardCache, detect_campus_from_username, keyring_get_password,
    keyring_save_password, load_dashboard_cache, resolve_campus, save_config,
    save_dashboard_cache,
};
use crate::models::{Assignment, AssignmentBucket, Site};
use crate::schedule::{self, ScheduleState};
use anyhow::Result;
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::{Terminal, TerminalOptions, Viewport};
use std::collections::HashMap;
use std::io::{self, Stdout};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;

const INLINE_HEIGHT: u16 = 9;
const LIST_ROWS: usize = 6;
const BG_TRANSPARENT: Color = Color::Reset;
const BG_SELECTED: Color = Color::Indexed(236);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Pending,
    LateAllowed,
    Overdue,
    Attendance,
    Schedule,
}

impl Tab {
    fn next(self) -> Self {
        match self {
            Self::Pending => Self::LateAllowed,
            Self::LateAllowed => Self::Overdue,
            Self::Overdue => Self::Attendance,
            Self::Attendance => Self::Schedule,
            Self::Schedule => Self::Pending,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::Pending => Self::Schedule,
            Self::LateAllowed => Self::Pending,
            Self::Overdue => Self::LateAllowed,
            Self::Attendance => Self::Overdue,
            Self::Schedule => Self::Attendance,
        }
    }
}

#[derive(Debug, Clone)]
struct AssignmentView {
    course: String,
    title: String,
    time_to_submit: String,
    due_str: String,
    bucket: AssignmentBucket,
}

enum InputMode {
    Normal,
    Username {
        buf: String,
    },
    Campus {
        username: Option<String>,
        buf: String,
    },
    Password {
        username: String,
        campus: String,
        base_url: String,
        buf: String,
    },
    Schedule {
        buf: String,
        enabled: bool,
    },
}

enum WorkerCmd {
    Refresh,
    Login {
        username: String,
        password: String,
        campus: String,
        base_url: String,
    },
    SetCampus {
        campus: String,
        base_url: String,
    },
}

enum TuiMsg {
    Status(String),
    NeedLogin(String),
    Error(String),
    Loaded {
        pending: Vec<AssignmentView>,
        late_ok: Vec<AssignmentView>,
        overdue: Vec<AssignmentView>,
        attendance: Vec<AttendanceRecord>,
        semester: String,
        synced_at: String,
    },
}

struct RawModeGuard;

impl RawModeGuard {
    fn new() -> Result<Self> {
        enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
    }
}

pub async fn run_inline_tui(
    mut config: Config,
    config_path: Option<PathBuf>,
    tz: Tz,
    initial_tab: Tab,
    reuse_only: bool,
) -> Result<()> {
    let _raw_guard = RawModeGuard::new()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal: Terminal<CrosstermBackend<Stdout>> = Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Inline(INLINE_HEIGHT),
        },
    )?;

    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>(8);
    let (msg_tx, mut msg_rx) = mpsc::channel::<TuiMsg>(16);

    let worker_cfg = config.clone();
    let worker_cfg_path = config_path.clone();
    tokio::spawn(async move {
        worker_loop(worker_cfg, worker_cfg_path, tz, reuse_only, cmd_rx, msg_tx).await;
    });

    let _ = cmd_tx.send(WorkerCmd::Refresh).await;

    let mut active_tab = initial_tab;
    let mut indices = [0usize; 5];
    let mut pending: Vec<AssignmentView> = Vec::new();
    let mut late_ok: Vec<AssignmentView> = Vec::new();
    let mut overdue: Vec<AssignmentView> = Vec::new();
    let mut attendance: Vec<AttendanceRecord> = Vec::new();
    let mut semester = String::new();
    let mut sched: ScheduleState = schedule::current_state();
    let mut status_badge = "◌ connecting".to_string();
    let mut error_line: Option<String> = None;

    if let Some(cached) = load_dashboard_cache() {
        let now = Utc::now();
        let site_map: HashMap<String, Site> = cached
            .sites
            .iter()
            .map(|(id, c)| (id.clone(), Site::from_cached(c)))
            .collect();
        let (p, l, o) = bucket_views(&cached.assignments, &site_map, now, tz);
        pending = p;
        late_ok = l;
        overdue = o;
        attendance = cached.attendance;
        semester = cached.semester;
        let cached_at = DateTime::from_timestamp(cached.saved_at, 0)
            .map(|dt| dt.with_timezone(&tz).format("%H:%M").to_string())
            .unwrap_or_else(|| "cached".to_string());
        status_badge = format!("◌ {cached_at} · syncing");
    }
    let mut input_mode = if config.username.is_empty() && !reuse_only {
        InputMode::Username { buf: String::new() }
    } else {
        InputMode::Normal
    };

    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(250));

    loop {
        terminal.draw(|frame| {
            let area = frame.area();
            let width = area.width as usize;

            // Transparent background so terminal opacity/blur shines through
            frame.render_widget(Block::default().style(Style::default().bg(BG_TRANSPARENT)), area);

            let rows = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(LIST_ROWS as u16),
                Constraint::Length(1),
            ])
            .split(area);

            // Row 0: Tabs + Sync Status
            frame.render_widget(
                Paragraph::new(build_tab_line(
                    active_tab,
                    pending.len(),
                    late_ok.len(),
                    overdue.len(),
                    attendance.len(),
                    &semester,
                    &sched,
                    &status_badge,
                    width,
                )),
                rows[0],
            );

            // Row 1: Summary / Input Prompt / Error
            let summary_line = match &input_mode {
                InputMode::Username { buf } => Line::from(vec![
                    Span::styled(" 🔑 Login ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                    Span::styled("· username: ", Style::default().fg(Color::Gray)),
                    Span::styled(format!("{buf}_"), Style::default().fg(Color::Yellow)),
                ]),
                InputMode::Campus { buf, .. } => Line::from(vec![
                    Span::styled(" 🏫 Campus ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                    Span::styled("(am/cb/bl/ch/kh/av or URL): ", Style::default().fg(Color::Gray)),
                    Span::styled(format!("{buf}_"), Style::default().fg(Color::Yellow)),
                ]),
                InputMode::Password { username, campus, buf, .. } => Line::from(vec![
                    Span::styled(
                        format!(" 🔑 {username} ({campus}) "),
                        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("· password: ", Style::default().fg(Color::Gray)),
                    Span::styled(
                        format!("{}_", "•".repeat(buf.len())),
                        Style::default().fg(Color::Yellow),
                    ),
                ]),
                InputMode::Schedule { buf, enabled } => {
                    let state_txt = if *enabled { "enabled" } else { "disabled" };
                    Line::from(vec![
                        Span::styled(" ⏰ Daily Notify ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                        Span::styled(format!("({state_txt}) · time HH:MM: "), Style::default().fg(Color::Gray)),
                        Span::styled(format!("{buf}_"), Style::default().fg(Color::Yellow)),
                    ])
                }
                InputMode::Normal => {
                    if let Some(err) = &error_line {
                        Line::from(Span::styled(
                            truncate(&format!(" ✕ {err}"), width),
                            Style::default().fg(Color::Red),
                        ))
                    } else {
                        build_summary_line(
                            active_tab,
                            &pending,
                            &late_ok,
                            &overdue,
                            &attendance,
                            config.min_attendance,
                            indices[active_tab as usize],
                            width,
                        )
                    }
                }
            };
            frame.render_widget(Paragraph::new(summary_line), rows[1]);

            // Rows 2..8: fzf-style scrollable list
            let list_rows = Layout::vertical(vec![Constraint::Length(1); LIST_ROWS]).split(rows[2]);
            let rendered_rows = build_list_rows(
                active_tab,
                indices[active_tab as usize],
                &pending,
                &late_ok,
                &overdue,
                &attendance,
                &sched,
                config.min_attendance,
                width,
            );
            for (i, row_area) in list_rows.iter().enumerate() {
                if let Some((line, selected)) = rendered_rows.get(i) {
                    let bg = if *selected { BG_SELECTED } else { BG_TRANSPARENT };
                    frame.render_widget(
                        Paragraph::new(line.clone()).style(Style::default().bg(bg)),
                        *row_area,
                    );
                } else {
                    frame.render_widget(Paragraph::new(""), *row_area);
                }
            }

            // Row 8: Minimal contextual footer
            let cur_len = active_len(active_tab, &pending, &late_ok, &overdue, &attendance);
            let hint = match &input_mode {
                InputMode::Normal => {
                    if error_line.is_some() {
                        " r retry · l login · c campus · q quit"
                    } else if active_tab == Tab::Schedule {
                        " ←→ tab · ↑↓ select · enter toggle/edit · q quit"
                    } else if cur_len > 1 {
                        " ←→ tab · ↑↓ select · r sync · c campus · l login · q quit"
                    } else {
                        " ←→ tab · r sync · c campus · l login · q quit"
                    }
                }
                InputMode::Schedule { .. } => " enter enable/save · d disable · esc cancel",
                _ => " enter submit · esc cancel",
            };
            frame.render_widget(
                Paragraph::new(Span::styled(
                    truncate(hint, width),
                    Style::default().fg(Color::DarkGray),
                )),
                rows[3],
            );
        })?;

        tokio::select! {
            _ = tick.tick() => {}
            Some(msg) = msg_rx.recv() => {
                match msg {
                    TuiMsg::Status(s) => status_badge = s,
                    TuiMsg::NeedLogin(reason) => {
                        status_badge = "✕ login".to_string();
                        error_line = Some(reason);
                        if !reuse_only && matches!(input_mode, InputMode::Normal) {
                            input_mode = if config.username.is_empty() {
                                InputMode::Username { buf: String::new() }
                            } else {
                                InputMode::Password {
                                    username: config.username.clone(),
                                    campus: config.campus.clone(),
                                    base_url: config.base_url.clone(),
                                    buf: String::new(),
                                }
                            };
                        }
                    }
                    TuiMsg::Error(err) => {
                        status_badge = "✕ error".to_string();
                        error_line = Some(err);
                    }
                    TuiMsg::Loaded {
                        pending: p,
                        late_ok: l,
                        overdue: o,
                        attendance: a,
                        semester: sem,
                        synced_at,
                    } => {
                        pending = p;
                        late_ok = l;
                        overdue = o;
                        attendance = a;
                        semester = sem;
                        error_line = None;
                        status_badge = format!("● {synced_at}");
                        clamp_indices(&mut indices, pending.len(), late_ok.len(), overdue.len(), attendance.len());
                    }
                }
            }
            Some(Ok(ev)) = events.next() => {
                let Event::Key(key) = ev else { continue; };
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    break;
                }
                match &mut input_mode {
                    InputMode::Username { buf } => match key.code {
                        KeyCode::Esc => input_mode = InputMode::Normal,
                        KeyCode::Backspace => { buf.pop(); }
                        KeyCode::Enter => {
                            let u = buf.trim().to_string();
                            if !u.is_empty() {
                                if let Some((campus, url)) = detect_campus_from_username(&u) {
                                    config.campus = campus.to_string();
                                    config.base_url = url.to_string();
                                    input_mode = InputMode::Password {
                                        username: u,
                                        campus: campus.to_string(),
                                        base_url: url.to_string(),
                                        buf: String::new(),
                                    };
                                } else {
                                    input_mode = InputMode::Campus {
                                        username: Some(u),
                                        buf: config.campus.clone(),
                                    };
                                }
                            }
                        }
                        KeyCode::Char(c) => buf.push(c),
                        _ => {}
                    },
                    InputMode::Campus { username, buf } => match key.code {
                        KeyCode::Esc => input_mode = InputMode::Normal,
                        KeyCode::Backspace => { buf.pop(); }
                        KeyCode::Enter => {
                            let raw = buf.trim();
                            let (campus, base_url) = if raw.is_empty() {
                                (config.campus.clone(), config.base_url.clone())
                            } else {
                                resolve_campus(raw)
                            };
                            config.campus = campus.clone();
                            config.base_url = base_url.clone();
                            if let Some(u) = username.clone() {
                                input_mode = InputMode::Password {
                                    username: u,
                                    campus,
                                    base_url,
                                    buf: String::new(),
                                };
                            } else {
                                input_mode = InputMode::Normal;
                                error_line = None;
                                status_badge = "◌ syncing".to_string();
                                let _ = cmd_tx.send(WorkerCmd::SetCampus { campus, base_url }).await;
                            }
                        }
                        KeyCode::Char(c) => buf.push(c),
                        _ => {}
                    },
                    InputMode::Password { username, campus, base_url, buf } => match key.code {
                        KeyCode::Esc => input_mode = InputMode::Normal,
                        KeyCode::Backspace => { buf.pop(); }
                        KeyCode::Enter => {
                            let u = username.clone();
                            let p = buf.clone();
                            let c = campus.clone();
                            let b = base_url.clone();
                            input_mode = InputMode::Normal;
                            error_line = None;
                            status_badge = "◌ logging in".to_string();
                            let _ = cmd_tx
                                .send(WorkerCmd::Login {
                                    username: u,
                                    password: p,
                                    campus: c,
                                    base_url: b,
                                })
                                .await;
                        }
                        KeyCode::Char(c) => buf.push(c),
                        _ => {}
                    },
                    InputMode::Schedule { buf, .. } => match key.code {
                        KeyCode::Esc => input_mode = InputMode::Normal,
                        KeyCode::Backspace => { buf.pop(); }
                        KeyCode::Char('d') => {
                            if let Err(e) = schedule::disable() {
                                error_line = Some(e.to_string());
                            } else {
                                sched.enabled = false;
                                error_line = None;
                            }
                            input_mode = InputMode::Normal;
                        }
                        KeyCode::Enter => {
                            let t = buf.trim().to_string();
                            let (asg, att) = if sched.enabled {
                                (sched.assignments, sched.attendance)
                            } else {
                                (true, true)
                            };
                            if let Err(e) = schedule::enable(&t, asg, att) {
                                error_line = Some(e.to_string());
                            } else {
                                sched = schedule::current_state();
                                error_line = None;
                            }
                            input_mode = InputMode::Normal;
                        }
                        KeyCode::Char(c) if c.is_ascii_digit() || c == ':' => buf.push(c),
                        _ => {}
                    },
                    InputMode::Normal => match key.code {
                        KeyCode::Char('q') | KeyCode::Esc => break,
                        KeyCode::Tab | KeyCode::Right => active_tab = active_tab.next(),
                        KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => active_tab = active_tab.prev(),
                        KeyCode::Char('1') => active_tab = Tab::Pending,
                        KeyCode::Char('2') => active_tab = Tab::LateAllowed,
                        KeyCode::Char('3') => active_tab = Tab::Overdue,
                        KeyCode::Char('4') => active_tab = Tab::Attendance,
                        KeyCode::Char('5') => active_tab = Tab::Schedule,
                        KeyCode::Enter if active_tab == Tab::Schedule => {
                            error_line = None;
                            let sel = indices[Tab::Schedule as usize];
                            if sel == 0 || sel == 1 {
                                let (next_asg, next_att) = if !sched.enabled {
                                    (sel == 0, sel == 1)
                                } else if sel == 0 {
                                    (!sched.assignments, sched.attendance)
                                } else {
                                    (sched.assignments, !sched.attendance)
                                };
                                if let Err(e) = schedule::enable(&sched.time, next_asg, next_att) {
                                    error_line = Some(e.to_string());
                                } else {
                                    sched = schedule::current_state();
                                }
                            } else {
                                input_mode = InputMode::Schedule {
                                    buf: sched.time.clone(),
                                    enabled: sched.enabled,
                                };
                            }
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            let len = active_len(active_tab, &pending, &late_ok, &overdue, &attendance);
                            if len > 0 {
                                let idx = &mut indices[active_tab as usize];
                                *idx = (*idx + 1) % len;
                            }
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            let len = active_len(active_tab, &pending, &late_ok, &overdue, &attendance);
                            if len > 0 {
                                let idx = &mut indices[active_tab as usize];
                                *idx = if *idx == 0 { len - 1 } else { *idx - 1 };
                            }
                        }
                        KeyCode::Char('r') => {
                            error_line = None;
                            status_badge = "◌ syncing".to_string();
                            let _ = cmd_tx.send(WorkerCmd::Refresh).await;
                        }
                        KeyCode::Char('c') => {
                            error_line = None;
                            input_mode = InputMode::Campus {
                                username: None,
                                buf: config.campus.clone(),
                            };
                        }
                        KeyCode::Char('l') => {
                            error_line = None;
                            input_mode = InputMode::Username {
                                buf: config.username.clone(),
                            };
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    println!();
    Ok(())
}

fn active_len(
    tab: Tab,
    pending: &[AssignmentView],
    late_ok: &[AssignmentView],
    overdue: &[AssignmentView],
    attendance: &[AttendanceRecord],
) -> usize {
    match tab {
        Tab::Pending => pending.len(),
        Tab::LateAllowed => late_ok.len(),
        Tab::Overdue => overdue.len(),
        Tab::Attendance => attendance.len(),
        Tab::Schedule => 3,
    }
}

fn clamp_indices(indices: &mut [usize; 5], p: usize, l: usize, o: usize, a: usize) {
    for (idx, len) in indices.iter_mut().zip([p, l, o, a, 3]) {
        *idx = if len == 0 { 0 } else { (*idx).min(len - 1) };
    }
}

#[allow(clippy::too_many_arguments)]
fn build_tab_line(
    active: Tab,
    p: usize,
    l: usize,
    o: usize,
    a: usize,
    semester: &str,
    sched: &ScheduleState,
    status_badge: &str,
    width: usize,
) -> Line<'static> {
    let att_label = if semester.is_empty() {
        format!("◈ Attendance {a}")
    } else {
        format!("◈ Attendance S{semester}")
    };

    let tab_text = |icon: &str, name: &str, count: usize, is_active: bool| -> String {
        if is_active || count > 0 {
            format!("{icon} {name} {count}")
        } else {
            format!("{icon} {count}")
        }
    };

    let sched_label = if sched.enabled {
        format!("⏰ {}", sched.time)
    } else {
        "⏰ Schedule".to_string()
    };

    let items = [
        (Tab::Pending, tab_text("✦", "Pending", p, active == Tab::Pending), Color::Green),
        (Tab::LateAllowed, tab_text("◷", "Late OK", l, active == Tab::LateAllowed), Color::Yellow),
        (Tab::Overdue, tab_text("✕", "Overdue", o, active == Tab::Overdue), Color::Red),
        (Tab::Attendance, att_label, Color::Cyan),
        (Tab::Schedule, sched_label, Color::Magenta),
    ];

    let mut spans = vec![Span::raw(" ")];
    let mut used = 1usize;
    for (tab, text, color) in items {
        let style = if tab == active {
            Style::default().fg(color).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        used += text.chars().count() + 2;
        spans.push(Span::styled(text, style));
        spans.push(Span::raw("  "));
    }

    let right_len = status_badge.chars().count() + 1;
    if width > used + right_len {
        spans.push(Span::raw(" ".repeat(width - used - right_len)));
    }
    let badge_color = if status_badge.starts_with('●') {
        Color::Green
    } else if status_badge.starts_with('✕') {
        Color::Red
    } else {
        Color::Yellow
    };
    spans.push(Span::styled(format!("{status_badge} "), Style::default().fg(badge_color)));
    Line::from(spans)
}

#[allow(clippy::too_many_arguments)]
fn build_summary_line(
    active: Tab,
    pending: &[AssignmentView],
    late_ok: &[AssignmentView],
    overdue: &[AssignmentView],
    attendance: &[AttendanceRecord],
    min_att: u32,
    selected_idx: usize,
    width: usize,
) -> Line<'static> {
    if active == Tab::Attendance {
        if let Some(overall) = overall_summary(attendance) {
            let pct = overall
                .percent()
                .map(|p| format!("{p:.1}%"))
                .unwrap_or_else(|| "—".to_string());
            let phrase = overall.margin_phrase(min_att);
            let color = if overall.is_below(min_att) {
                Color::Red
            } else {
                Color::Green
            };
            let pos = if attendance.len() > 1 {
                format!(" ({}/{})", selected_idx + 1, attendance.len())
            } else {
                String::new()
            };
            let text = format!(
                " Overall: {}/{} ({pct}) · {phrase} (min {min_att}%){pos}",
                overall.attended.format_compact(),
                overall.total.format_compact()
            );
            return Line::from(Span::styled(
                truncate(&text, width),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ));
        }
        return Line::from(Span::styled(
            " Attendance summary",
            Style::default().fg(Color::DarkGray),
        ));
    }

    let len = active_len(active, pending, late_ok, overdue, attendance);
    let label = match active {
        Tab::Pending => "Upcoming & open assignments",
        Tab::LateAllowed => "Past due · late submission still accepted",
        Tab::Overdue => "Past due · closed",
        Tab::Schedule => "Daily desktop notifications (assignments + attendance)",
        Tab::Attendance => unreachable!(),
    };
    let pos = if len > 0 && active != Tab::Schedule {
        format!(" · {}/{len}", selected_idx + 1)
    } else {
        String::new()
    };
    Line::from(Span::styled(
        truncate(&format!(" {label}{pos}"), width),
        Style::default().fg(Color::Gray),
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_list_rows(
    active: Tab,
    selected_idx: usize,
    pending: &[AssignmentView],
    late_ok: &[AssignmentView],
    overdue: &[AssignmentView],
    attendance: &[AttendanceRecord],
    sched: &ScheduleState,
    min_att: u32,
    width: usize,
) -> Vec<(Line<'static>, bool)> {
    match active {
        Tab::Schedule => {
            let sel0 = selected_idx == 0;
            let sel1 = selected_idx == 1;
            let sel2 = selected_idx == 2;
            let asg_on = sched.enabled && sched.assignments;
            let att_on = sched.enabled && sched.attendance;

            let toggle_row = |sel: bool, label: &str, on: bool| -> Line<'static> {
                Line::from(vec![
                    Span::styled(
                        if sel { " ▸ " } else { "   " },
                        Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("{label} · "), Style::default().fg(Color::Gray)),
                    Span::styled(
                        if on { "enabled" } else { "disabled" },
                        Style::default()
                            .fg(if on { Color::Green } else { Color::Yellow })
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" (enter to toggle)", Style::default().fg(Color::DarkGray)),
                ])
            };

            let row0 = toggle_row(sel0, "✦ Assignments", asg_on);
            let row1 = toggle_row(sel1, "◈ Attendance ", att_on);
            let row2 = Line::from(vec![
                Span::styled(
                    if sel2 { " ▸ " } else { "   " },
                    Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD),
                ),
                Span::styled("◷ Daily time  · ", Style::default().fg(Color::Gray)),
                Span::styled(sched.time.clone(), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                Span::styled(" (enter to edit)", Style::default().fg(Color::DarkGray)),
            ]);
            let row3 = Line::from(Span::styled(
                "   • Uses systemd --user timer + notify-send",
                Style::default().fg(Color::DarkGray),
            ));
            vec![(row0, sel0), (row1, sel1), (row2, sel2), (row3, false)]
        }
        Tab::Pending | Tab::LateAllowed | Tab::Overdue => {
            let list = match active {
                Tab::Pending => pending,
                Tab::LateAllowed => late_ok,
                Tab::Overdue => overdue,
                Tab::Attendance | Tab::Schedule => unreachable!(),
            };
            if list.is_empty() {
                let (msg, color) = match active {
                    Tab::Pending => (" ✓ All clear — no pending assignments", Color::Green),
                    Tab::LateAllowed => (" · No late-submission assignments", Color::DarkGray),
                    Tab::Overdue => (" · No overdue closed assignments", Color::DarkGray),
                    _ => ("", Color::DarkGray),
                };
                return vec![(Line::from(Span::styled(msg, Style::default().fg(color))), false)];
            }

            let start = window_start(selected_idx, list.len(), LIST_ROWS);
            list.iter()
                .enumerate()
                .skip(start)
                .take(LIST_ROWS)
                .map(|(i, item)| {
                    let is_sel = i == selected_idx;
                    let pointer = if is_sel { " ▸ " } else { "   " };
                    let (icon, bucket_color) = match item.bucket {
                        AssignmentBucket::Pending => ("✦", Color::Green),
                        AssignmentBucket::LateAllowed => ("◷", Color::Yellow),
                        AssignmentBucket::Overdue => ("✕", Color::Red),
                        _ => ("·", Color::Gray),
                    };
                    let course_part = format!("{icon} {} · ", item.course);
                    let suffix = format!(" · {} ({})", item.time_to_submit, item.due_str);
                    let avail = width.saturating_sub(
                        pointer.chars().count() + course_part.chars().count() + suffix.chars().count(),
                    );
                    let title = truncate(&item.title, avail);
                    let title_style = if is_sel {
                        Style::default().fg(Color::White).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::Gray)
                    };
                    let line = Line::from(vec![
                        Span::styled(pointer, Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD)),
                        Span::styled(course_part, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                        Span::styled(title, title_style),
                        Span::styled(suffix, Style::default().fg(bucket_color)),
                    ]);
                    (line, is_sel)
                })
                .collect()
        }
        Tab::Attendance => {
            if attendance.is_empty() {
                return vec![(
                    Line::from(Span::styled(" · No attendance records loaded", Style::default().fg(Color::DarkGray))),
                    false,
                )];
            }
            let start = window_start(selected_idx, attendance.len(), LIST_ROWS);
            attendance
                .iter()
                .enumerate()
                .skip(start)
                .take(LIST_ROWS)
                .map(|(i, rec)| {
                    let is_sel = i == selected_idx;
                    let pointer = if is_sel { " ▸ " } else { "   " };
                    let pct = rec
                        .percent()
                        .map(|p| format!("{p:.1}%"))
                        .unwrap_or_else(|| "—".to_string());
                    let margin_color = if !rec.counted() {
                        Color::DarkGray
                    } else if rec.is_below(min_att) {
                        Color::Red
                    } else {
                        Color::Green
                    };
                    let margin = rec.margin_phrase(min_att);
                    let code_part = format!("◈ {} ", rec.code);
                    let stats = format!(
                        " · {}/{} ({pct}) · {margin}",
                        rec.attended.format_compact(),
                        rec.total.format_compact()
                    );
                    let avail = width.saturating_sub(
                        pointer.chars().count() + code_part.chars().count() + stats.chars().count(),
                    );
                    let name = truncate(&rec.name, avail);
                    let name_style = if is_sel {
                        Style::default().fg(Color::White).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::Gray)
                    };
                    let line = Line::from(vec![
                        Span::styled(pointer, Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD)),
                        Span::styled(code_part, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                        Span::styled(name, name_style),
                        Span::styled(stats, Style::default().fg(margin_color)),
                    ]);
                    (line, is_sel)
                })
                .collect()
        }
    }
}

fn window_start(selected: usize, total: usize, height: usize) -> usize {
    if total <= height {
        return 0;
    }
    let half = height / 2;
    selected.saturating_sub(half).min(total - height)
}

fn truncate(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

async fn worker_loop(
    mut config: Config,
    config_path: Option<PathBuf>,
    tz: Tz,
    reuse_only: bool,
    mut cmd_rx: mpsc::Receiver<WorkerCmd>,
    msg_tx: mpsc::Sender<TuiMsg>,
) {
    let Ok(mut client) = AumsClient::new(config.clone()) else {
        let _ = msg_tx.send(TuiMsg::Error("HTTP client init failed".into())).await;
        return;
    };

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            WorkerCmd::SetCampus { campus, base_url } => {
                config.campus = campus;
                config.base_url = base_url;
                let _ = save_config(&config, config_path.as_deref());
                let Ok(new_client) = AumsClient::new(config.clone()) else {
                    let _ = msg_tx.send(TuiMsg::Error("HTTP client init failed".into())).await;
                    continue;
                };
                client = new_client;
                if !reuse_only && let Some(pw) = keyring_get_password(&config.username) {
                    let _ = msg_tx.send(TuiMsg::Status("◌ logging in".into())).await;
                    if let Err(e) = client.login_with_retries(&config.username, &pw, 3).await {
                        let _ = msg_tx.send(TuiMsg::Error(e.to_string())).await;
                        continue;
                    }
                    fetch_and_send(&client, &config, tz, reuse_only, &msg_tx).await;
                } else {
                    let _ = msg_tx.send(TuiMsg::NeedLogin("press l to log in".into())).await;
                }
            }
            WorkerCmd::Login {
                username,
                password,
                campus,
                base_url,
            } => {
                config.username = username.clone();
                config.campus = campus;
                config.base_url = base_url;
                let _ = save_config(&config, config_path.as_deref());
                let _ = keyring_save_password(&username, &password);
                if let Ok(new_client) = AumsClient::new(config.clone()) {
                    client = new_client;
                }
                let _ = msg_tx.send(TuiMsg::Status("◌ logging in".into())).await;
                if let Err(e) = client.login_with_retries(&username, &password, 3).await {
                    let _ = msg_tx.send(TuiMsg::Error(e.to_string())).await;
                    continue;
                }
                fetch_and_send(&client, &config, tz, reuse_only, &msg_tx).await;
            }
            WorkerCmd::Refresh => {
                let _ = msg_tx.send(TuiMsg::Status("◌ checking".into())).await;
                if !client.load_cached_session().await {
                    if reuse_only {
                        let _ = msg_tx
                            .send(TuiMsg::NeedLogin("no cached session (--reuse-only)".into()))
                            .await;
                        continue;
                    }
                    if let Some(pw) = keyring_get_password(&config.username) {
                        let _ = msg_tx.send(TuiMsg::Status("◌ logging in".into())).await;
                        if let Err(e) = client.login_with_retries(&config.username, &pw, 3).await {
                            let _ = msg_tx.send(TuiMsg::Error(e.to_string())).await;
                            continue;
                        }
                    } else {
                        let _ = msg_tx
                            .send(TuiMsg::NeedLogin("press l to log in".into()))
                            .await;
                        continue;
                    }
                }
                fetch_and_send(&client, &config, tz, reuse_only, &msg_tx).await;
            }
        }
    }
}

async fn fetch_and_send(
    client: &AumsClient,
    config: &Config,
    tz: Tz,
    reuse_only: bool,
    msg_tx: &mpsc::Sender<TuiMsg>,
) {
    let _ = msg_tx.send(TuiMsg::Status("◌ syncing".into())).await;
    let now: DateTime<Utc> = Utc::now();

    let (selected, site_map) = match client
        .fetch_assignments_enriched(now, tz, config.lookahead_days, false, None, false)
        .await
    {
        Ok(res) => res,
        Err(e) => {
            let _ = msg_tx.send(TuiMsg::Error(e.to_string())).await;
            return;
        }
    };

    let (pending, late_ok, overdue) = bucket_views(&selected, &site_map, now, tz);

    let (semester, attendance) = match client.get_attendance(None).await {
        Ok(res) => res,
        Err(AumsError::PortalExpired) if !reuse_only => {
            if let Some(pw) = keyring_get_password(&config.username)
                && client.login_with_retries(&config.username, &pw, 3).await.is_ok()
            {
                client.get_attendance(None).await.unwrap_or_default()
            } else {
                (String::new(), Vec::new())
            }
        }
        Err(_) => (String::new(), Vec::new()),
    };

    let cache = DashboardCache {
        saved_at: Utc::now().timestamp(),
        assignments: selected,
        sites: site_map
            .iter()
            .map(|(k, v)| (k.clone(), v.to_cached()))
            .collect(),
        semester: semester.clone(),
        attendance: attendance.clone(),
    };
    let _ = save_dashboard_cache(&cache);

    let synced_at = Utc::now().with_timezone(&tz).format("%H:%M").to_string();
    let _ = msg_tx
        .send(TuiMsg::Loaded {
            pending,
            late_ok,
            overdue,
            attendance,
            semester,
            synced_at,
        })
        .await;
}

fn bucket_views(
    selected: &[Assignment],
    site_map: &HashMap<String, Site>,
    now: DateTime<Utc>,
    tz: Tz,
) -> (Vec<AssignmentView>, Vec<AssignmentView>, Vec<AssignmentView>) {
    let mut pending = Vec::new();
    let mut late_ok = Vec::new();
    let mut overdue = Vec::new();
    for a in selected {
        let view = to_view(a, site_map, now, tz);
        match a.bucket(now) {
            AssignmentBucket::Pending => pending.push(view),
            AssignmentBucket::LateAllowed => late_ok.push(view),
            AssignmentBucket::Overdue => overdue.push(view),
            AssignmentBucket::Submitted | AssignmentBucket::Closed => {}
        }
    }
    (pending, late_ok, overdue)
}

fn to_view(
    a: &Assignment,
    site_map: &HashMap<String, Site>,
    now: DateTime<Utc>,
    tz: Tz,
) -> AssignmentView {
    let course = site_map
        .get(&a.site_id)
        .map(Site::code)
        .unwrap_or(&a.site_id)
        .to_string();
    let due_str = a
        .due_local(tz)
        .map(|d| d.format("%d %b %H:%M").to_string())
        .unwrap_or_else(|| "no due".to_string());
    AssignmentView {
        course,
        title: a.title.clone(),
        time_to_submit: a.time_to_submit(now),
        due_str,
        bucket: a.bucket(now),
    }
}
