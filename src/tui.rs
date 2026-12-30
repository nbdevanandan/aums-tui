use crate::attendance::{AttendanceRecord, overall_summary};
use crate::client::{AumsClient, AumsError};
use crate::config::{
    Config, DashboardCache, detect_campus_from_username, keyring_get_password,
    keyring_save_password, load_dashboard_cache, resolve_campus, save_config, save_dashboard_cache,
};
use crate::grades::{GradesReport, MarksReport};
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
    Marks,
    Grades,
}

impl Tab {
    fn next(self) -> Self {
        match self {
            Self::Pending => Self::LateAllowed,
            Self::LateAllowed => Self::Overdue,
            Self::Overdue => Self::Attendance,
            Self::Attendance => Self::Schedule,
            Self::Schedule => Self::Marks,
            Self::Marks => Self::Grades,
            Self::Grades => Self::Pending,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::Pending => Self::Grades,
            Self::LateAllowed => Self::Pending,
            Self::Overdue => Self::LateAllowed,
            Self::Attendance => Self::Overdue,
            Self::Schedule => Self::Attendance,
            Self::Marks => Self::Schedule,
            Self::Grades => Self::Marks,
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
    Semester {
        tab: Tab,
        buf: String,
    },
}

enum WorkerCmd {
    Refresh,
    LoadAttendance {
        semester: String,
    },
    LoadGrades {
        semester: String,
    },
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
        attendance_semesters: Vec<String>,
        marks: Option<Box<MarksReport>>,
        grades: Option<Box<GradesReport>>,
        grades_semesters: Vec<String>,
        semester: String,
        synced_at: String,
    },
    AttendanceLoaded {
        semester: String,
        records: Vec<AttendanceRecord>,
        synced_at: String,
    },
    GradesLoaded {
        report: Box<GradesReport>,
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
    let mut indices = [0usize; 7];
    let mut pending: Vec<AssignmentView> = Vec::new();
    let mut late_ok: Vec<AssignmentView> = Vec::new();
    let mut overdue: Vec<AssignmentView> = Vec::new();
    let mut attendance: Vec<AttendanceRecord> = Vec::new();
    let mut attendance_semesters: Vec<String> = Vec::new();
    let mut marks: Option<MarksReport> = None;
    let mut grades: Option<GradesReport> = None;
    let mut grades_semesters: Vec<String> = Vec::new();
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
        attendance_semesters = cached.attendance_semesters;
        semester = cached.semester;
        marks = cached.marks;
        grades = cached.grades;
        grades_semesters = cached.grades_semesters;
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
            frame.render_widget(
                Block::default().style(Style::default().bg(BG_TRANSPARENT)),
                area,
            );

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
                    marks_len(marks.as_ref()),
                    grades.as_ref().map_or(0, |report| report.grades.len()),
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
                    Span::styled(
                        " 🔑 Login ",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("· username: ", Style::default().fg(Color::Gray)),
                    Span::styled(format!("{buf}_"), Style::default().fg(Color::Yellow)),
                ]),
                InputMode::Campus { buf, .. } => Line::from(vec![
                    Span::styled(
                        " 🏫 Campus ",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "(am/cb/bl/ch/kh/av or URL): ",
                        Style::default().fg(Color::Gray),
                    ),
                    Span::styled(format!("{buf}_"), Style::default().fg(Color::Yellow)),
                ]),
                InputMode::Password {
                    username,
                    campus,
                    buf,
                    ..
                } => Line::from(vec![
                    Span::styled(
                        format!(" 🔑 {username} ({campus}) "),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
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
                        Span::styled(
                            " ⏰ Daily Notify ",
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("({state_txt}) · time HH:MM: "),
                            Style::default().fg(Color::Gray),
                        ),
                        Span::styled(format!("{buf}_"), Style::default().fg(Color::Yellow)),
                    ])
                }
                InputMode::Semester { tab, buf } => {
                    let (label, current, options) = match tab {
                        Tab::Attendance => (
                            "Attendance",
                            semester.as_str(),
                            attendance_semesters.as_slice(),
                        ),
                        Tab::Grades => (
                            "Grades",
                            grades
                                .as_ref()
                                .map_or("", |report| report.semester.as_str()),
                            grades_semesters.as_slice(),
                        ),
                        _ => ("Semester", "", &[][..]),
                    };
                    let current_txt = if current.is_empty() {
                        String::new()
                    } else {
                        format!(" · current {current}")
                    };
                    Line::from(vec![
                        Span::styled(
                            format!(" ◈ {label} "),
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("semester [{}{current_txt}]: ", options.join(",")),
                            Style::default().fg(Color::Gray),
                        ),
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
                            &attendance_semesters,
                            &semester,
                            marks.as_ref(),
                            grades.as_ref(),
                            &grades_semesters,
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
                marks.as_ref(),
                grades.as_ref(),
                &sched,
                config.min_attendance,
                width,
            );
            for (i, row_area) in list_rows.iter().enumerate() {
                if let Some((line, selected)) = rendered_rows.get(i) {
                    let bg = if *selected {
                        BG_SELECTED
                    } else {
                        BG_TRANSPARENT
                    };
                    frame.render_widget(
                        Paragraph::new(line.clone()).style(Style::default().bg(bg)),
                        *row_area,
                    );
                } else {
                    frame.render_widget(Paragraph::new(""), *row_area);
                }
            }

            // Row 8: Minimal contextual footer
            let cur_len = active_len(
                active_tab,
                &pending,
                &late_ok,
                &overdue,
                &attendance,
                marks.as_ref(),
                grades.as_ref(),
            );
            let semester_hint = match active_tab {
                Tab::Attendance if attendance_semesters.len() > 1 => " · s semester",
                Tab::Grades if grades_semesters.len() > 1 => " · s semester",
                _ => "",
            };
            let hint = match &input_mode {
                InputMode::Normal => {
                    if error_line.is_some() {
                        " r retry · l login · c campus · q quit".to_string()
                    } else if active_tab == Tab::Schedule {
                        " ←→ tab · ↑↓ select · enter toggle/edit · q quit".to_string()
                    } else if cur_len > 1 {
                        format!(
                            " ←→ tab · ↑↓ select{semester_hint} · r sync · c campus · l login · q quit"
                        )
                    } else {
                        format!(" ←→ tab{semester_hint} · r sync · c campus · l login · q quit")
                    }
                }
                InputMode::Schedule { .. } => {
                    " enter enable/save · d disable · esc cancel".to_string()
                }
                InputMode::Semester { .. } => {
                    " enter switch semester · esc cancel".to_string()
                }
                _ => " enter submit · esc cancel".to_string(),
            };
            frame.render_widget(
                Paragraph::new(Span::styled(
                    truncate(&hint, width),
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
                        attendance_semesters: att_sems,
                        marks: m,
                        grades: g,
                        grades_semesters: grade_sems,
                        semester: sem,
                        synced_at,
                    } => {
                        pending = p;
                        late_ok = l;
                        overdue = o;
                        attendance = a;
                        attendance_semesters = att_sems;
                        marks = m.map(|report| *report);
                        grades = g.map(|report| *report);
                        grades_semesters = grade_sems;
                        semester = sem;
                        error_line = None;
                        status_badge = format!("● {synced_at}");
                        clamp_indices(
                            &mut indices,
                            pending.len(),
                            late_ok.len(),
                            overdue.len(),
                            attendance.len(),
                            marks_len(marks.as_ref()),
                            grades.as_ref().map_or(0, |report| report.grades.len()),
                        );
                    }
                    TuiMsg::AttendanceLoaded {
                        semester: sem,
                        records: a,
                        synced_at,
                    } => {
                        semester = sem;
                        attendance = a;
                        indices[Tab::Attendance as usize] = 0;
                        error_line = None;
                        status_badge = format!("● {synced_at}");
                    }
                    TuiMsg::GradesLoaded {
                        report,
                        synced_at,
                    } => {
                        grades = Some(*report);
                        indices[Tab::Grades as usize] = 0;
                        error_line = None;
                        status_badge = format!("● {synced_at}");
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
                    InputMode::Semester { tab, buf } => match key.code {
                        KeyCode::Esc => input_mode = InputMode::Normal,
                        KeyCode::Backspace => { buf.pop(); }
                        KeyCode::Enter => {
                            let wanted = buf.trim().to_string();
                            let target_tab = *tab;
                            input_mode = InputMode::Normal;
                            if !wanted.is_empty() {
                                let options = match target_tab {
                                    Tab::Attendance => attendance_semesters.clone(),
                                    Tab::Grades => grades_semesters.clone(),
                                    _ => Vec::new(),
                                };
                                if options.iter().any(|label| label == &wanted) {
                                    error_line = None;
                                    status_badge = "◌ syncing".to_string();
                                    let cmd = match target_tab {
                                        Tab::Attendance => {
                                            WorkerCmd::LoadAttendance { semester: wanted }
                                        }
                                        Tab::Grades => WorkerCmd::LoadGrades { semester: wanted },
                                        _ => unreachable!(),
                                    };
                                    let _ = cmd_tx.send(cmd).await;
                                } else {
                                    error_line = Some(format!(
                                        "Unknown semester {wanted:?}. Available: {}",
                                        options.join(", ")
                                    ));
                                }
                            }
                        }
                        KeyCode::Char(c) if c.is_ascii_alphanumeric() => buf.push(c),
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
                        KeyCode::Char('6') => active_tab = Tab::Marks,
                        KeyCode::Char('7') => active_tab = Tab::Grades,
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
                            let len = active_len(
                                active_tab,
                                &pending,
                                &late_ok,
                                &overdue,
                                &attendance,
                                marks.as_ref(),
                                grades.as_ref(),
                            );
                            if len > 0 {
                                let idx = &mut indices[active_tab as usize];
                                *idx = (*idx + 1) % len;
                            }
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            let len = active_len(
                                active_tab,
                                &pending,
                                &late_ok,
                                &overdue,
                                &attendance,
                                marks.as_ref(),
                                grades.as_ref(),
                            );
                            if len > 0 {
                                let idx = &mut indices[active_tab as usize];
                                *idx = if *idx == 0 { len - 1 } else { *idx - 1 };
                            }
                        }
                        KeyCode::Char(c @ ('[' | ']'))
                            if matches!(active_tab, Tab::Attendance | Tab::Grades) =>
                        {
                            let delta = if c == '[' { -1 } else { 1 };
                            let target = {
                                let current_grades = grades
                                    .as_ref()
                                    .map_or("", |report| report.semester.as_str());
                                let (options, current) = match active_tab {
                                    Tab::Attendance => (&attendance_semesters, semester.as_str()),
                                    Tab::Grades => (&grades_semesters, current_grades),
                                    _ => unreachable!(),
                                };
                                neighbor_semester(options, current, delta)
                            };
                            if let Some(target) = target {
                                error_line = None;
                                status_badge = "◌ syncing".to_string();
                                let cmd = match active_tab {
                                    Tab::Attendance => {
                                        WorkerCmd::LoadAttendance { semester: target }
                                    }
                                    Tab::Grades => WorkerCmd::LoadGrades { semester: target },
                                    _ => unreachable!(),
                                };
                                let _ = cmd_tx.send(cmd).await;
                            }
                        }
                        KeyCode::Char('s')
                            if matches!(active_tab, Tab::Attendance | Tab::Grades) =>
                        {
                            let has_options = match active_tab {
                                Tab::Attendance => attendance_semesters.len() > 1,
                                Tab::Grades => grades_semesters.len() > 1,
                                _ => false,
                            };
                            if has_options {
                                error_line = None;
                                input_mode = InputMode::Semester {
                                    tab: active_tab,
                                    buf: String::new(),
                                };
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

fn marks_len(report: Option<&MarksReport>) -> usize {
    report.map_or(0, |report| {
        report
            .rows
            .iter()
            .map(|row| row.values.iter().filter(|value| value.is_some()).count())
            .sum()
    })
}

fn active_len(
    tab: Tab,
    pending: &[AssignmentView],
    late_ok: &[AssignmentView],
    overdue: &[AssignmentView],
    attendance: &[AttendanceRecord],
    marks: Option<&MarksReport>,
    grades: Option<&GradesReport>,
) -> usize {
    match tab {
        Tab::Pending => pending.len(),
        Tab::LateAllowed => late_ok.len(),
        Tab::Overdue => overdue.len(),
        Tab::Attendance => attendance.len(),
        Tab::Schedule => 3,
        Tab::Marks => marks_len(marks),
        Tab::Grades => grades.map_or(0, |report| report.grades.len()),
    }
}

fn clamp_indices(
    indices: &mut [usize; 7],
    p: usize,
    l: usize,
    o: usize,
    a: usize,
    m: usize,
    g: usize,
) {
    for (idx, len) in indices.iter_mut().zip([p, l, o, a, 3, m, g]) {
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
    marks_count: usize,
    grades_count: usize,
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
    let marks_label = tab_text("▤", "Marks", marks_count, active == Tab::Marks);
    let grades_label = tab_text("✎", "Grades", grades_count, active == Tab::Grades);

    let full_items = vec![
        (
            Tab::Pending,
            tab_text("✦", "Pending", p, active == Tab::Pending),
            Color::Green,
        ),
        (
            Tab::LateAllowed,
            tab_text("◷", "Late OK", l, active == Tab::LateAllowed),
            Color::Yellow,
        ),
        (
            Tab::Overdue,
            tab_text("✕", "Overdue", o, active == Tab::Overdue),
            Color::Red,
        ),
        (Tab::Attendance, att_label, Color::Cyan),
        (Tab::Schedule, sched_label, Color::Magenta),
        (Tab::Marks, marks_label, Color::LightBlue),
        (Tab::Grades, grades_label, Color::LightCyan),
    ];
    let compact_items = vec![
        (Tab::Pending, format!("✦{p}"), Color::Green),
        (Tab::LateAllowed, format!("◷{l}"), Color::Yellow),
        (Tab::Overdue, format!("✕{o}"), Color::Red),
        (
            Tab::Attendance,
            if semester.is_empty() {
                format!("◈{a}")
            } else {
                format!("◈S{semester}")
            },
            Color::Cyan,
        ),
        (
            Tab::Schedule,
            if sched.enabled {
                format!("⏰{}", sched.time)
            } else {
                "⏰".to_string()
            },
            Color::Magenta,
        ),
        (Tab::Marks, format!("▤{marks_count}"), Color::LightBlue),
        (Tab::Grades, format!("✎{grades_count}"), Color::LightCyan),
    ];
    let used_for = |items: &[(Tab, String, Color)]| -> usize {
        1 + items
            .iter()
            .map(|(_, text, _)| text.chars().count() + 2)
            .sum::<usize>()
    };
    let right_len = status_badge.chars().count() + 1;
    let items = if used_for(&full_items) + right_len <= width {
        full_items
    } else {
        compact_items
    };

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
    spans.push(Span::styled(
        format!("{status_badge} "),
        Style::default().fg(badge_color),
    ));
    Line::from(spans)
}

#[allow(clippy::too_many_arguments)]
fn build_summary_line(
    active: Tab,
    pending: &[AssignmentView],
    late_ok: &[AssignmentView],
    overdue: &[AssignmentView],
    attendance: &[AttendanceRecord],
    attendance_semesters: &[String],
    attendance_semester: &str,
    marks: Option<&MarksReport>,
    grades: Option<&GradesReport>,
    grades_semesters: &[String],
    min_att: u32,
    selected_idx: usize,
    width: usize,
) -> Line<'static> {
    if active == Tab::Marks {
        let Some(report) = marks else {
            return Line::from(Span::styled(
                " Marks · loading",
                Style::default().fg(Color::DarkGray),
            ));
        };
        let total = marks_len(Some(report));
        let mut text = if report.semester.is_empty() {
            " Marks".to_string()
        } else {
            format!(" Marks · Semester {}", report.semester)
        };
        if total == 0 {
            text.push_str(" · no published marks");
        } else {
            let pos = if total > 1 {
                format!(" ({}/{total})", selected_idx + 1)
            } else {
                String::new()
            };
            text.push_str(&format!(" · {total} entries{pos}"));
        }
        return Line::from(Span::styled(
            truncate(&text, width),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if active == Tab::Grades {
        let Some(report) = grades else {
            return Line::from(Span::styled(
                " Grades · loading",
                Style::default().fg(Color::DarkGray),
            ));
        };
        let mut text = if report.semester.is_empty() {
            " Grades".to_string()
        } else if let Some(progress) = semester_progress(grades_semesters, &report.semester) {
            format!(" Grades · Semester {} ({progress})", report.semester)
        } else {
            format!(" Grades · Semester {}", report.semester)
        };
        if let Some(sgpa) = &report.sgpa {
            text.push_str(&format!(" · SGPA {sgpa}"));
        }
        if let Some(cgpa) = &report.cgpa {
            text.push_str(&format!(" · CGPA {cgpa}"));
        }
        if report.grades.is_empty() {
            text.push_str(" · no published grades");
        } else {
            let pos = if report.grades.len() > 1 {
                format!(" ({}/{})", selected_idx + 1, report.grades.len())
            } else {
                String::new()
            };
            text.push_str(&format!(" · {} courses{pos}", report.grades.len()));
        }
        return Line::from(Span::styled(
            truncate(&text, width),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
    }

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
            let semester_prefix = if attendance_semester.is_empty() {
                String::new()
            } else if let Some(progress) =
                semester_progress(attendance_semesters, attendance_semester)
            {
                format!(" Semester {attendance_semester} ({progress}) ·")
            } else {
                format!(" Semester {attendance_semester} ·")
            };
            let text = format!(
                "{semester_prefix} Overall: {}/{} ({pct}) · {phrase} (min {min_att}%){pos}",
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

    let len = active_len(active, pending, late_ok, overdue, attendance, marks, grades);
    let label = match active {
        Tab::Pending => "Upcoming & open assignments",
        Tab::LateAllowed => "Past due · late submission still accepted",
        Tab::Overdue => "Past due · closed",
        Tab::Schedule => "Daily desktop notifications (assignments + attendance)",
        Tab::Attendance | Tab::Marks | Tab::Grades => unreachable!(),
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
    marks: Option<&MarksReport>,
    grades: Option<&GradesReport>,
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
                        Style::default()
                            .fg(Color::Magenta)
                            .add_modifier(Modifier::BOLD),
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
                    Style::default()
                        .fg(Color::Magenta)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("◷ Daily time  · ", Style::default().fg(Color::Gray)),
                Span::styled(
                    sched.time.clone(),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" (enter to edit)", Style::default().fg(Color::DarkGray)),
            ]);
            vec![(row0, sel0), (row1, sel1), (row2, sel2)]
        }
        Tab::Pending | Tab::LateAllowed | Tab::Overdue => {
            let list = match active {
                Tab::Pending => pending,
                Tab::LateAllowed => late_ok,
                Tab::Overdue => overdue,
                Tab::Attendance | Tab::Schedule | Tab::Marks | Tab::Grades => unreachable!(),
            };
            if list.is_empty() {
                let (msg, color) = match active {
                    Tab::Pending => (" ✓ All clear — no pending assignments", Color::Green),
                    Tab::LateAllowed => (" · No late-submission assignments", Color::DarkGray),
                    Tab::Overdue => (" · No overdue closed assignments", Color::DarkGray),
                    _ => ("", Color::DarkGray),
                };
                return vec![(
                    Line::from(Span::styled(msg, Style::default().fg(color))),
                    false,
                )];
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
                        pointer.chars().count()
                            + course_part.chars().count()
                            + suffix.chars().count(),
                    );
                    let title = truncate(&item.title, avail);
                    let title_style = if is_sel {
                        Style::default()
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::Gray)
                    };
                    let line = Line::from(vec![
                        Span::styled(
                            pointer,
                            Style::default()
                                .fg(Color::Magenta)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            course_part,
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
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
                    Line::from(Span::styled(
                        " · No attendance records loaded",
                        Style::default().fg(Color::DarkGray),
                    )),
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
                        Style::default()
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::Gray)
                    };
                    let line = Line::from(vec![
                        Span::styled(
                            pointer,
                            Style::default()
                                .fg(Color::Magenta)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            code_part,
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(name, name_style),
                        Span::styled(stats, Style::default().fg(margin_color)),
                    ]);
                    (line, is_sel)
                })
                .collect()
        }
        Tab::Marks => {
            let Some(report) = marks else {
                return vec![(
                    Line::from(Span::styled(
                        " · Loading marks…",
                        Style::default().fg(Color::DarkGray),
                    )),
                    false,
                )];
            };
            let entries: Vec<(&str, &str, &str, &str, &str)> = report
                .rows
                .iter()
                .flat_map(|row| {
                    row.values
                        .iter()
                        .enumerate()
                        .filter_map(move |(idx, value)| {
                            let value = value.as_deref()?;
                            let course = report.courses.get(idx).map(String::as_str).unwrap_or("—");
                            Some((
                                course,
                                row.exam.as_str(),
                                row.period.as_str(),
                                row.exam_type.as_str(),
                                value,
                            ))
                        })
                })
                .collect();
            if entries.is_empty() {
                return vec![(
                    Line::from(Span::styled(
                        " · No published marks for this semester",
                        Style::default().fg(Color::DarkGray),
                    )),
                    false,
                )];
            }
            let start = window_start(selected_idx, entries.len(), LIST_ROWS);
            entries
                .iter()
                .enumerate()
                .skip(start)
                .take(LIST_ROWS)
                .map(|(i, entry)| {
                    let (course, exam, period, exam_type, value) = *entry;
                    let is_sel = i == selected_idx;
                    let pointer = if is_sel { " ▸ " } else { "   " };
                    let course_part = format!("▤ {course} · ");
                    let details = if exam_type.is_empty() {
                        format!("{exam} ({period})")
                    } else if period.is_empty() {
                        format!("{exam} · {exam_type}")
                    } else {
                        format!("{exam} · {exam_type} ({period})")
                    };
                    let suffix = format!(" · {value}");
                    let avail = width.saturating_sub(
                        pointer.chars().count()
                            + course_part.chars().count()
                            + suffix.chars().count(),
                    );
                    let title = truncate(&details, avail);
                    let title_style = if is_sel {
                        Style::default()
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::Gray)
                    };
                    let value_color = if value == "NP" {
                        Color::Yellow
                    } else {
                        Color::Green
                    };
                    let line = Line::from(vec![
                        Span::styled(
                            pointer,
                            Style::default()
                                .fg(Color::Magenta)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            course_part,
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(title, title_style),
                        Span::styled(
                            suffix,
                            Style::default()
                                .fg(value_color)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]);
                    (line, is_sel)
                })
                .collect()
        }
        Tab::Grades => {
            let Some(report) = grades else {
                return vec![(
                    Line::from(Span::styled(
                        " · Loading grades…",
                        Style::default().fg(Color::DarkGray),
                    )),
                    false,
                )];
            };
            if report.grades.is_empty() {
                return vec![(
                    Line::from(Span::styled(
                        " · No published grades for this semester",
                        Style::default().fg(Color::DarkGray),
                    )),
                    false,
                )];
            }
            let start = window_start(selected_idx, report.grades.len(), LIST_ROWS);
            report
                .grades
                .iter()
                .enumerate()
                .skip(start)
                .take(LIST_ROWS)
                .map(|(i, rec)| {
                    let is_sel = i == selected_idx;
                    let pointer = if is_sel { " ▸ " } else { "   " };
                    let grade = if rec.grade.is_empty() {
                        "—"
                    } else {
                        rec.grade.as_str()
                    };
                    let grade_part = format!("✎ {grade} ");
                    let code_part = format!("{} · ", rec.code);
                    let avail = width.saturating_sub(
                        pointer.chars().count()
                            + grade_part.chars().count()
                            + code_part.chars().count(),
                    );
                    let name = truncate(&rec.name, avail);
                    let name_style = if is_sel {
                        Style::default()
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::Gray)
                    };
                    let grade_color = if grade == "F" || grade == "RA" {
                        Color::Red
                    } else {
                        Color::Green
                    };
                    let line = Line::from(vec![
                        Span::styled(
                            pointer,
                            Style::default()
                                .fg(Color::Magenta)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            grade_part,
                            Style::default()
                                .fg(grade_color)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            code_part,
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(name, name_style),
                    ]);
                    (line, is_sel)
                })
                .collect()
        }
    }
}

fn semester_progress(options: &[String], current: &str) -> Option<String> {
    if options.len() <= 1 {
        return None;
    }
    let idx = options.iter().position(|label| label == current)?;
    Some(format!("{}/{}", idx + 1, options.len()))
}

fn neighbor_semester(options: &[String], current: &str, delta: isize) -> Option<String> {
    if options.is_empty() {
        return None;
    }
    let next = match options.iter().position(|label| label == current) {
        Some(idx) => (idx as isize + delta).clamp(0, options.len() as isize - 1) as usize,
        None if delta < 0 => options.len() - 1,
        None => 0,
    };
    let target = &options[next];
    (target != current).then(|| target.clone())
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
        let _ = msg_tx
            .send(TuiMsg::Error("HTTP client init failed".into()))
            .await;
        return;
    };

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            WorkerCmd::SetCampus { campus, base_url } => {
                config.campus = campus;
                config.base_url = base_url;
                let _ = save_config(&config, config_path.as_deref());
                let Ok(new_client) = AumsClient::new(config.clone()) else {
                    let _ = msg_tx
                        .send(TuiMsg::Error("HTTP client init failed".into()))
                        .await;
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
                    let _ = msg_tx
                        .send(TuiMsg::NeedLogin("press l to log in".into()))
                        .await;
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
            WorkerCmd::LoadAttendance { semester } => {
                let _ = msg_tx.send(TuiMsg::Status("◌ syncing".into())).await;
                let result = match client.get_attendance(Some(&semester)).await {
                    Ok(res) => Ok(res),
                    Err(AumsError::PortalExpired) if !reuse_only => {
                        if let Some(pw) = keyring_get_password(&config.username)
                            && client
                                .login_with_retries(&config.username, &pw, 3)
                                .await
                                .is_ok()
                        {
                            client.get_attendance(Some(&semester)).await
                        } else {
                            Err(AumsError::PortalExpired)
                        }
                    }
                    Err(e) => Err(e),
                };
                match result {
                    Ok((sem, records)) => {
                        let synced_at =
                            Utc::now().with_timezone(&tz).format("%H:%M").to_string();
                        let _ = msg_tx
                            .send(TuiMsg::AttendanceLoaded {
                                semester: sem,
                                records,
                                synced_at,
                            })
                            .await;
                    }
                    Err(e) => {
                        let _ = msg_tx.send(TuiMsg::Error(e.to_string())).await;
                    }
                }
            }
            WorkerCmd::LoadGrades { semester } => {
                let _ = msg_tx.send(TuiMsg::Status("◌ syncing".into())).await;
                let result = match client.get_grades(Some(&semester)).await {
                    Ok(report) => Ok(report),
                    Err(AumsError::PortalExpired) if !reuse_only => {
                        if let Some(pw) = keyring_get_password(&config.username)
                            && client
                                .login_with_retries(&config.username, &pw, 3)
                                .await
                                .is_ok()
                        {
                            client.get_grades(Some(&semester)).await
                        } else {
                            Err(AumsError::PortalExpired)
                        }
                    }
                    Err(e) => Err(e),
                };
                match result {
                    Ok(report) => {
                        let synced_at =
                            Utc::now().with_timezone(&tz).format("%H:%M").to_string();
                        let _ = msg_tx
                            .send(TuiMsg::GradesLoaded {
                                report: Box::new(report),
                                synced_at,
                            })
                            .await;
                    }
                    Err(e) => {
                        let _ = msg_tx.send(TuiMsg::Error(e.to_string())).await;
                    }
                }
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

    let (semester, attendance, attendance_semesters) =
        match client.get_attendance_with_semesters(None).await {
            Ok(res) => res,
            Err(AumsError::PortalExpired) if !reuse_only => {
                if let Some(pw) = keyring_get_password(&config.username)
                    && client
                        .login_with_retries(&config.username, &pw, 3)
                        .await
                        .is_ok()
                {
                    client
                        .get_attendance_with_semesters(None)
                        .await
                        .unwrap_or_default()
                } else {
                    (String::new(), Vec::new(), Vec::new())
                }
            }
            Err(_) => (String::new(), Vec::new(), Vec::new()),
        };

    let marks = match client.get_marks().await {
        Ok(report) => Some(report),
        Err(AumsError::PortalExpired) if !reuse_only => {
            if let Some(pw) = keyring_get_password(&config.username)
                && client
                    .login_with_retries(&config.username, &pw, 3)
                    .await
                    .is_ok()
            {
                client.get_marks().await.ok()
            } else {
                None
            }
        }
        Err(_) => None,
    };

    let grades_res = match client.get_grades_with_semesters(None).await {
        Ok(res) => Some(res),
        Err(AumsError::PortalExpired) if !reuse_only => {
            if let Some(pw) = keyring_get_password(&config.username)
                && client
                    .login_with_retries(&config.username, &pw, 3)
                    .await
                    .is_ok()
            {
                client.get_grades_with_semesters(None).await.ok()
            } else {
                None
            }
        }
        Err(_) => None,
    };
    let (grades, grades_semesters) = match grades_res {
        Some((report, sems)) => (Some(report), sems),
        None => (None, Vec::new()),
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
        attendance_semesters: attendance_semesters.clone(),
        marks: marks.clone(),
        grades: grades.clone(),
        grades_semesters: grades_semesters.clone(),
    };
    let _ = save_dashboard_cache(&cache);

    let synced_at = Utc::now().with_timezone(&tz).format("%H:%M").to_string();
    let _ = msg_tx
        .send(TuiMsg::Loaded {
            pending,
            late_ok,
            overdue,
            attendance,
            attendance_semesters,
            marks: marks.map(Box::new),
            grades: grades.map(Box::new),
            grades_semesters,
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
) -> (
    Vec<AssignmentView>,
    Vec<AssignmentView>,
    Vec<AssignmentView>,
) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbor_semester_moves_clamps_and_recovers() {
        let options = vec!["1".to_string(), "2".to_string(), "3".to_string()];
        assert_eq!(neighbor_semester(&options, "3", -1), Some("2".into()));
        assert_eq!(neighbor_semester(&options, "2", 1), Some("3".into()));
        assert_eq!(neighbor_semester(&options, "1", -1), None);
        assert_eq!(neighbor_semester(&options, "3", 1), None);
        assert_eq!(neighbor_semester(&options, "", 1), Some("1".into()));
        assert_eq!(neighbor_semester(&[], "1", -1), None);
    }

    #[test]
    fn semester_progress_reports_position() {
        let options = vec!["1".to_string(), "2".to_string(), "3".to_string()];
        assert_eq!(semester_progress(&options, "2").as_deref(), Some("2/3"));
        assert_eq!(semester_progress(&options, "9"), None);
        assert_eq!(semester_progress(&options[..1], "1"), None);
    }
}
