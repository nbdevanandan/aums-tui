use crate::config::CachedSite;
use chrono::{DateTime, Duration, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub fn is_submitted_status(status: &str) -> bool {
    let lower = status.trim().to_ascii_lowercase();
    lower.starts_with("submitted")
        || lower.starts_with("resubmitted")
        || lower.starts_with("returned")
        || lower.starts_with("graded")
}

pub fn parse_sakai_datetime(value: Option<&Value>) -> Option<DateTime<Utc>> {
    let v = value?;
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
            return Some(dt.with_timezone(&Utc));
        }
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S") {
            return Some(Utc.from_utc_datetime(&naive));
        }
        return None;
    }
    if let Some(obj) = v.as_object()
        && let Some(sec) = obj.get("epochSecond").and_then(|x| x.as_i64())
    {
        return DateTime::from_timestamp(sec, 0);
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Site {
    pub id: String,
    pub title: String,
    pub description: String,
    pub short_description: String,
}

impl Site {
    pub fn from_json(raw: &Value, fallback_id: &str) -> Self {
        let id = raw
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_id)
            .to_string();
        let title = raw
            .get("entityTitle")
            .or_else(|| raw.get("title"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let description = raw
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let short_description = raw
            .get("shortDescription")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        Self {
            id,
            title,
            description,
            short_description,
        }
    }

    pub fn from_cached(c: &CachedSite) -> Self {
        Self {
            id: c.id.clone(),
            title: c.title.clone(),
            description: c.description.clone(),
            short_description: c.short_description.clone(),
        }
    }

    pub fn to_cached(&self) -> CachedSite {
        CachedSite {
            id: self.id.clone(),
            title: self.title.clone(),
            description: self.description.clone(),
            short_description: self.short_description.clone(),
        }
    }

    pub fn code(&self) -> &str {
        if let Some((_, tail)) = self.title.rsplit_once('.') {
            let trimmed = tail.trim();
            if !trimmed.is_empty() {
                return trimmed;
            }
        }
        let trimmed = self.title.trim();
        if trimmed.is_empty() {
            &self.id
        } else {
            trimmed
        }
    }

    pub fn display(&self) -> String {
        let extra = if !self.short_description.is_empty() {
            &self.short_description
        } else {
            &self.description
        };
        if !extra.is_empty() && extra != self.code() {
            format!("{} ({extra})", self.code())
        } else {
            self.code().to_string()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssignmentBucket {
    /// Open / upcoming assignment, not yet past due.
    Pending,
    /// Past due date, but late submission is still accepted (close_at/drop_at in future or status != CLOSED).
    LateAllowed,
    /// Past due date and closed (no longer accepting submissions).
    Overdue,
    /// Already submitted / returned / graded.
    Submitted,
    /// Closed without a due date.
    Closed,
}

impl AssignmentBucket {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::LateAllowed => "late ok",
            Self::Overdue => "overdue",
            Self::Submitted => "submitted",
            Self::Closed => "closed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Assignment {
    pub id: String,
    pub site_id: String,
    pub title: String,
    pub status: String,
    pub due: Option<DateTime<Utc>>,
    pub open_at: Option<DateTime<Utc>>,
    pub close_at: Option<DateTime<Utc>>,
    pub drop_at: Option<DateTime<Utc>>,
    pub draft: bool,
    pub submission_type: String,
    pub allow_resubmission: bool,
    pub submission_status: Option<String>,
    pub submitted: bool,
    pub submission_status_known: bool,
}

impl Assignment {
    pub fn from_json(raw: &Value) -> Self {
        let id = raw
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let site_id = raw
            .get("context")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let title = raw
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("(untitled)")
            .trim()
            .to_string();
        let status = raw
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("UNKNOWN")
            .to_uppercase();
        let due = parse_sakai_datetime(raw.get("dueTimeString"))
            .or_else(|| parse_sakai_datetime(raw.get("dueTime")));
        let open_at = parse_sakai_datetime(raw.get("openTimeString"))
            .or_else(|| parse_sakai_datetime(raw.get("openTime")));
        let close_at = parse_sakai_datetime(raw.get("closeTimeString"))
            .or_else(|| parse_sakai_datetime(raw.get("closeTime")));
        let drop_at = parse_sakai_datetime(raw.get("dropDeadTimeString"))
            .or_else(|| parse_sakai_datetime(raw.get("dropDeadTime")));
        let draft = raw.get("draft").and_then(|v| v.as_bool()).unwrap_or(false);
        let submission_type = raw
            .get("submissionType")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let allow_resubmission = raw
            .get("allowResubmission")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        Self {
            id,
            site_id,
            title,
            status,
            due,
            open_at,
            close_at,
            drop_at,
            draft,
            submission_type,
            allow_resubmission,
            submission_status: None,
            submitted: false,
            submission_status_known: false,
        }
    }

    pub fn with_submission_status(&mut self, status: Option<&str>, known: bool) {
        let cleaned = status.map(str::trim).filter(|s| !s.is_empty());
        self.submission_status = cleaned.map(ToString::to_string);
        self.submitted = cleaned.map(is_submitted_status).unwrap_or(false);
        self.submission_status_known = known;
    }

    /// Segregate into Pending / LateAllowed / Overdue / Submitted / Closed.
    pub fn bucket(&self, now: DateTime<Utc>) -> AssignmentBucket {
        if self.submitted {
            return AssignmentBucket::Submitted;
        }
        let is_past_due = self.due.map(|d| d < now).unwrap_or(false);
        if is_past_due {
            let late_cutoff = self.close_at.or(self.drop_at);
            let late_open = match late_cutoff {
                Some(cutoff) => cutoff > now && self.status != "CLOSED",
                None => self.status != "CLOSED",
            };
            if late_open {
                AssignmentBucket::LateAllowed
            } else {
                AssignmentBucket::Overdue
            }
        } else if self.status == "CLOSED" {
            AssignmentBucket::Closed
        } else {
            AssignmentBucket::Pending
        }
    }

    /// Human-readable time-to-submit phrase.
    pub fn time_to_submit(&self, now: DateTime<Utc>) -> String {
        match self.bucket(now) {
            AssignmentBucket::Submitted => self
                .submission_status
                .as_deref()
                .unwrap_or("submitted")
                .to_string(),
            AssignmentBucket::Closed => "closed".to_string(),
            AssignmentBucket::Pending => match self.due {
                Some(due) => format!("due in {}", format_duration(due - now)),
                None => "open (no due date)".to_string(),
            },
            AssignmentBucket::LateAllowed => {
                if let Some(cutoff) = self.close_at.or(self.drop_at).filter(|c| *c > now) {
                    format!("late · {} left to submit", format_duration(cutoff - now))
                } else if let Some(due) = self.due {
                    format!("late by {} (still open)", format_duration(now - due))
                } else {
                    "late submission open".to_string()
                }
            }
            AssignmentBucket::Overdue => match self.due {
                Some(due) => format!("overdue by {} (closed)", format_duration(now - due)),
                None => "overdue (closed)".to_string(),
            },
        }
    }

    pub fn due_local(&self, tz: Tz) -> Option<DateTime<Tz>> {
        self.due.map(|d| d.with_timezone(&tz))
    }

    pub fn days_left(&self, now: DateTime<Utc>, tz: Tz) -> Option<i64> {
        let due_date = self.due?.with_timezone(&tz).date_naive();
        let now_date = now.with_timezone(&tz).date_naive();
        Some((due_date - now_date).num_days())
    }
}

pub fn format_duration(dur: Duration) -> String {
    let secs = dur.num_seconds().max(0);
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else if mins > 0 {
        format!("{mins}m")
    } else {
        "<1m".to_string()
    }
}

pub struct AssignmentFilter<'a> {
    pub lookahead_days: i64,
    pub include_all: bool,
    pub include_submitted: bool,
    pub course: Option<&'a str>,
}

pub fn filter_assignments(
    assignments: &[Assignment],
    now: DateTime<Utc>,
    tz: Tz,
    filter: &AssignmentFilter<'_>,
    site_map: &HashMap<String, Site>,
) -> Vec<Assignment> {
    let wanted = filter
        .course
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| !c.is_empty());
    let mut selected: Vec<Assignment> = assignments
        .iter()
        .filter(|a| {
            if a.draft {
                return false;
            }
            if a.submitted && !filter.include_submitted {
                return false;
            }
            if let Some(ref w) = wanted {
                let mut haystack = HashSet::new();
                haystack.insert(a.site_id.to_ascii_lowercase());
                if let Some(site) = site_map.get(&a.site_id) {
                    haystack.insert(site.code().to_ascii_lowercase());
                    haystack.insert(site.title.to_ascii_lowercase());
                }
                if !haystack.contains(w) {
                    return false;
                }
            }
            if !filter.include_all {
                match a.days_left(now, tz) {
                    None => {
                        if a.status != "OPEN" && a.status != "DUE" {
                            return false;
                        }
                    }
                    Some(days) => {
                        if days < -filter.lookahead_days || days > filter.lookahead_days {
                            return false;
                        }
                    }
                }
            }
            true
        })
        .cloned()
        .collect();

    selected.sort_by(|a, b| {
        let ord = a
            .due
            .is_none()
            .cmp(&b.due.is_none())
            .then_with(|| a.due.cmp(&b.due))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
        if filter.include_all {
            ord.reverse()
        } else {
            ord
        }
    });
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_assignment(
        status: &str,
        due_offset_hours: i64,
        close_offset_hours: Option<i64>,
    ) -> Assignment {
        let now = Utc::now();
        Assignment {
            id: "a1".into(),
            site_id: "s1".into(),
            title: "Lab 1".into(),
            status: status.into(),
            due: Some(now + Duration::hours(due_offset_hours)),
            open_at: None,
            close_at: close_offset_hours.map(|h| now + Duration::hours(h)),
            drop_at: None,
            draft: false,
            submission_type: String::new(),
            allow_resubmission: false,
            submission_status: None,
            submitted: false,
            submission_status_known: true,
        }
    }

    #[test]
    fn segregates_pending_late_ok_and_overdue() {
        let now = Utc::now();
        let pending = sample_assignment("OPEN", 24, Some(48));
        assert_eq!(pending.bucket(now), AssignmentBucket::Pending);
        assert!(pending.time_to_submit(now).starts_with("due in "));

        let late_ok = sample_assignment("OPEN", -5, Some(12));
        assert_eq!(late_ok.bucket(now), AssignmentBucket::LateAllowed);
        assert!(late_ok.time_to_submit(now).contains("left to submit"));

        let overdue = sample_assignment("CLOSED", -10, Some(-2));
        assert_eq!(overdue.bucket(now), AssignmentBucket::Overdue);
        assert!(overdue.time_to_submit(now).starts_with("overdue by "));
    }
}
