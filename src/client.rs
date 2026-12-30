use crate::attendance::{
    ACTION_FIELD, AttendanceForm, AttendanceRecord, SEMESTER_FIELD, parse_attendance,
    parse_attendance_form,
};
use crate::config::{
    CachedSubmissionStatus, Config, StoredCookie, clear_session, load_session_cookies,
    load_sites_cache, load_submission_statuses, load_tool_urls, save_session_cookies,
    save_sites_cache, save_submission_statuses, save_tool_urls,
};
use crate::grades::{
    ACTION_FIELD as REPORT_ACTION_FIELD, GradesReport, MarksReport, ReportForm, STEP_FIELD,
    current_semester, parse_grades, parse_marks, parse_report_form,
};
use crate::models::{Assignment, AssignmentFilter, Site, filter_assignments, is_submitted_status};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use futures_util::stream::{self, StreamExt};
use regex::Regex;
use reqwest::header::{ACCEPT, ACCEPT_LANGUAGE, CONTENT_TYPE, ORIGIN, REFERER, USER_AGENT};
use reqwest::{Client, Method, Response, Url};
use reqwest_cookie_store::{CookieStore, CookieStoreMutex, RawCookie};
use scraper::{Html, Selector};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tracing::{debug, warn};

const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
    (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const MARKS_INIT_ACTION: &str = "UMS-EVAL_STUDMARKVIEW_INIT_SCREEN";
const MARKS_SELECT_ACTION: &str = "UMS-EVAL_STUDMARKVIEW_SELSEM_SCREEN";
const GRADES_INIT_ACTION: &str = "UMS-EVAL_STUDPERFORMSURVEY_INIT_SCREEN";
const GRADES_SELECT_ACTION: &str = "UMS-EVAL_STUDPERFORMSURVEY_CHANGESEM_SCREEN";

#[derive(Debug, Error)]
pub enum AumsError {
    #[error("DNS resolution failed for {host}: {detail}")]
    Dns { host: String, detail: String },

    #[error("AUMS portal session expired")]
    PortalExpired,

    #[error("{0}")]
    General(String),
}

pub type Result<T> = std::result::Result<T, AumsError>;
type ToolStatuses = (HashMap<String, String>, String);

fn is_dns_error(err: &reqwest::Error) -> bool {
    let mut msg = err.to_string().to_ascii_lowercase();
    let mut cur: Option<&dyn std::error::Error> = std::error::Error::source(err);
    while let Some(e) = cur {
        msg.push(' ');
        msg.push_str(&e.to_string().to_ascii_lowercase());
        cur = e.source();
    }
    msg.contains("dns error")
        || msg.contains("failed to lookup address")
        || msg.contains("name or service not known")
        || msg.contains("temporary failure in name resolution")
        || msg.contains("nodename nor servname")
}

#[derive(Debug)]
struct LoginForm {
    action: String,
    data: Vec<(String, String)>,
}

fn extract_login_form(html: &str, page_url: &str) -> Result<LoginForm> {
    let doc = Html::parse_document(html);
    let fm1_sel = Selector::parse("form#fm1").unwrap();
    let form_sel = Selector::parse("form").unwrap();
    let input_sel = Selector::parse("input").unwrap();

    let form = doc
        .select(&fm1_sel)
        .next()
        .or_else(|| {
            doc.select(&form_sel).find(|f| {
                let action = f.value().attr("action").unwrap_or("");
                action.contains("/cas/login") || action.to_ascii_lowercase().contains("login")
            })
        })
        .ok_or_else(|| AumsError::General("CAS login form not found".to_string()))?;

    let base = Url::parse(page_url)
        .map_err(|e| AumsError::General(format!("invalid login page URL: {e}")))?;
    let action_attr = form.value().attr("action").unwrap_or(page_url);
    let action = base
        .join(action_attr)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| page_url.to_string());

    let mut data = Vec::new();
    for inp in form.select(&input_sel) {
        let Some(name) = inp.value().attr("name") else {
            continue;
        };
        let kind = inp
            .value()
            .attr("type")
            .unwrap_or("text")
            .to_ascii_lowercase();
        if (kind == "checkbox" || kind == "radio") && inp.value().attr("checked").is_none() {
            continue;
        }
        let val = inp.value().attr("value").unwrap_or("").to_string();
        data.push((name.to_string(), val));
    }

    if data.is_empty() {
        return Err(AumsError::General("CAS login form is empty".to_string()));
    }

    Ok(LoginForm { action, data })
}

fn extract_authorized_token(html: &str) -> Option<String> {
    static PATTERNS: OnceLock<[Regex; 3]> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        [
            Regex::new(r#"authorized_token\s*=\s*["']([^"']+)["']"#).unwrap(),
            Regex::new(r#"document\.cookie\s*=\s*["']authorized_token=([^;"']+)"#).unwrap(),
            Regex::new(r#"authorized_token=([^;"'\s]+)"#).unwrap(),
        ]
    });
    for re in patterns {
        if let Some(caps) = re.captures(html)
            && let Some(m) = caps.get(1)
        {
            return Some(m.as_str().to_string());
        }
    }
    None
}

fn assignment_id_from_href(href: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/assignment/(?:a|s)/([^/]+)/([^/?#]+)").unwrap());

    if let Ok(parsed) = Url::parse(href) {
        let mut candidates = vec![parsed.path().to_string()];
        for (k, v) in parsed.query_pairs() {
            if k == "assignmentReference" {
                candidates.push(v.into_owned());
            }
        }
        for c in candidates {
            if let Some(caps) = re.captures(&c)
                && let Some(m) = caps.get(2)
            {
                return Some(m.as_str().to_string());
            }
        }
    } else if let Some(caps) = re.captures(href)
        && let Some(m) = caps.get(2)
    {
        return Some(m.as_str().to_string());
    }
    None
}

pub fn parse_assignment_statuses(html: &str) -> HashMap<String, String> {
    let doc = Html::parse_document(html);
    let table_sel = Selector::parse("table").unwrap();
    let th_sel = Selector::parse("th").unwrap();
    let tr_sel = Selector::parse("tr").unwrap();
    let td_sel = Selector::parse("td").unwrap();
    let a_sel = Selector::parse("a[href]").unwrap();

    for table in doc.select(&table_sel) {
        let headers: Vec<String> = table
            .select(&th_sel)
            .map(|h| {
                h.text()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_ascii_lowercase()
            })
            .collect();

        let Some(title_idx) = headers.iter().position(|h| h == "assignment title") else {
            continue;
        };
        let Some(status_idx) = headers.iter().position(|h| h == "status") else {
            continue;
        };

        let mut statuses = HashMap::new();
        for row in table.select(&tr_sel) {
            let cells: Vec<_> = row.select(&td_sel).collect();
            if cells.len() <= title_idx.max(status_idx) {
                continue;
            }
            let title_cell = cells[title_idx];
            let title = title_cell
                .text()
                .collect::<Vec<_>>()
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let status = cells[status_idx]
                .text()
                .collect::<Vec<_>>()
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");

            let mut aid = None;
            for anchor in title_cell.select(&a_sel) {
                if let Some(href) = anchor.value().attr("href") {
                    aid = assignment_id_from_href(href);
                    if aid.is_some() {
                        break;
                    }
                }
            }
            if let Some(id) = aid {
                statuses.insert(id, status.clone());
            }
            if !title.is_empty() {
                statuses.entry(title).or_insert(status);
            }
        }
        return statuses;
    }

    HashMap::new()
}

#[derive(Clone)]
pub struct AumsClient {
    pub config: Config,
    http: Client,
    cookies: Arc<CookieStoreMutex>,
}

impl AumsClient {
    pub fn new(config: Config) -> Result<Self> {
        let store = CookieStore::default();
        let cookies = Arc::new(CookieStoreMutex::new(store));
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(USER_AGENT, UA.parse().unwrap());
        headers.insert(
            ACCEPT,
            "text/html,application/xhtml+xml,application/json;q=0.9,*/*;q=0.8"
                .parse()
                .unwrap(),
        );
        headers.insert(ACCEPT_LANGUAGE, "en-US,en;q=0.9".parse().unwrap());

        let http = Client::builder()
            .cookie_provider(Arc::clone(&cookies))
            .default_headers(headers)
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| AumsError::General(format!("failed to build HTTP client: {e}")))?;

        Ok(Self {
            config,
            http,
            cookies,
        })
    }

    fn set_cookie(&self, name: &str, value: &str, domain: &str, path: &str, secure: bool) {
        let Ok(base) = Url::parse(self.config.root()) else {
            return;
        };
        let raw = RawCookie::build((name.to_string(), value.to_string()))
            .domain(domain.to_string())
            .path(path.to_string())
            .secure(secure)
            .build();
        if let Ok(mut guard) = self.cookies.lock() {
            let _ = guard.insert_raw(&raw, &base);
        }
    }

    fn clear_cookies(&self) {
        if let Ok(mut guard) = self.cookies.lock() {
            guard.clear();
        }
    }

    fn save_cookies(&self) {
        let cookies: Vec<StoredCookie> = {
            let Ok(guard) = self.cookies.lock() else {
                return;
            };
            guard
                .iter_any()
                .map(|c| StoredCookie {
                    name: c.name().to_string(),
                    value: c.value().to_string(),
                    domain: c
                        .domain()
                        .map(|d| d.trim_start_matches('.').to_string())
                        .unwrap_or_else(|| self.config.host()),
                    path: c.path().unwrap_or("/").to_string(),
                    secure: c.secure().unwrap_or(false),
                })
                .collect()
        };
        if let Err(e) = save_session_cookies(cookies) {
            warn!("failed to save session cookies: {e}");
        }
    }

    pub async fn load_cached_session(&self) -> bool {
        let Some(saved) = load_session_cookies() else {
            return false;
        };
        if saved.cookies.is_empty() {
            return false;
        }
        self.clear_cookies();
        for c in saved.cookies {
            let domain = if c.domain.is_empty() {
                self.config.host()
            } else {
                c.domain
            };
            let path = if c.path.is_empty() { "/" } else { &c.path };
            self.set_cookie(&c.name, &c.value, &domain, path, c.secure);
        }
        self.validate().await.unwrap_or(false)
    }

    async fn request_with_retry(
        &self,
        method: Method,
        url: &str,
        configure: impl Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    ) -> Result<Response> {
        let attempts = if method == Method::GET || method == Method::HEAD {
            3
        } else {
            1
        };

        for attempt in 1..=attempts {
            let req = configure(self.http.request(method.clone(), url));
            match req.send().await {
                Ok(resp) => {
                    debug!("{} {} -> {}", method, url, resp.status());
                    return Ok(resp);
                }
                Err(err) => {
                    if is_dns_error(&err) {
                        return Err(AumsError::Dns {
                            host: self.config.host(),
                            detail: "Check campus Wi-Fi or VPN connection".to_string(),
                        });
                    }
                    if attempt >= attempts {
                        return Err(AumsError::General(format!("{method} {url} failed: {err}")));
                    }
                    let delay_ms = 400 * (1 << (attempt - 1));
                    debug!(
                        "{} {} failed ({}); retrying in {}ms",
                        method, url, err, delay_ms
                    );
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
            }
        }
        unreachable!()
    }

    async fn get_json(&self, url: &str) -> Result<Value> {
        let resp = self.request_with_retry(Method::GET, url, |r| r).await?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if !ct.to_ascii_lowercase().contains("application/json") {
            return Err(AumsError::General(format!(
                "Expected JSON from {url}, got {ct} (HTTP {status})"
            )));
        }
        resp.json::<Value>()
            .await
            .map_err(|e| AumsError::General(format!("Invalid JSON from {url}: {e}")))
    }

    pub async fn validate(&self) -> Result<bool> {
        let resp = self
            .request_with_retry(Method::GET, &self.config.current_user_url(), |r| r)
            .await?;
        if !resp.status().is_success() {
            return Ok(false);
        }
        let ct = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !ct.contains("application/json") {
            return Ok(false);
        }
        let Ok(payload) = resp.json::<Value>().await else {
            return Ok(false);
        };
        let has_id = payload
            .get("id")
            .or_else(|| payload.get("displayId"))
            .or_else(|| payload.get("userEid"))
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        Ok(has_id)
    }

    pub async fn login_with_retries(
        &self,
        username: &str,
        password: &str,
        attempts: usize,
    ) -> Result<()> {
        let mut last_err = None;
        for attempt in 1..=attempts {
            match self.login(username, password).await {
                Ok(()) => return Ok(()),
                Err(err @ AumsError::Dns { .. }) => {
                    clear_session();
                    self.clear_cookies();
                    return Err(err);
                }
                Err(err) => {
                    warn!("login attempt {attempt}/{attempts} failed: {err}");
                    last_err = Some(err);
                    clear_session();
                    self.clear_cookies();
                    if attempt < attempts {
                        let secs = if attempt == 1 { 2 } else { 5 };
                        tokio::time::sleep(Duration::from_secs(secs)).await;
                    }
                }
            }
        }
        Err(AumsError::General(format!(
            "Login failed after {attempts} attempts: {}",
            last_err.map(|e| e.to_string()).unwrap_or_default()
        )))
    }

    pub async fn login(&self, username: &str, password: &str) -> Result<()> {
        self.clear_cookies();

        let service_url = self.config.service_url();
        let login_url = self.config.login_url();
        let page = self
            .request_with_retry(Method::GET, &login_url, |r| {
                r.query(&[("service", &service_url)])
            })
            .await?;

        if !page.status().is_success() {
            return Err(AumsError::General(format!(
                "CAS login page returned HTTP {}",
                page.status()
            )));
        }

        let page_url = page.url().to_string();
        let page_html = page
            .text()
            .await
            .map_err(|e| AumsError::General(format!("failed to read CAS page: {e}")))?;

        let form = extract_login_form(&page_html, &page_url)?;
        let mut form_map: HashMap<String, String> = form.data.into_iter().collect();
        form_map.insert("username".to_string(), username.to_string());
        form_map.insert("password".to_string(), password.to_string());
        form_map
            .entry("_eventId".to_string())
            .or_insert_with(|| "submit".to_string());
        if form_map.contains_key("submit") {
            form_map.insert("submit".to_string(), "LOGIN".to_string());
        }

        let mut post_url = form.action;
        if !post_url.contains("service=")
            && let Ok(mut u) = Url::parse(&post_url)
        {
            u.query_pairs_mut().append_pair("service", &service_url);
            post_url = u.to_string();
        }

        let resp = self
            .request_with_retry(Method::POST, &post_url, |r| {
                r.header(REFERER, &page_url)
                    .header(ORIGIN, self.config.root())
                    .form(&form_map)
            })
            .await?;

        let final_url = resp.url().to_string();
        let resp_html = resp.text().await.unwrap_or_default();

        if final_url.contains("/cas/login") && !final_url.contains("ticket=") {
            return Err(AumsError::General(extract_login_error(&resp_html)));
        }

        debug!("post-login URL: {final_url}");

        if final_url.contains("ErrMultipleWindow") {
            self.set_cookie("windowname", "aums-cli", &self.config.host(), "/", false);
            let _ = self
                .request_with_retry(Method::GET, &service_url, |r| r.query(&[("task", "off")]))
                .await;
        }

        self.settle_dashboard().await;
        self.settle_sakai_session().await;

        if !self.validate().await? {
            return Err(AumsError::General(
                "Login reached the portal but Sakai session could not be validated; AUMS may have logged the session out".to_string(),
            ));
        }

        self.save_cookies();
        Ok(())
    }

    async fn settle_dashboard(&self) {
        let service_url = self.config.service_url();
        let Ok(mut resp) = self
            .request_with_retry(Method::GET, &service_url, |r| r.query(&[("task", "off")]))
            .await
        else {
            return;
        };

        if resp.url().as_str().contains("ErrMultipleWindow") {
            self.set_cookie("windowname", "aums-cli", &self.config.host(), "/", false);
            let Ok(retry) = self
                .request_with_retry(Method::GET, &service_url, |r| r.query(&[("task", "off")]))
                .await
            else {
                return;
            };
            resp = retry;
        }

        if !resp.status().is_success() {
            return;
        }

        if let Ok(html) = resp.text().await
            && let Some(token) = extract_authorized_token(&html)
        {
            self.set_cookie("authorized_token", &token, &self.config.host(), "/", false);
            debug!("captured authorized_token from dashboard");
        }
    }

    async fn settle_sakai_session(&self) {
        let url = format!("{}/portal/login", self.config.root());
        let _ = self.request_with_retry(Method::GET, &url, |r| r).await;
    }

    pub async fn get_assignments(&self) -> Result<Vec<Assignment>> {
        let payload = self.get_json(&self.config.assignments_url()).await?;
        let items = payload
            .get("assignment_collection")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                AumsError::General(
                    "Unexpected response from /direct/assignment/my.json".to_string(),
                )
            })?;
        Ok(items.iter().map(Assignment::from_json).collect())
    }

    pub async fn get_sites(&self) -> Result<Vec<Site>> {
        let url = format!("{}?limit=500", self.config.sites_url());
        let payload = self.get_json(&url).await?;
        let Some(items) = payload.get("site_collection").and_then(|v| v.as_array()) else {
            return Ok(Vec::new());
        };
        Ok(items.iter().map(|v| Site::from_json(v, "")).collect())
    }

    pub async fn get_site(&self, site_id: &str) -> Option<Site> {
        let resp = self
            .request_with_retry(Method::GET, &self.config.site_url(site_id), |r| r)
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let ct = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !ct.contains("application/json") {
            return None;
        }
        let val = resp.json::<Value>().await.ok()?;
        Some(Site::from_json(&val, site_id))
    }

    pub async fn resolve_sites(
        &self,
        assignments: &[Assignment],
        refresh: bool,
        include_membership: bool,
    ) -> HashMap<String, Site> {
        let mut site_map: HashMap<String, Site> = HashMap::new();
        if !refresh {
            for (id, cached) in load_sites_cache() {
                site_map.insert(id, Site::from_cached(&cached));
            }
        }
        if (include_membership || refresh)
            && let Ok(sites) = self.get_sites().await
        {
            for s in sites {
                if !s.id.is_empty() {
                    site_map.insert(s.id.clone(), s);
                }
            }
        }

        let missing: Vec<String> = assignments
            .iter()
            .map(|a| a.site_id.clone())
            .filter(|id| !id.is_empty() && !site_map.contains_key(id))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let fetched: Vec<(String, Site)> = stream::iter(missing)
            .map(|id| async move {
                let site = self.get_site(&id).await.unwrap_or_else(|| Site {
                    id: id.clone(),
                    title: format!("Site {id}"),
                    description: String::new(),
                    short_description: String::new(),
                });
                (id, site)
            })
            .buffer_unordered(4)
            .collect()
            .await;

        for (id, site) in fetched {
            site_map.insert(id, site);
        }

        let to_cache = site_map
            .iter()
            .map(|(k, v)| (k.clone(), v.to_cached()))
            .collect();
        let _ = save_sites_cache(&to_cache);
        site_map
    }

    async fn statuses_from_tool(&self, url: &str) -> Option<(HashMap<String, String>, String)> {
        let resp = self
            .request_with_retry(Method::GET, url, |r| r)
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let final_url = resp.url().to_string();
        let html = resp.text().await.ok()?;
        let statuses = parse_assignment_statuses(&html);
        if statuses.is_empty() {
            return None;
        }
        Some((statuses, final_url))
    }

    pub async fn get_assignment_statuses(
        &self,
        site_id: &str,
        cached_tool_url: Option<&str>,
    ) -> Option<(HashMap<String, String>, String)> {
        if let Some(url) = cached_tool_url {
            if let Some(res) = self.statuses_from_tool(url).await {
                return Some(res);
            }
            debug!("cached Assignments URL failed for site {site_id}: {url}");
        }

        let site_page_url = format!("{}/portal/site/{site_id}", self.config.root());
        let resp = self
            .request_with_retry(Method::GET, &site_page_url, |r| r)
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let base_url = resp.url().clone();
        let html = resp.text().await.ok()?;

        let links: Vec<String> = {
            let doc = Html::parse_document(&html);
            let a_sel = Selector::parse("a[href]").unwrap();
            let mut out = Vec::new();
            for anchor in doc.select(&a_sel) {
                let text = anchor
                    .text()
                    .collect::<String>()
                    .trim()
                    .to_ascii_lowercase();
                if !text.starts_with("assignment") {
                    continue;
                }
                let Some(href) = anchor.value().attr("href") else {
                    continue;
                };
                let Ok(abs) = base_url.join(href) else {
                    continue;
                };
                if abs.scheme() != "http" && abs.scheme() != "https" {
                    continue;
                }
                let abs_str = abs.to_string();
                let mut variants = vec![abs_str.clone()];
                if abs_str.contains("/tool-reset/") {
                    variants.push(abs_str.replace("/tool-reset/", "/tool/"));
                } else if abs_str.contains("/tool/") {
                    variants.push(abs_str.replace("/tool/", "/tool-reset/"));
                }
                for v in variants {
                    if !out.contains(&v) {
                        out.push(v);
                    }
                }
            }
            out
        };

        for link in links {
            if let Some(res) = self.statuses_from_tool(&link).await {
                return Some(res);
            }
        }
        None
    }

    pub async fn apply_submission_statuses(
        &self,
        assignments: &mut [Assignment],
        candidate_ids: &HashSet<String>,
    ) {
        const STATUS_CACHE_TTL: f64 = 14.0 * 24.0 * 3600.0;

        let site_ids: Vec<String> = assignments
            .iter()
            .filter(|a| candidate_ids.contains(&a.id) && !a.site_id.is_empty())
            .map(|a| a.site_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        if site_ids.is_empty() {
            return;
        }

        let mut tool_urls = load_tool_urls();
        let mut cached = load_submission_statuses();

        let fetched: Vec<(String, Option<ToolStatuses>)> = stream::iter(site_ids)
            .map(|site_id| {
                let cached_url = tool_urls.get(&site_id).cloned();
                async move {
                    let res = self
                        .get_assignment_statuses(&site_id, cached_url.as_deref())
                        .await;
                    (site_id, res)
                }
            })
            .buffer_unordered(3)
            .collect()
            .await;

        let now_ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);

        let mut by_site: HashMap<String, HashMap<String, String>> = HashMap::new();
        for (site_id, res) in fetched {
            if let Some((statuses, working_url)) = res {
                tool_urls.insert(site_id.clone(), working_url);
                by_site.insert(site_id, statuses);
            }
        }

        for a in assignments.iter() {
            if !candidate_ids.contains(&a.id) {
                continue;
            }
            if let Some(statuses) = by_site.get(&a.site_id)
                && let Some(st) = statuses.get(&a.id).or_else(|| statuses.get(&a.title))
            {
                if is_submitted_status(st) {
                    cached.insert(
                        a.id.clone(),
                        CachedSubmissionStatus {
                            status: st.clone(),
                            site_id: a.site_id.clone(),
                            saved_at: now_ts,
                        },
                    );
                } else {
                    cached.remove(&a.id);
                }
            }
        }

        let _ = save_tool_urls(&tool_urls);
        let _ = save_submission_statuses(&cached);

        for a in assignments.iter_mut() {
            if let Some(statuses) = by_site.get(&a.site_id)
                && let Some(st) = statuses.get(&a.id).or_else(|| statuses.get(&a.title))
            {
                a.with_submission_status(Some(st), true);
                continue;
            }
            if !a.allow_resubmission
                && let Some(entry) = cached.get(&a.id)
                && now_ts - entry.saved_at <= STATUS_CACHE_TTL
                && is_submitted_status(&entry.status)
            {
                a.with_submission_status(Some(&entry.status), true);
            }
        }
    }

    async fn fetch_attendance_form(&self) -> Result<(String, AttendanceForm)> {
        let url = self.config.attendance_url();
        let service_url = self.config.service_url();
        let page = self
            .request_with_retry(Method::GET, &url, |r| {
                r.query(&[
                    ("action", "UMS-ATD_INIT_ATDREPORTSTUD_SCREEN"),
                    ("isMenu", "true"),
                ])
                .header(REFERER, &service_url)
            })
            .await?;

        if !page.status().is_success() {
            return Err(AumsError::PortalExpired);
        }
        let page_url = page.url().to_string();
        let page_html = page.text().await.unwrap_or_default();
        let Some(form) = parse_attendance_form(&page_html) else {
            return Err(AumsError::PortalExpired);
        };
        Ok((page_url, form))
    }

    pub async fn get_attendance(
        &self,
        semester: Option<&str>,
    ) -> Result<(String, Vec<AttendanceRecord>)> {
        let (label, records, _) = self.get_attendance_with_semesters(semester).await?;
        Ok((label, records))
    }

    pub async fn get_attendance_with_semesters(
        &self,
        semester: Option<&str>,
    ) -> Result<(String, Vec<AttendanceRecord>, Vec<String>)> {
        let (page_url, form) = self.fetch_attendance_form().await?;
        let labels: Vec<String> = form.semesters.iter().map(|(k, _)| k.clone()).collect();
        let sem_map: HashMap<&str, &str> = form
            .semesters
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        if let Some(wanted) = semester
            && !sem_map.contains_key(wanted)
        {
            return Err(AumsError::General(format!(
                "Unknown semester {wanted:?}. Available: {}",
                labels.join(", ")
            )));
        }

        // AUMS lists semesters oldest first; try newest first when unspecified.
        let candidates: Vec<(String, String)> = match semester {
            Some(wanted) => vec![(wanted.to_string(), sem_map[wanted].to_string())],
            None => form.semesters.into_iter().rev().collect(),
        };

        for (label, value) in candidates {
            let mut post_data = form.fields.clone();
            post_data.insert(SEMESTER_FIELD.to_string(), value);
            post_data.insert(
                ACTION_FIELD.to_string(),
                "UMS-ATD_SHOW_ATDSUMMARY_SCREEN".to_string(),
            );

            let resp = self
                .request_with_retry(Method::POST, &page_url, |r| {
                    r.header(REFERER, &page_url).form(&post_data)
                })
                .await?;

            let status = resp.status();
            let html = resp.text().await.unwrap_or_default();
            let records = if status.is_success() {
                parse_attendance(&html)
                    .map_err(|e| AumsError::General(format!("Could not read attendance: {e}")))?
            } else {
                None
            };

            let Some(records) = records else {
                return Err(AumsError::General(format!(
                    "No attendance table for semester {label} (HTTP {status})"
                )));
            };

            if !records.is_empty() || semester.is_some() {
                return Ok((label, records, labels));
            }
        }

        Err(AumsError::General(
            "AUMS has no attendance for any semester yet".to_string(),
        ))
    }

    async fn fetch_report_page(
        &self,
        url: &str,
        init_action: &str,
    ) -> Result<(String, ReportForm)> {
        let service_url = self.config.service_url();
        let page = self
            .request_with_retry(Method::GET, url, |r| {
                r.query(&[("action", init_action), ("isMenu", "true")])
                    .header(REFERER, &service_url)
            })
            .await?;
        if !page.status().is_success() {
            return Err(AumsError::PortalExpired);
        }
        let page_url = page.url().to_string();
        let page_html = page.text().await.unwrap_or_default();
        let Some(form) = parse_report_form(&page_html) else {
            return Err(AumsError::PortalExpired);
        };
        Ok((page_url, form))
    }

    async fn post_report_form(
        &self,
        page_url: &str,
        form: &ReportForm,
        select_value: &str,
        select_action: &str,
    ) -> Result<String> {
        let mut post_data = form.fields.clone();
        post_data.insert(STEP_FIELD.to_string(), select_value.to_string());
        post_data.insert(REPORT_ACTION_FIELD.to_string(), select_action.to_string());
        let resp = self
            .request_with_retry(Method::POST, page_url, |r| {
                r.header(REFERER, page_url).form(&post_data)
            })
            .await?;
        let status = resp.status();
        let html = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(AumsError::General(format!(
                "AUMS report request failed (HTTP {status})"
            )));
        }
        Ok(html)
    }

    pub async fn get_marks(&self) -> Result<MarksReport> {
        let url = self.config.marks_url();
        let (page_url, form) = self.fetch_report_page(&url, MARKS_INIT_ACTION).await?;
        let (label, value) = current_semester(&form.semesters).ok_or_else(|| {
            AumsError::General("No semester options found in AUMS marks page".to_string())
        })?;
        let html = self
            .post_report_form(&page_url, &form, &value, MARKS_SELECT_ACTION)
            .await?;
        let mut report = parse_marks(&html).ok_or_else(|| {
            AumsError::General("Could not read marks table from AUMS".to_string())
        })?;
        report.semester = label;
        Ok(report)
    }

    pub async fn get_grades(&self, semester: Option<&str>) -> Result<GradesReport> {
        let (report, _) = self.get_grades_with_semesters(semester).await?;
        Ok(report)
    }

    pub async fn get_grades_with_semesters(
        &self,
        semester: Option<&str>,
    ) -> Result<(GradesReport, Vec<String>)> {
        // The marks selector stops at the current term; the grades selector also
        // lists future terms, so use the marks page to identify past/current ones.
        let marks_url = self.config.marks_url();
        let (_, marks_form) = self
            .fetch_report_page(&marks_url, MARKS_INIT_ACTION)
            .await?;
        let (current_label, _) = current_semester(&marks_form.semesters).ok_or_else(|| {
            AumsError::General("No semester options found in AUMS marks page".to_string())
        })?;

        let url = self.config.grades_url();
        let (page_url, form) = self.fetch_report_page(&url, GRADES_INIT_ACTION).await?;
        let available: Vec<String> = marks_form
            .semesters
            .iter()
            .map(|(label, _)| label.clone())
            .filter(|label| form.semesters.iter().any(|(l, _)| l == label))
            .collect();

        let (label, value) = match semester {
            Some(wanted) => {
                let Some(option) = available
                    .iter()
                    .find(|label| label.as_str() == wanted)
                    .and_then(|label| {
                        form.semesters
                            .iter()
                            .find(|(candidate, _)| candidate == label)
                    })
                    .cloned()
                else {
                    return Err(AumsError::General(format!(
                        "Unknown semester {wanted:?}. Available: {}",
                        available.join(", ")
                    )));
                };
                option
            }
            None => {
                let Some(option) = form
                    .semesters
                    .iter()
                    .find(|(label, _)| label == &current_label)
                    .cloned()
                else {
                    return Err(AumsError::General(format!(
                        "Current semester {current_label} not offered on AUMS grades page"
                    )));
                };
                option
            }
        };
        let html = self
            .post_report_form(&page_url, &form, &value, GRADES_SELECT_ACTION)
            .await?;
        let mut report = parse_grades(&html).ok_or_else(|| {
            AumsError::General("Could not read grades table from AUMS".to_string())
        })?;
        report.semester = label;
        Ok((report, available))
    }

    pub async fn fetch_assignments_enriched(
        &self,
        now: DateTime<Utc>,
        tz: Tz,
        lookahead_days: i64,
        include_all: bool,
        course: Option<&str>,
        refresh: bool,
    ) -> Result<(Vec<Assignment>, HashMap<String, Site>)> {
        let mut parsed = self.get_assignments().await?;
        let site_map = self.resolve_sites(&parsed, refresh, false).await;

        let candidates = filter_assignments(
            &parsed,
            now,
            tz,
            &AssignmentFilter {
                lookahead_days,
                include_all,
                include_submitted: true,
                course,
            },
            &site_map,
        );
        let candidate_ids: HashSet<String> = candidates.iter().map(|a| a.id.clone()).collect();
        self.apply_submission_statuses(&mut parsed, &candidate_ids)
            .await;

        let selected = filter_assignments(
            &parsed,
            now,
            tz,
            &AssignmentFilter {
                lookahead_days,
                include_all,
                include_submitted: include_all,
                course,
            },
            &site_map,
        );
        Ok((selected, site_map))
    }
}

fn extract_login_error(html: &str) -> String {
    let doc = Html::parse_document(html);
    for sel_str in [".errors", ".alert", ".alert-danger", "#msg", ".error"] {
        if let Ok(sel) = Selector::parse(sel_str)
            && let Some(node) = doc.select(&sel).next()
        {
            let text = node
                .text()
                .collect::<Vec<_>>()
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if !text.is_empty() {
                return text;
            }
        }
    }
    "CAS rejected the login. Check your username and password.".to_string()
}
