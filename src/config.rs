use crate::attendance::AttendanceRecord;
use crate::grades::{GradesReport, MarksReport};
use crate::models::Assignment;
use anyhow::{Context, Result};
use keyring::Entry;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "aums-cli";
pub const KEYRING_SERVICE: &str = "aums-cli";

pub const CAMPUSES: &[(&str, &str, &str)] = &[
    ("amritapuri", "am", "https://aumsam.amrita.edu"),
    ("coimbatore", "cb", "https://aumscb.amrita.edu"),
    ("bengaluru", "bl", "https://aumsblr.amrita.edu"),
    ("chennai", "ch", "https://aumsch.amrita.edu"),
    ("kochi", "kh", "https://aumskochi.amrita.edu"),
    ("amaravati", "av", "https://aumsav.amrita.edu"),
];

pub fn detect_campus_from_username(username: &str) -> Option<(&'static str, &'static str)> {
    let upper = username.trim().to_ascii_uppercase();
    let prefix = upper.split('.').next()?;
    CAMPUSES
        .iter()
        .find(|(_, code, _)| prefix.eq_ignore_ascii_case(code))
        .map(|(name, _, url)| (*name, *url))
}

pub fn resolve_campus(input: &str) -> (String, String) {
    let trimmed = input.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let host = Url::parse(trimmed)
            .ok()
            .and_then(|u| u.host_str().map(ToString::to_string))
            .unwrap_or_else(|| "custom".to_string());
        return (host, trimmed.trim_end_matches('/').to_string());
    }
    for &(name, code, url) in CAMPUSES {
        if lower == name || lower == code || (lower == "blr" && code == "bl") {
            return (name.to_string(), url.to_string());
        }
    }
    let url = if lower.contains('.') {
        format!("https://{}", trimmed.trim_end_matches('/'))
    } else {
        format!("https://aums{lower}.amrita.edu")
    };
    (lower, url)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub base_url: String,
    pub username: String,
    pub campus: String,
    pub timezone: String,
    pub lookahead_days: i64,
    pub min_attendance: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            base_url: "https://aumsam.amrita.edu".to_string(),
            username: String::new(),
            campus: "amritapuri".to_string(),
            timezone: "Asia/Kolkata".to_string(),
            lookahead_days: 21,
            min_attendance: 75,
        }
    }
}

impl Config {
    pub fn root(&self) -> &str {
        self.base_url.trim_end_matches('/')
    }

    pub fn host(&self) -> String {
        Url::parse(self.root())
            .ok()
            .and_then(|u| u.host_str().map(ToString::to_string))
            .unwrap_or_default()
    }

    pub fn login_url(&self) -> String {
        format!("{}/cas/login", self.root())
    }

    pub fn service_url(&self) -> String {
        format!("{}/aums/Jsp/Core_Common/index.jsp", self.root())
    }

    pub fn assignments_url(&self) -> String {
        format!("{}/direct/assignment/my.json", self.root())
    }

    pub fn attendance_url(&self) -> String {
        format!(
            "{}/aums/Jsp/Attendance/AttendanceReportStudent.jsp",
            self.root()
        )
    }

    pub fn marks_url(&self) -> String {
        format!("{}/aums/Jsp/Marks/ViewPublishedMark.jsp", self.root())
    }

    pub fn grades_url(&self) -> String {
        format!(
            "{}/aums/Jsp/StudentGrade/StudentPerformanceWithSurvey.jsp",
            self.root()
        )
    }

    pub fn sites_url(&self) -> String {
        format!("{}/direct/site.json", self.root())
    }

    pub fn current_user_url(&self) -> String {
        format!("{}/direct/user/current.json", self.root())
    }

    pub fn site_url(&self, site_id: &str) -> String {
        format!("{}/direct/site/{site_id}.json", self.root())
    }
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join(APP_NAME)
}

pub fn cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from(".cache"))
        .join(APP_NAME)
}

pub fn state_dir() -> PathBuf {
    dirs::state_dir()
        .unwrap_or_else(|| PathBuf::from(".local/state"))
        .join(APP_NAME)
}

pub fn default_config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn session_path() -> PathBuf {
    cache_dir().join("session.json")
}

pub fn sites_path() -> PathBuf {
    cache_dir().join("sites.json")
}

pub fn tool_urls_path() -> PathBuf {
    cache_dir().join("tool_urls.json")
}

pub fn submission_statuses_path() -> PathBuf {
    cache_dir().join("submission_statuses.json")
}

pub fn dashboard_cache_path() -> PathBuf {
    cache_dir().join("dashboard.json")
}

pub fn ensure_dirs() -> Result<()> {
    for dir in [config_dir(), cache_dir(), state_dir()] {
        fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

fn write_private_file(path: &Path, contents: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    fs::write(path, contents)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn load_config(path: Option<&Path>) -> Result<Config> {
    let target = path.map(PathBuf::from).unwrap_or_else(default_config_path);
    if !target.exists() {
        return Ok(Config::default());
    }
    let raw = fs::read_to_string(&target)
        .with_context(|| format!("could not read {}", target.display()))?;
    let cfg: Config =
        toml::from_str(&raw).with_context(|| format!("invalid TOML in {}", target.display()))?;
    anyhow::ensure!(cfg.lookahead_days >= 0, "lookahead_days must be >= 0");
    anyhow::ensure!(
        cfg.min_attendance <= 100,
        "min_attendance must be between 0 and 100"
    );
    Ok(cfg)
}

pub fn save_config(cfg: &Config, path: Option<&Path>) -> Result<PathBuf> {
    ensure_dirs()?;
    let target = path.map(PathBuf::from).unwrap_or_else(default_config_path);
    let body = format!("# aums-cli configuration\n{}", toml::to_string_pretty(cfg)?);
    write_private_file(&target, &body)?;
    Ok(target)
}

pub fn keyring_get_password(username: &str) -> Option<String> {
    if username.is_empty() {
        return None;
    }
    if let Ok(entry) = Entry::new(KEYRING_SERVICE, username)
        && let Ok(pw) = entry.get_password()
        && !pw.is_empty()
    {
        return Some(pw);
    }
    std::env::var("AUMS_PASSWORD")
        .ok()
        .filter(|s| !s.is_empty())
}

pub fn keyring_has_password(username: &str) -> bool {
    if username.is_empty() {
        return false;
    }
    Entry::new(KEYRING_SERVICE, username)
        .and_then(|e| e.get_password())
        .map(|p| !p.is_empty())
        .unwrap_or(false)
}

pub fn keyring_save_password(username: &str, password: &str) -> Result<()> {
    anyhow::ensure!(!username.is_empty(), "username is not set");
    let entry = Entry::new(KEYRING_SERVICE, username).context("failed to open OS keyring entry")?;
    entry
        .set_password(password)
        .context("failed to store password in OS keyring")?;
    Ok(())
}

pub fn keyring_delete_password(username: &str) -> Result<()> {
    if username.is_empty() {
        return Ok(());
    }
    if let Ok(entry) = Entry::new(KEYRING_SERVICE, username) {
        let _ = entry.delete_credential();
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredSession {
    pub saved_at: f64,
    pub cookies: Vec<StoredCookie>,
}

pub fn load_session_cookies() -> Option<StoredSession> {
    let raw = fs::read_to_string(session_path()).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_session_cookies(cookies: Vec<StoredCookie>) -> Result<()> {
    ensure_dirs()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let payload = StoredSession {
        saved_at: now,
        cookies,
    };
    write_private_file(&session_path(), &serde_json::to_string_pretty(&payload)?)
}

pub fn clear_session() {
    let _ = fs::remove_file(session_path());
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CachedSite {
    pub id: String,
    pub title: String,
    pub description: String,
    pub short_description: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct SitesCache {
    saved_at: f64,
    sites: HashMap<String, CachedSite>,
}

pub fn load_sites_cache() -> HashMap<String, CachedSite> {
    let Ok(raw) = fs::read_to_string(sites_path()) else {
        return HashMap::new();
    };
    serde_json::from_str::<SitesCache>(&raw)
        .map(|c| c.sites)
        .unwrap_or_default()
}

pub fn save_sites_cache(sites: &HashMap<String, CachedSite>) -> Result<()> {
    ensure_dirs()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let payload = SitesCache {
        saved_at: now,
        sites: sites.clone(),
    };
    write_private_file(&sites_path(), &serde_json::to_string_pretty(&payload)?)
}

#[derive(Debug, Serialize, Deserialize)]
struct ToolUrlsCache {
    saved_at: f64,
    tool_urls: HashMap<String, String>,
}

pub fn load_tool_urls() -> HashMap<String, String> {
    let Ok(raw) = fs::read_to_string(tool_urls_path()) else {
        return HashMap::new();
    };
    serde_json::from_str::<ToolUrlsCache>(&raw)
        .map(|c| c.tool_urls)
        .unwrap_or_default()
}

pub fn save_tool_urls(tool_urls: &HashMap<String, String>) -> Result<()> {
    ensure_dirs()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let payload = ToolUrlsCache {
        saved_at: now,
        tool_urls: tool_urls.clone(),
    };
    write_private_file(&tool_urls_path(), &serde_json::to_string_pretty(&payload)?)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedSubmissionStatus {
    pub status: String,
    pub site_id: String,
    pub saved_at: f64,
}

#[derive(Debug, Serialize, Deserialize)]
struct SubmissionStatusesCache {
    saved_at: f64,
    statuses: HashMap<String, CachedSubmissionStatus>,
}

pub fn load_submission_statuses() -> HashMap<String, CachedSubmissionStatus> {
    let Ok(raw) = fs::read_to_string(submission_statuses_path()) else {
        return HashMap::new();
    };
    serde_json::from_str::<SubmissionStatusesCache>(&raw)
        .map(|c| c.statuses)
        .unwrap_or_default()
}

pub fn save_submission_statuses(statuses: &HashMap<String, CachedSubmissionStatus>) -> Result<()> {
    ensure_dirs()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let payload = SubmissionStatusesCache {
        saved_at: now,
        statuses: statuses.clone(),
    };
    write_private_file(
        &submission_statuses_path(),
        &serde_json::to_string_pretty(&payload)?,
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardCache {
    pub saved_at: i64,
    pub assignments: Vec<Assignment>,
    pub sites: HashMap<String, CachedSite>,
    pub semester: String,
    pub attendance: Vec<AttendanceRecord>,
    #[serde(default)]
    pub attendance_semesters: Vec<String>,
    #[serde(default)]
    pub marks: Option<MarksReport>,
    #[serde(default)]
    pub grades: Option<GradesReport>,
    #[serde(default)]
    pub grades_semesters: Vec<String>,
}

pub fn load_dashboard_cache() -> Option<DashboardCache> {
    let raw = fs::read_to_string(dashboard_cache_path()).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_dashboard_cache(cache: &DashboardCache) -> Result<()> {
    ensure_dirs()?;
    write_private_file(
        &dashboard_cache_path(),
        &serde_json::to_string_pretty(cache)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn campus_detection_and_resolution() {
        assert_eq!(
            detect_campus_from_username("AM.EN.U4CSE23001"),
            Some(("amritapuri", "https://aumsam.amrita.edu"))
        );
        assert_eq!(
            detect_campus_from_username("cb.en.u4ece22010"),
            Some(("coimbatore", "https://aumscb.amrita.edu"))
        );
        assert_eq!(detect_campus_from_username("customuser"), None);

        assert_eq!(
            resolve_campus("blr"),
            ("bengaluru".into(), "https://aumsblr.amrita.edu".into())
        );
        assert_eq!(
            resolve_campus("https://aums.example.edu/"),
            ("aums.example.edu".into(), "https://aums.example.edu".into())
        );
    }
}
