use crate::attendance::AttendanceRecord;
use crate::client::{AumsClient, AumsError};
use crate::config::{Config, keyring_get_password, keyring_save_password, save_config};
use crate::models::{Assignment, AssignmentBucket, Site};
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
use ratatui::widgets::Paragraph;
use ratatui::{Terminal, TerminalOptions, Viewport};
use std::collections::HashMap;
use std::io::{self, Stdout};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Pending,
    LateAllowed,
    Overdue,
    Attendance,
}

impl Tab {
    fn next(self) -> Self {
        match self {
            Self::Pending => Self::LateAllowed,
            Self::LateAllowed => Self::Overdue,
            Self::Overdue => Self::Attendance,
            Self::Attendance => Self::Pending,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::Pending => Self::Attendance,
            Self::LateAllowed => Self::Pending,
            Self::Overdue => Self::LateAllowed,
            Self::Attendance => Self::Overdue,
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
    Username { buf: String },
    Password { username: String, buf: String },
}

enum WorkerCmd {
    Refresh,
    Login { username: String, password: String },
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
    config: Config,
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
            viewport: Viewport::Inline(3),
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
    let mut indices = [0usize; 4];
    let mut pending: Vec<AssignmentView> = Vec::new();
    let mut late_ok: Vec<AssignmentView> = Vec::new();
    let mut overdue: Vec<AssignmentView> = Vec::new();
    let mut attendance: Vec<AttendanceRecord> = Vec::new();
    let mut semester = String::new();
    let mut status_badge = "◌ connecting".to_string();
    let mut error_line: Option<String> = None;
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
            let rows = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(area);

            frame.render_widget(
                Paragraph::new(build_tab_line(
                    active_tab,
                    pending.len(),
                    late_ok.len(),
                    overdue.len(),
                    attendance.len(),
                    &semester,
                    &status_badge,
                    width,
                )),
                rows[0],
            );

            let line2 = match &input_mode {
                InputMode::Username { buf } => Line::from(vec![
                    Span::styled("🔑 Login ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                    Span::styled("· username: ", Style::default().fg(Color::Gray)),
                    Span::styled(format!("{buf}_"), Style::default().fg(Color::Yellow)),
                ]),
                InputMode::Password { username, buf } => Line::from(vec![
                    Span::styled(
                        format!("🔑 {username} "),
                        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("· password: ", Style::default().fg(Color::Gray)),
                    Span::styled(
                        format!("{}_", "•".repeat(buf.len())),
                        Style::default().fg(Color::Yellow),
                    ),
                ]),
                InputMode::Normal => {
                    if let Some(err) = &error_line {
                        Line::from(Span::styled(
                            truncate(&format!("✕ {err}"), width),
                            Style::default().fg(Color::Red),
                        ))
                    } else {
                        build_item_line(
                            active_tab,
                            &indices,
                            &pending,
                            &late_ok,
                            &overdue,
                            &attendance,
                            config.min_attendance,
                            width,
                        )
                    }
                }
            };
            frame.render_widget(Paragraph::new(line2), rows[1]);

            let cur_len = active_len(active_tab, &pending, &late_ok, &overdue, &attendance);
            let line3 = match &input_mode {
                InputMode::Normal => {
                    let hint = if error_line.is_some() {
                        "r retry · l login · q quit"
                    } else if cur_len > 1 {
                        "←→ tab · ↑↓ item · 1-4 jump · r sync · l login · q quit"
                    } else {
                        "←→ tab · 1-4 jump · r sync · l login · q quit"
                    };
                    Line::from(Span::styled(
                        truncate(hint, width),
                        Style::default().fg(Color::DarkGray),
                    ))
                }
                _ => Line::from(Span::styled(
                    "enter submit · esc cancel",
                    Style::default().fg(Color::DarkGray),
                )),
            };
            frame.render_widget(Paragraph::new(line3), rows[2]);
        })?;

        tokio::select! {
            _ = tick.tick() => {}
            Some(msg) = msg_rx.recv() => {
                match msg {
                    TuiMsg::Status(s) => status_badge = s,
                    TuiMsg::NeedLogin(reason) => {
                        status_badge = "✕ login".to_string();
                        error_line = Some(reason);
                        if !reuse_only {
                            input_mode = if config.username.is_empty() {
                                InputMode::Username { buf: String::new() }
                            } else {
                                InputMode::Password {
                                    username: config.username.clone(),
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
                                input_mode = InputMode::Password {
                                    username: u,
                                    buf: String::new(),
                                };
                            }
                        }
                        KeyCode::Char(c) => buf.push(c),
                        _ => {}
                    },
                    InputMode::Password { username, buf } => match key.code {
                        KeyCode::Esc => input_mode = InputMode::Normal,
                        KeyCode::Backspace => { buf.pop(); }
                        KeyCode::Enter => {
                            let u = username.clone();
                            let p = buf.clone();
                            input_mode = InputMode::Normal;
                            error_line = None;
                            status_badge = "◌ logging in".to_string();
                            let _ = cmd_tx.send(WorkerCmd::Login { username: u, password: p }).await;
                        }
                        KeyCode::Char(c) => buf.push(c),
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
    }
}

fn clamp_indices(indices: &mut [usize; 4], p: usize, l: usize, o: usize, a: usize) {
    for (idx, len) in indices.iter_mut().zip([p, l, o, a]) {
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
    status_badge: &str,
    width: usize,
) -> Line<'static> {
    let att_label = if semester.is_empty() {
        format!("◈ Att {a}")
    } else {
        format!("◈ Att S{semester}")
    };

    let tab_text = |icon: &str, name: &str, count: usize, is_active: bool| -> String {
        if is_active || count > 0 {
            format!("{icon} {name} {count}")
        } else {
            format!("{icon} {count}")
        }
    };

    let items = [
        (Tab::Pending, tab_text("✦", "Pending", p, active == Tab::Pending), Color::Green),
        (Tab::LateAllowed, tab_text("◷", "Late", l, active == Tab::LateAllowed), Color::Yellow),
        (Tab::Overdue, tab_text("✕", "Overdue", o, active == Tab::Overdue), Color::Red),
        (Tab::Attendance, att_label, Color::Cyan),
    ];

    let mut spans = Vec::new();
    let mut used = 0usize;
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

    let badge_len = status_badge.chars().count();
    if width > used + badge_len + 1 {
        spans.push(Span::raw(" ".repeat(width - used - badge_len)));
    }
    let badge_color = if status_badge.starts_with('●') {
        Color::Green
    } else if status_badge.starts_with('✕') {
        Color::Red
    } else {
        Color::Yellow
    };
    spans.push(Span::styled(status_badge.to_string(), Style::default().fg(badge_color)));
    Line::from(spans)
}

#[allow(clippy::too_many_arguments)]
fn build_item_line(
    active: Tab,
    indices: &[usize; 4],
    pending: &[AssignmentView],
    late_ok: &[AssignmentView],
    overdue: &[AssignmentView],
    attendance: &[AttendanceRecord],
    min_att: u32,
    width: usize,
) -> Line<'static> {
    let idx = indices[active as usize];
    match active {
        Tab::Pending | Tab::LateAllowed | Tab::Overdue => {
            let list = match active {
                Tab::Pending => pending,
                Tab::LateAllowed => late_ok,
                Tab::Overdue => overdue,
                Tab::Attendance => unreachable!(),
            };
            if list.is_empty() {
                let (msg, color) = match active {
                    Tab::Pending => ("✓ all clear — no pending assignments", Color::Green),
                    Tab::LateAllowed => ("· no late-submission work", Color::DarkGray),
                    Tab::Overdue => ("· no overdue closed work", Color::DarkGray),
                    _ => ("", Color::DarkGray),
                };
                return Line::from(Span::styled(msg, Style::default().fg(color)));
            }
            let item = &list[idx];
            let (icon, bucket_color) = match item.bucket {
                AssignmentBucket::Pending => ("✦", Color::Green),
                AssignmentBucket::LateAllowed => ("◷", Color::Yellow),
                AssignmentBucket::Overdue => ("✕", Color::Red),
                _ => ("·", Color::Gray),
            };
            let counter = if list.len() > 1 {
                format!("{}/{} ", idx + 1, list.len())
            } else {
                String::new()
            };
            let course_part = format!("{icon} {} · ", item.course);
            let suffix = format!(" · {} ({})", item.time_to_submit, item.due_str);
            let avail_title = width.saturating_sub(
                counter.chars().count() + course_part.chars().count() + suffix.chars().count(),
            );
            let title = truncate(&item.title, avail_title);
            Line::from(vec![
                Span::styled(counter, Style::default().fg(Color::DarkGray)),
                Span::styled(course_part, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                Span::raw(title),
                Span::styled(suffix, Style::default().fg(bucket_color)),
            ])
        }
        Tab::Attendance => {
            if attendance.is_empty() {
                return Line::from(Span::styled("· no attendance loaded", Style::default().fg(Color::DarkGray)));
            }
            let rec = &attendance[idx];
            let pct = rec
                .percent()
                .map(|p| format!("{p:.1}%"))
                .unwrap_or_else(|| "—".to_string());
            let (margin, margin_color) = if !rec.counted() {
                ("· IAM".to_string(), Color::DarkGray)
            } else if rec.is_below(min_att) {
                let m = match rec.must_attend(min_att) {
                    Some(n) => format!("! need {n}"),
                    None => "! unreachable".to_string(),
                };
                (m, Color::Red)
            } else {
                let m = match rec.can_miss(min_att) {
                    Some(n) => format!("✓ miss {n}"),
                    None => "✓ ok".to_string(),
                };
                (m, Color::Green)
            };
            let counter = if attendance.len() > 1 {
                format!("{}/{} ", idx + 1, attendance.len())
            } else {
                String::new()
            };
            let code_part = format!("◈ {} ", rec.code);
            let stats = format!(
                " · {}/{} ({pct}) · {margin}",
                rec.attended.format_compact(),
                rec.total.format_compact()
            );
            let avail_name = width.saturating_sub(
                counter.chars().count() + code_part.chars().count() + stats.chars().count(),
            );
            let name = truncate(&rec.name, avail_name);
            Line::from(vec![
                Span::styled(counter, Style::default().fg(Color::DarkGray)),
                Span::styled(code_part, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                Span::raw(name),
                Span::styled(stats, Style::default().fg(margin_color)),
            ])
        }
    }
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
    let Ok(client) = AumsClient::new(config.clone()) else {
        let _ = msg_tx.send(TuiMsg::Error("HTTP client init failed".into())).await;
        return;
    };

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            WorkerCmd::Login { username, password } => {
                config.username = username.clone();
                let _ = save_config(&config, config_path.as_deref());
                let _ = keyring_save_password(&username, &password);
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

    let mut pending = Vec::new();
    let mut late_ok = Vec::new();
    let mut overdue = Vec::new();
    for a in selected {
        let view = to_view(&a, &site_map, now, tz);
        match a.bucket(now) {
            AssignmentBucket::Pending => pending.push(view),
            AssignmentBucket::LateAllowed => late_ok.push(view),
            AssignmentBucket::Overdue => overdue.push(view),
            AssignmentBucket::Submitted | AssignmentBucket::Closed => {}
        }
    }

    let (semester, attendance) = match client.get_attendance(None).await {
        Ok(res) => res,
        Err(AumsError::PortalExpired) if !reuse_only => {
            if let Some(pw) = keyring_get_password(&config.username) {
                if client.login_with_retries(&config.username, &pw, 3).await.is_ok() {
                    client.get_attendance(None).await.unwrap_or_default()
                } else {
                    (String::new(), Vec::new())
                }
            } else {
                (String::new(), Vec::new())
            }
        }
        Err(_) => (String::new(), Vec::new()),
    };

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
