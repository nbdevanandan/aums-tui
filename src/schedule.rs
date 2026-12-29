use anyhow::Result;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const SERVICE_NAME: &str = "aums-notify.service";
const TIMER_NAME: &str = "aums-notify.timer";

#[derive(Debug, Clone)]
pub struct ScheduleState {
    pub enabled: bool,
    pub time: String,
    pub assignments: bool,
    pub attendance: bool,
}

fn systemd_user_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("systemd/user")
}

pub fn current_state() -> ScheduleState {
    let dir = systemd_user_dir();
    let timer_path = dir.join(TIMER_NAME);
    if !timer_path.exists() {
        return ScheduleState {
            enabled: false,
            time: "17:30".to_string(),
            assignments: true,
            attendance: true,
        };
    }

    let time = fs::read_to_string(&timer_path)
        .ok()
        .and_then(|body| {
            body.lines()
                .find_map(|l| l.strip_prefix("OnCalendar=*-*-* "))
                .map(|rest| rest.trim_end_matches(":00").to_string())
        })
        .unwrap_or_else(|| "17:30".to_string());

    let service_body = fs::read_to_string(dir.join(SERVICE_NAME)).unwrap_or_default();
    let assignments = service_body
        .lines()
        .any(|l| l.contains("--notify assignments"));
    let attendance = service_body
        .lines()
        .any(|l| l.contains("--notify attendance"));

    let enabled = Command::new("systemctl")
        .args(["--user", "is-enabled", "--quiet", TIMER_NAME])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    ScheduleState {
        enabled,
        time,
        assignments: if service_body.is_empty() {
            true
        } else {
            assignments
        },
        attendance: if service_body.is_empty() {
            true
        } else {
            attendance
        },
    }
}

pub fn enable(time: &str, assignments: bool, attendance: bool) -> Result<()> {
    if !assignments && !attendance {
        return disable();
    }
    let clean = normalize_hhmm(time)?;
    let dir = systemd_user_dir();
    fs::create_dir_all(&dir)?;

    let exe = std::env::current_exe()
        .unwrap_or_else(|_| PathBuf::from("aums"))
        .display()
        .to_string();

    let mut exec_lines = String::new();
    if assignments {
        exec_lines.push_str(&format!(
            "ExecStart=\"{exe}\" --plain --notify assignments\n"
        ));
    }
    if attendance {
        exec_lines.push_str(&format!(
            "ExecStart=\"{exe}\" --plain --notify attendance\n"
        ));
    }

    let service = format!(
        "[Unit]\nDescription=Daily AUMS notification\n\n\
        [Service]\nType=oneshot\n{exec_lines}"
    );
    let timer = format!(
        "[Unit]\nDescription=Daily AUMS notification timer\n\n\
        [Timer]\nOnCalendar=*-*-* {clean}:00\nPersistent=true\n\n\
        [Install]\nWantedBy=timers.target\n"
    );

    fs::write(dir.join(SERVICE_NAME), service)?;
    fs::write(dir.join(TIMER_NAME), timer)?;

    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let out = Command::new("systemctl")
        .args(["--user", "enable", "--now", TIMER_NAME])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "systemctl enable failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

pub fn disable() -> Result<()> {
    let _ = Command::new("systemctl")
        .args(["--user", "disable", "--now", TIMER_NAME])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let dir = systemd_user_dir();
    let _ = fs::remove_file(dir.join(SERVICE_NAME));
    let _ = fs::remove_file(dir.join(TIMER_NAME));
    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    Ok(())
}

pub fn print_status() -> Result<()> {
    let st = current_state();
    println!(
        "Schedule: {} ({}) · assignments: {}, attendance: {}",
        if st.enabled { "enabled" } else { "disabled" },
        st.time,
        if st.assignments { "on" } else { "off" },
        if st.attendance { "on" } else { "off" }
    );
    let _ = Command::new("systemctl")
        .args(["--user", "list-timers", "aums-notify*"])
        .status();
    Ok(())
}

fn normalize_hhmm(raw: &str) -> Result<String> {
    let s = raw.trim();
    let (h_str, m_str) = s
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("time must be HH:MM (e.g. 17:30)"))?;
    let h: u32 = h_str.parse()?;
    let m: u32 = m_str.parse()?;
    anyhow::ensure!(h < 24 && m < 60, "invalid time {s}");
    Ok(format!("{h:02}:{m:02}"))
}
