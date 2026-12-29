use crate::attendance::{AttendanceRecord, overall_summary};
use crate::grades::{GradesReport, MarksReport};
use crate::models::{Assignment, AssignmentBucket, Site};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::Serialize;
use std::collections::HashMap;

#[derive(Serialize)]
struct JsonAssignment<'a> {
    id: &'a str,
    course: String,
    course_code: &'a str,
    course_id: &'a str,
    title: &'a str,
    bucket: AssignmentBucket,
    time_to_submit: String,
    status: &'a str,
    due_local: Option<String>,
    close_local: Option<String>,
    submission_status: Option<&'a str>,
    submission_status_known: bool,
    submitted: bool,
}

pub fn print_assignments_table(
    assignments: &[Assignment],
    site_map: &HashMap<String, Site>,
    now: DateTime<Utc>,
    tz: Tz,
    as_json: bool,
) -> anyhow::Result<()> {
    if as_json {
        let items: Vec<JsonAssignment> = assignments
            .iter()
            .map(|a| {
                let site = site_map.get(&a.site_id);
                JsonAssignment {
                    id: &a.id,
                    course: site.map(Site::display).unwrap_or_else(|| a.site_id.clone()),
                    course_code: site.map(Site::code).unwrap_or(&a.site_id),
                    course_id: &a.site_id,
                    title: &a.title,
                    bucket: a.bucket(now),
                    time_to_submit: a.time_to_submit(now),
                    status: &a.status,
                    due_local: a.due_local(tz).map(|d| d.to_rfc3339()),
                    close_local: a.close_at.map(|d| d.with_timezone(&tz).to_rfc3339()),
                    submission_status: a.submission_status.as_deref(),
                    submission_status_known: a.submission_status_known,
                    submitted: a.submitted,
                }
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }

    if assignments.is_empty() {
        println!("AUMS · All clear — no matching assignments.");
        return Ok(());
    }

    let pending = assignments
        .iter()
        .filter(|a| a.bucket(now) == AssignmentBucket::Pending)
        .count();
    let late = assignments
        .iter()
        .filter(|a| a.bucket(now) == AssignmentBucket::LateAllowed)
        .count();
    let overdue = assignments
        .iter()
        .filter(|a| a.bucket(now) == AssignmentBucket::Overdue)
        .count();

    println!(
        "AUMS · {} pending · {} late-ok · {} overdue",
        pending, late, overdue
    );
    println!(
        "{:<10} {:<15} {:<10} {:<18} ASSIGNMENT",
        "BUCKET", "DUE", "COURSE", "TIME TO SUBMIT"
    );
    for a in assignments {
        let bucket = a.bucket(now).label();
        let due_str = a
            .due_local(tz)
            .map(|d| d.format("%d %b %H:%M").to_string())
            .unwrap_or_else(|| "—".to_string());
        let course = site_map
            .get(&a.site_id)
            .map(Site::code)
            .unwrap_or(&a.site_id);
        let tts = a.time_to_submit(now);
        println!(
            "{:<10} {:<15} {:<10} {:<18} {}",
            bucket, due_str, course, tts, a.title
        );
    }
    Ok(())
}

#[derive(Serialize)]
struct JsonAttendance<'a> {
    course: &'a str,
    name: &'a str,
    kind: &'a str,
    period: &'a str,
    classes: f64,
    attended: f64,
    percent: Option<f64>,
    counted: bool,
    below_minimum: bool,
    can_miss: Option<i64>,
    must_attend: Option<i64>,
}

pub fn print_attendance_table(
    semester: &str,
    records: &[AttendanceRecord],
    minimum: u32,
    as_json: bool,
) -> anyhow::Result<()> {
    if as_json {
        let items: Vec<JsonAttendance> = records
            .iter()
            .map(|r| JsonAttendance {
                course: &r.code,
                name: &r.name,
                kind: &r.kind,
                period: &r.period,
                classes: r.total.as_f64(),
                attended: r.attended.as_f64(),
                percent: r.percent().map(|p| (p * 100.0).round() / 100.0),
                counted: r.counted(),
                below_minimum: r.is_below(minimum),
                can_miss: r.can_miss(minimum),
                must_attend: r.must_attend(minimum),
            })
            .collect();
        let overall = overall_summary(records).map(|o| {
            serde_json::json!({
                "classes": o.total.as_f64(),
                "attended": o.attended.as_f64(),
                "percent": o.percent().map(|p| (p * 100.0).round() / 100.0),
                "below_minimum": o.is_below(minimum),
                "can_miss": o.can_miss(minimum),
                "must_attend": o.must_attend(minimum),
            })
        });
        let payload = serde_json::json!({
            "semester": semester,
            "minimum": minimum,
            "overall": overall,
            "attendance": items,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    let overall_line = overall_summary(records)
        .map(|o| {
            let pct = o
                .percent()
                .map(|p| format!("{p:.1}%"))
                .unwrap_or_else(|| "—".into());
            format!(
                " · Overall {}/{} ({pct}) · {}",
                o.attended.format_compact(),
                o.total.format_compact(),
                o.margin_phrase(minimum)
            )
        })
        .unwrap_or_default();

    println!("AUMS · Semester {semester} · min {minimum}%{overall_line}");
    if records.is_empty() {
        println!("No attendance records.");
        return Ok(());
    }
    println!(
        "{:<10} {:<6} {:>10} {:>8}  {:<22} NAME",
        "COURSE", "TYPE", "ATT/TOT", "PCT", "MARGIN"
    );
    for r in records {
        let att_tot = format!(
            "{}/{}",
            r.attended.format_compact(),
            r.total.format_compact()
        );
        let pct = r
            .percent()
            .map(|p| format!("{p:.1}%"))
            .unwrap_or_else(|| "—".to_string());
        let margin = r.margin_phrase(minimum);
        println!(
            "{:<10} {:<6} {:>10} {:>8}  {:<22} {}",
            r.code, r.kind, att_tot, pct, margin, r.name
        );
    }
    Ok(())
}

pub fn print_marks_table(report: &MarksReport, as_json: bool) -> anyhow::Result<()> {
    if as_json {
        println!("{}", serde_json::to_string_pretty(report)?);
        return Ok(());
    }

    println!("AUMS · Semester {} · marks", report.semester);
    if report.rows.is_empty() {
        println!("No published marks for this semester.");
        return Ok(());
    }
    println!(
        "{:<10} {:<26} {:<14} {:<10} MARK",
        "COURSE", "EXAM", "PERIOD", "TYPE"
    );
    for row in &report.rows {
        for (idx, value) in row.values.iter().enumerate() {
            let Some(mark) = value else {
                continue;
            };
            let course = report.courses.get(idx).map(String::as_str).unwrap_or("—");
            println!(
                "{:<10} {:<26} {:<14} {:<10} {}",
                course, row.exam, row.period, row.exam_type, mark
            );
        }
    }
    Ok(())
}

pub fn print_grades_table(report: &GradesReport, as_json: bool) -> anyhow::Result<()> {
    if as_json {
        println!("{}", serde_json::to_string_pretty(report)?);
        return Ok(());
    }

    let mut summary = format!("AUMS · Semester {} · grades", report.semester);
    if let Some(sgpa) = &report.sgpa {
        summary.push_str(&format!(" · SGPA {sgpa}"));
    }
    if let Some(cgpa) = &report.cgpa {
        summary.push_str(&format!(" · CGPA {cgpa}"));
    }
    println!("{summary}");
    if report.grades.is_empty() {
        println!("No grades published for this semester.");
        return Ok(());
    }
    println!("{:<8} {:<12} NAME", "GRADE", "CODE");
    for record in &report.grades {
        println!("{:<8} {:<12} {}", record.grade, record.code, record.name);
    }
    Ok(())
}

pub fn print_courses_table(site_map: &HashMap<String, Site>, assignments: &[Assignment]) {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for a in assignments {
        *counts.entry(a.site_id.as_str()).or_default() += 1;
    }
    let mut sites: Vec<&Site> = site_map.values().collect();
    sites.sort_by_key(|s| s.code().to_ascii_lowercase());
    println!("AUMS · {} courses", sites.len());
    println!("{:<12} {:>11}  SECTION", "CODE", "ASSIGNMENTS");
    for s in sites {
        let cnt = counts.get(s.id.as_str()).copied().unwrap_or(0);
        let section = if s.short_description.is_empty() || s.short_description == s.title {
            "—"
        } else {
            &s.short_description
        };
        println!("{:<12} {:>11}  {}", s.code(), cnt, section);
    }
}

pub fn notify_assignments(
    assignments: &[Assignment],
    site_map: &HashMap<String, Site>,
    now: DateTime<Utc>,
) {
    let pending: Vec<&Assignment> = assignments
        .iter()
        .filter(|a| a.bucket(now) == AssignmentBucket::Pending)
        .collect();
    let late: Vec<&Assignment> = assignments
        .iter()
        .filter(|a| a.bucket(now) == AssignmentBucket::LateAllowed)
        .collect();
    let overdue: Vec<&Assignment> = assignments
        .iter()
        .filter(|a| a.bucket(now) == AssignmentBucket::Overdue)
        .collect();

    if pending.is_empty() && late.is_empty() && overdue.is_empty() {
        return;
    }

    let summary = format!(
        "AUMS: {} pending, {} late ok, {} overdue",
        pending.len(),
        late.len(),
        overdue.len()
    );
    let mut lines = Vec::new();
    for a in pending.iter().chain(late.iter()).take(4) {
        let code = site_map
            .get(&a.site_id)
            .map(Site::code)
            .unwrap_or(&a.site_id);
        lines.push(format!("• {code}: {} ({})", a.title, a.time_to_submit(now)));
    }
    let urgency = if !overdue.is_empty() || !late.is_empty() {
        "critical"
    } else {
        "normal"
    };
    send_desktop_notification(&summary, &lines.join("\n"), urgency);
}

pub fn notify_attendance(semester: &str, records: &[AttendanceRecord], minimum: u32) {
    let low: Vec<&AttendanceRecord> = records
        .iter()
        .filter(|r| r.counted() && r.is_below(minimum))
        .collect();
    let overall = overall_summary(records);

    let title = if low.is_empty() {
        format!("AUMS Attendance (S{semester}): All >= {minimum}%")
    } else {
        format!(
            "AUMS Attendance Alert (S{semester}): {} below {minimum}%",
            low.len()
        )
    };

    let mut lines = Vec::new();
    if let Some(o) = overall {
        let pct = o
            .percent()
            .map(|p| format!("{p:.1}%"))
            .unwrap_or_else(|| "—".into());
        lines.push(format!("Overall: {pct} ({})", o.margin_phrase(minimum)));
    }
    for r in low.iter().take(4) {
        let pct = r
            .percent()
            .map(|p| format!("{p:.1}%"))
            .unwrap_or_else(|| "—".into());
        lines.push(format!(
            "• {} ({pct}): {}",
            r.code,
            r.margin_phrase(minimum)
        ));
    }

    let urgency = if low.is_empty() { "normal" } else { "critical" };
    send_desktop_notification(&title, &lines.join("\n"), urgency);
}

fn send_desktop_notification(summary: &str, body: &str, urgency: &str) {
    let _ = std::process::Command::new("notify-send")
        .args(["-a", "aums", "-u", urgency, summary, body])
        .status();
}
