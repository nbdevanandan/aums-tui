mod attendance;
mod client;
mod config;
mod models;
mod render;
mod tui;

use crate::client::{AumsClient, AumsError};
use crate::config::{
    Config, clear_session, default_config_path, keyring_delete_password, keyring_get_password,
    keyring_has_password, keyring_save_password, load_config, save_config, session_path,
};
use crate::models::AssignmentBucket;
use crate::render::{
    notify_assignments, notify_attendance, print_assignments_table, print_attendance_table,
    print_courses_table,
};
use crate::tui::{Tab, run_inline_tui};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use chrono_tz::Tz;
use clap::{Parser, Subcommand};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use tracing::Level;

#[derive(Parser)]
#[command(
    name = "aums",
    version,
    about = "Fast Rust CLI & 3-line inline TUI for Amrita University AUMS",
    long_about = "Fast Rust CLI & 3-line inline TUI for Amrita University AUMS.\n\n\
        Running `aums` with no subcommand shows pending assignments (interactive 3-line TUI in a terminal, or a table with --plain/--json)."
)]
struct Cli {
    /// Path to config.toml
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Enable verbose debug logs
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Print plain table output instead of the interactive 3-line TUI
    #[arg(long, global = true)]
    plain: bool,

    /// Output JSON instead of TUI/table
    #[arg(long, global = true)]
    json: bool,

    /// Only reuse cached session; never log in
    #[arg(long, global = true)]
    reuse_only: bool,

    /// Send a desktop notification (via notify-send)
    #[arg(long, global = true)]
    notify: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Show pending, late-allowed, and overdue assignments (default)
    #[command(visible_alias = "as")]
    Assignments {
        /// Include submitted, closed, and old assignments
        #[arg(short, long)]
        all: bool,

        /// Filter by course code or site ID
        #[arg(short = 'C', long)]
        course: Option<String>,

        /// Lookahead window in days
        #[arg(short, long)]
        days: Option<i64>,

        /// Refresh cached course metadata
        #[arg(long)]
        refresh: bool,
    },

    /// Show attendance and how many classes you can miss
    #[command(visible_alias = "a")]
    Attendance {
        /// Semester number (default: newest with data)
        #[arg(short, long)]
        semester: Option<String>,

        /// Minimum required attendance percentage
        #[arg(short, long, value_parser = clap::value_parser!(u32).range(0..=100))]
        min: Option<u32>,
    },

    /// List courses and assignment counts
    #[command(visible_alias = "c")]
    Courses {
        /// Refresh cached course metadata
        #[arg(long)]
        refresh: bool,
    },

    /// Log in, save credentials in the OS keyring, and cache the session
    Login {
        /// AUMS username / roll number
        #[arg(short, long)]
        username: Option<String>,

        /// Do not save the password to the OS keyring
        #[arg(long)]
        no_save_password: bool,

        /// Ignore cached session and force a fresh login
        #[arg(short, long)]
        force: bool,

        /// Prompt for a new password instead of reading the OS keyring
        #[arg(long)]
        reset_password: bool,
    },

    /// Clear cached session cookies (and optionally remove keyring password)
    Logout {
        /// Also remove the saved password from the OS keyring
        #[arg(long)]
        forget_password: bool,
    },

    /// Check configuration, OS keyring, session, and AUMS connectivity
    Doctor,

    /// Manage daily systemd notification schedule (17:30 IST)
    Schedule {
        #[command(subcommand)]
        action: ScheduleAction,
    },
}

#[derive(Subcommand)]
enum ScheduleAction {
    /// Enable daily assignment & attendance notification timers
    Enable {
        /// Time in HH:MM format (default: 17:30)
        #[arg(long, default_value = "17:30")]
        time: String,
    },
    /// Disable and remove the daily notification timers
    Disable,
    /// Show timer status
    Status,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let max_level = if cli.verbose { Level::DEBUG } else { Level::WARN };
    tracing_subscriber::fmt()
        .with_max_level(max_level)
        .with_writer(io::stderr)
        .init();

    if let Err(err) = run(cli).await {
        eprintln!("aums: {err:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    let cfg_path = cli.config.as_deref();
    let config = load_config(cfg_path)?;
    let tz: Tz = config
        .timezone
        .parse()
        .with_context(|| format!("invalid timezone {:?}", config.timezone))?;

    let use_tui = !cli.plain && !cli.json && !cli.notify && io::stdout().is_terminal();

    match cli.command {
        None => {
            if use_tui {
                run_inline_tui(config, cli.config, tz, Tab::Pending, cli.reuse_only).await?;
            } else {
                cmd_assignments(&config, cfg_path, tz, false, None, None, false, cli.json, cli.reuse_only, cli.notify).await?;
            }
        }
        Some(Commands::Assignments {
            all,
            course,
            days,
            refresh,
        }) => {
            if use_tui && !all && course.is_none() && days.is_none() && !refresh {
                run_inline_tui(config, cli.config, tz, Tab::Pending, cli.reuse_only).await?;
            } else {
                cmd_assignments(
                    &config,
                    cfg_path,
                    tz,
                    all,
                    course.as_deref(),
                    days,
                    refresh,
                    cli.json,
                    cli.reuse_only,
                    cli.notify,
                )
                .await?;
            }
        }
        Some(Commands::Attendance { semester, min }) => {
            if use_tui && semester.is_none() && min.is_none() {
                run_inline_tui(config, cli.config, tz, Tab::Attendance, cli.reuse_only).await?;
            } else {
                cmd_attendance(&config, cfg_path, semester.as_deref(), min, cli.json, cli.reuse_only, cli.notify).await?;
            }
        }
        Some(Commands::Courses { refresh }) => {
            cmd_courses(&config, cfg_path, refresh, cli.reuse_only).await?;
        }
        Some(Commands::Login {
            username,
            no_save_password,
            force,
            reset_password,
        }) => {
            cmd_login(
                config,
                cfg_path,
                username,
                !no_save_password,
                force,
                reset_password,
            )
            .await?;
        }
        Some(Commands::Logout { forget_password }) => {
            clear_session();
            if forget_password && !config.username.is_empty() {
                keyring_delete_password(&config.username)?;
                println!("Session cleared and password removed from OS keyring.");
            } else {
                println!("Cached session cleared.");
            }
        }
        Some(Commands::Doctor) => {
            cmd_doctor(&config, cfg_path).await?;
        }
        Some(Commands::Schedule { action }) => {
            cmd_schedule(action)?;
        }
    }

    Ok(())
}

async fn authenticated_client(
    config: &Config,
    cfg_path: Option<&PathBuf>,
    reuse_only: bool,
    force: bool,
) -> Result<AumsClient> {
    let mut cfg = config.clone();
    if cfg.username.is_empty() {
        if reuse_only || !io::stdin().is_terminal() {
            bail!("username is not set. Run `aums login --username <your AUMS id>`.");
        }
        cfg.username = prompt_username()?;
        save_config(&cfg, cfg_path.map(|p| p.as_path()))?;
    }

    let client = AumsClient::new(cfg.clone())?;
    if !force && client.load_cached_session().await {
        return Ok(client);
    }

    if reuse_only {
        bail!("No valid cached session. Run `aums login` first.");
    }

    let password = match keyring_get_password(&cfg.username) {
        Some(pw) => pw,
        None => {
            if !io::stdin().is_terminal() {
                bail!("No password in OS keyring. Run `aums login` in a terminal or set AUMS_PASSWORD.");
            }
            let pw = rpassword::prompt_password(format!("AUMS password for {}: ", cfg.username))?;
            if let Err(e) = keyring_save_password(&cfg.username, &pw) {
                eprintln!("Warning: could not save password to OS keyring: {e}");
            }
            pw
        }
    };

    client.login_with_retries(&cfg.username, &password, 3).await?;
    Ok(client)
}

fn prompt_username() -> Result<String> {
    print!("AUMS username: ");
    io::stdout().flush()?;
    let mut buf = String::new();
    io::stdin().read_line(&mut buf)?;
    let u = buf.trim().to_string();
    anyhow::ensure!(!u.is_empty(), "username is required");
    Ok(u)
}

#[allow(clippy::too_many_arguments)]
async fn cmd_assignments(
    config: &Config,
    cfg_path: Option<&std::path::Path>,
    tz: Tz,
    include_all: bool,
    course: Option<&str>,
    days: Option<i64>,
    refresh: bool,
    as_json: bool,
    reuse_only: bool,
    send_notify: bool,
) -> Result<()> {
    let cfg_path_buf = cfg_path.map(PathBuf::from);
    let client = authenticated_client(config, cfg_path_buf.as_ref(), reuse_only, false).await?;
    let now = Utc::now();
    let lookahead = days.unwrap_or(config.lookahead_days);
    anyhow::ensure!(lookahead >= 0, "--days must be >= 0");

    let (mut selected, site_map) = client
        .fetch_assignments_enriched(now, tz, lookahead, include_all, course, refresh)
        .await?;

    if !include_all {
        // Order: Pending -> LateAllowed -> Overdue
        selected.sort_by_key(|a| match a.bucket(now) {
            AssignmentBucket::Pending => 0,
            AssignmentBucket::LateAllowed => 1,
            AssignmentBucket::Overdue => 2,
            AssignmentBucket::Closed => 3,
            AssignmentBucket::Submitted => 4,
        });
    }

    if send_notify {
        notify_assignments(&selected, &site_map, now);
    }

    print_assignments_table(&selected, &site_map, now, tz, as_json)
}

async fn cmd_attendance(
    config: &Config,
    cfg_path: Option<&std::path::Path>,
    semester: Option<&str>,
    min: Option<u32>,
    as_json: bool,
    reuse_only: bool,
    send_notify: bool,
) -> Result<()> {
    let minimum = min.unwrap_or(config.min_attendance);
    let cfg_path_buf = cfg_path.map(PathBuf::from);
    let client = authenticated_client(config, cfg_path_buf.as_ref(), reuse_only, false).await?;

    let (sem, records) = match client.get_attendance(semester).await {
        Ok(res) => res,
        Err(AumsError::PortalExpired) if !reuse_only => {
            let fresh = authenticated_client(config, cfg_path_buf.as_ref(), false, true).await?;
            fresh.get_attendance(semester).await?
        }
        Err(e) => return Err(e.into()),
    };

    if send_notify {
        notify_attendance(&sem, &records, minimum);
    }

    print_attendance_table(&sem, &records, minimum, as_json)
}

async fn cmd_courses(
    config: &Config,
    cfg_path: Option<&std::path::Path>,
    refresh: bool,
    reuse_only: bool,
) -> Result<()> {
    let cfg_path_buf = cfg_path.map(PathBuf::from);
    let client = authenticated_client(config, cfg_path_buf.as_ref(), reuse_only, false).await?;
    let parsed = client.get_assignments().await?;
    let site_map = client.resolve_sites(&parsed, refresh, true).await;
    print_courses_table(&site_map, &parsed);
    Ok(())
}

async fn cmd_login(
    mut config: Config,
    cfg_path: Option<&std::path::Path>,
    username: Option<String>,
    save_to_keyring: bool,
    force: bool,
    reset_password: bool,
) -> Result<()> {
    if let Some(u) = username {
        config.username = u.trim().to_string();
        save_config(&config, cfg_path)?;
    }
    if config.username.is_empty() {
        anyhow::ensure!(io::stdin().is_terminal(), "username is required");
        config.username = prompt_username()?;
        save_config(&config, cfg_path)?;
    }

    let client = AumsClient::new(config.clone())?;
    if !force && !reset_password && client.load_cached_session().await {
        println!("Cached session for {} is still valid.", config.username);
        return Ok(());
    }

    let password = if reset_password {
        anyhow::ensure!(io::stdin().is_terminal(), "--reset-password needs an interactive terminal");
        rpassword::prompt_password(format!("AUMS password for {}: ", config.username))?
    } else if let Some(pw) = keyring_get_password(&config.username) {
        pw
    } else {
        anyhow::ensure!(io::stdin().is_terminal(), "No password in OS keyring");
        rpassword::prompt_password(format!("AUMS password for {}: ", config.username))?
    };

    if save_to_keyring {
        keyring_save_password(&config.username, &password)?;
        println!("Password saved in OS keyring for {}.", config.username);
    }

    client.login_with_retries(&config.username, &password, 3).await?;
    println!("Logged in as {} and cached session.", config.username);
    Ok(())
}

async fn cmd_doctor(config: &Config, cfg_path: Option<&std::path::Path>) -> Result<()> {
    let target_cfg = cfg_path.map(PathBuf::from).unwrap_or_else(default_config_path);
    println!("Config:   {} ({})", target_cfg.display(), if target_cfg.exists() { "exists" } else { "default" });
    println!("Username: {}", if config.username.is_empty() { "<unset>" } else { &config.username });
    println!("Base URL: {}", config.root());
    println!(
        "Keyring:  {}",
        if keyring_has_password(&config.username) { "password stored" } else { "not stored" }
    );
    let sess = session_path();
    println!("Session:  {} ({})", sess.display(), if sess.exists() { "cached" } else { "none" });

    let client = AumsClient::new(config.clone())?;
    let valid = client.load_cached_session().await;
    println!("Valid:    {}", if valid { "yes (authenticated)" } else { "no" });
    Ok(())
}

fn cmd_schedule(action: ScheduleAction) -> Result<()> {
    let systemd_dir = dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("systemd/user");
    let exe = std::env::current_exe()
        .unwrap_or_else(|_| PathBuf::from("aums"))
        .display()
        .to_string();

    match action {
        ScheduleAction::Enable { time } => {
            std::fs::create_dir_all(&systemd_dir)?;
            let service = format!(
                "[Unit]\nDescription=Daily AUMS assignment & attendance notification\n\n\
                [Service]\nType=oneshot\nExecStart={exe} --plain --notify assignments\n\
                ExecStart={exe} --plain --notify attendance\n"
            );
            let timer = format!(
                "[Unit]\nDescription=Daily AUMS notification timer\n\n\
                [Timer]\nOnCalendar=*-*-* {time}:00\nPersistent=true\n\n\
                [Install]\nWantedBy=timers.target\n"
            );
            std::fs::write(systemd_dir.join("aums-notify.service"), service)?;
            std::fs::write(systemd_dir.join("aums-notify.timer"), timer)?;
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .status();
            let status = std::process::Command::new("systemctl")
                .args(["--user", "enable", "--now", "aums-notify.timer"])
                .status()?;
            anyhow::ensure!(status.success(), "systemctl enable failed");
            println!("Enabled daily AUMS notification timer at {time}.");
        }
        ScheduleAction::Disable => {
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "disable", "--now", "aums-notify.timer"])
                .status();
            let _ = std::fs::remove_file(systemd_dir.join("aums-notify.service"));
            let _ = std::fs::remove_file(systemd_dir.join("aums-notify.timer"));
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .status();
            println!("Disabled and removed AUMS notification timer.");
        }
        ScheduleAction::Status => {
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "list-timers", "aums-notify*"])
                .status();
        }
    }
    Ok(())
}
