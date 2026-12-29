use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const STEP_FIELD: &str = "htmlPageTopContainer_selectStep";
pub const ACTION_FIELD: &str = "htmlPageTopContainer_action";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarkRow {
    pub exam: String,
    pub period: String,
    pub exam_type: String,
    pub values: Vec<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarksReport {
    pub semester: String,
    pub courses: Vec<String>,
    pub rows: Vec<MarkRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GradeRecord {
    pub semester: String,
    pub code: String,
    pub name: String,
    pub term: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub grade: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GradesReport {
    pub semester: String,
    pub cgpa: Option<String>,
    pub sgpa: Option<String>,
    pub grades: Vec<GradeRecord>,
}

pub struct ReportForm {
    pub fields: HashMap<String, String>,
    pub semesters: Vec<(String, String)>,
}

pub fn parse_report_form(html: &str) -> Option<ReportForm> {
    let doc = Html::parse_document(html);
    let select_sel = Selector::parse(&format!("select[name='{STEP_FIELD}']")).ok()?;
    let form_sel = Selector::parse("form").ok()?;
    let option_sel = Selector::parse("option").ok()?;
    let input_sel = Selector::parse("input").ok()?;
    let any_select_sel = Selector::parse("select").ok()?;

    let form = doc
        .select(&form_sel)
        .find(|f| f.select(&select_sel).next().is_some())?;
    let select = form.select(&select_sel).next()?;

    let mut semesters = Vec::new();
    for opt in select.select(&option_sel) {
        let val = opt.value().attr("value").unwrap_or("");
        if val.is_empty() || val == "0" {
            continue;
        }
        let label = opt.text().collect::<String>().trim().to_string();
        if !label.is_empty() {
            semesters.push((label, val.to_string()));
        }
    }

    let mut fields = HashMap::new();
    for inp in form.select(&input_sel) {
        let Some(name) = inp.value().attr("name") else {
            continue;
        };
        let kind = inp
            .value()
            .attr("type")
            .unwrap_or("text")
            .to_ascii_lowercase();
        if kind == "text" || kind == "hidden" {
            fields.insert(
                name.to_string(),
                inp.value().attr("value").unwrap_or("").to_string(),
            );
        }
    }
    for sel in form.select(&any_select_sel) {
        let Some(name) = sel.value().attr("name") else {
            continue;
        };
        let chosen = sel
            .select(&option_sel)
            .find(|o| o.value().attr("selected").is_some())
            .or_else(|| sel.select(&option_sel).next());
        if let Some(opt) = chosen {
            fields.insert(
                name.to_string(),
                opt.value().attr("value").unwrap_or("").to_string(),
            );
        }
    }

    Some(ReportForm { fields, semesters })
}

pub fn current_semester(semesters: &[(String, String)]) -> Option<(String, String)> {
    semesters
        .iter()
        .filter_map(|(label, value)| {
            label
                .trim()
                .parse::<u32>()
                .ok()
                .map(|n| (n, label.clone(), value.clone()))
        })
        .max_by_key(|(n, _, _)| *n)
        .map(|(_, label, value)| (label, value))
}

fn row_cells(row: scraper::ElementRef<'_>, cell_sel: &Selector) -> Vec<String> {
    row.select(cell_sel)
        .map(|c| {
            c.text()
                .collect::<Vec<_>>()
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn gpa_value(raw: &str) -> Option<String> {
    let value = raw.trim();
    let parsed: f64 = value.parse().ok()?;
    (parsed > 0.0).then(|| value.to_string())
}

fn parse_cgpa(doc: &Html, tr_sel: &Selector, cell_sel: &Selector) -> Option<String> {
    for row in doc.select(tr_sel) {
        let cells = row_cells(row, cell_sel);
        for (i, cell) in cells.iter().enumerate() {
            if cell.to_ascii_lowercase().contains("current cgpa") {
                let value = cells.iter().skip(i + 1).find(|c| !c.is_empty())?;
                return gpa_value(value);
            }
        }
    }
    None
}

pub fn parse_grades(html: &str) -> Option<GradesReport> {
    let doc = Html::parse_document(html);
    let table_sel = Selector::parse("table").ok()?;
    let tr_sel = Selector::parse("tr").ok()?;
    let cell_sel = Selector::parse("td, th").ok()?;
    let container_sel = Selector::parse("#Grades").ok()?;
    let has_container = doc.select(&container_sel).next().is_some();
    let cgpa = parse_cgpa(&doc, &tr_sel, &cell_sel);

    for table in doc.select(&table_sel) {
        // Skip outer layout tables that wrap inner tables.
        if table.select(&table_sel).nth(1).is_some() {
            continue;
        }

        let mut columns: Option<HashMap<String, usize>> = None;
        let mut grades = Vec::new();
        let mut sgpa = None;

        for row in table.select(&tr_sel) {
            let cells = row_cells(row, &cell_sel);

            if columns.is_none() {
                let headers: HashMap<String, usize> = cells
                    .iter()
                    .enumerate()
                    .map(|(i, h)| (h.to_ascii_lowercase(), i))
                    .collect();
                let required = [
                    "sem",
                    "course code",
                    "course name",
                    "academic term period",
                    "type",
                    "grade",
                ];
                if required.iter().all(|k| headers.contains_key(*k)) {
                    columns = Some(headers);
                }
                continue;
            }

            let cols = columns.as_ref().unwrap();
            if let Some(label_idx) = cells.iter().position(|c| c.eq_ignore_ascii_case("sgpa")) {
                if let Some(value) = cells.iter().skip(label_idx + 1).find(|c| !c.is_empty()) {
                    sgpa = gpa_value(value);
                }
                continue;
            }

            let code_idx = cols["course code"];
            if cells.len() <= code_idx || cells[code_idx].is_empty() {
                continue;
            }

            let get = |k: &str| -> Option<&str> { cells.get(cols[k]).map(String::as_str) };
            let (Some(semester), Some(code), Some(name), Some(term), Some(kind), Some(grade)) = (
                get("sem"),
                get("course code"),
                get("course name"),
                get("academic term period"),
                get("type"),
                get("grade"),
            ) else {
                continue;
            };

            grades.push(GradeRecord {
                semester: semester.to_string(),
                code: code.to_string(),
                name: name.to_string(),
                term: term.to_string(),
                kind: kind.to_string(),
                grade: grade.to_string(),
            });
        }

        if columns.is_some() {
            return Some(GradesReport {
                semester: String::new(),
                cgpa,
                sgpa,
                grades,
            });
        }
    }

    has_container.then(|| GradesReport {
        semester: String::new(),
        cgpa,
        sgpa: None,
        grades: Vec::new(),
    })
}

pub fn parse_marks(html: &str) -> Option<MarksReport> {
    let doc = Html::parse_document(html);
    let table_sel = Selector::parse("table").ok()?;
    let tr_sel = Selector::parse("tr").ok()?;
    let cell_sel = Selector::parse("td, th").ok()?;
    let container_sel = Selector::parse("#marks").ok()?;
    let has_container = doc.select(&container_sel).next().is_some();

    for table in doc.select(&table_sel) {
        // Skip outer layout tables that wrap inner tables.
        if table.select(&table_sel).nth(1).is_some() {
            continue;
        }

        let rows: Vec<Vec<String>> = table
            .select(&tr_sel)
            .map(|row| row_cells(row, &cell_sel))
            .collect();
        let Some(header_idx) = rows.iter().position(|row| {
            row.len() >= 3
                && row[0].eq_ignore_ascii_case("exam name")
                && row[1].eq_ignore_ascii_case("academic period")
                && row[2].eq_ignore_ascii_case("exam type")
        }) else {
            continue;
        };

        let courses = rows[header_idx][3..].to_vec();
        let mut marks = Vec::new();
        for row in rows.iter().skip(header_idx + 1) {
            if row.len() < 3 {
                continue;
            }
            let values: Vec<Option<String>> = (0..courses.len())
                .map(|i| {
                    row.get(3 + i)
                        .map(|v| v.trim())
                        .filter(|v| !v.is_empty())
                        .map(ToString::to_string)
                })
                .collect();
            if values.iter().all(Option::is_none) {
                continue;
            }
            marks.push(MarkRow {
                exam: row[0].clone(),
                period: row[1].clone(),
                exam_type: row[2].clone(),
                values,
            });
        }

        return Some(MarksReport {
            semester: String::new(),
            courses,
            rows: marks,
        });
    }

    has_container.then(|| MarksReport {
        semester: String::new(),
        courses: Vec::new(),
        rows: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_report_form_and_current_semester() {
        let html = r#"
        <form name="f" method="POST">
          <input type="hidden" name="Page_refIndex_hidden" value="8">
          <select name="htmlPageTopContainer_selectStep">
            <option value="0">Select</option>
            <option value="590">1</option>
            <option value="595" selected>6</option>
          </select>
        </form>
        "#;
        let form = parse_report_form(html).unwrap();
        assert_eq!(form.fields.get("Page_refIndex_hidden").unwrap(), "8");
        assert_eq!(form.semesters.len(), 2);
        assert_eq!(
            current_semester(&form.semesters),
            Some(("6".to_string(), "595".to_string()))
        );
    }

    #[test]
    fn parses_grades_and_gpa() {
        let html = r#"
        <table><tr><td>Current CGPA :</td><td>8.42</td></tr></table>
        <div id="Grades"><table>
          <tr><th>Sem</th><th>Course Code</th><th>Course Name</th><th>Academic Term Period</th><th>Type</th><th>Grade</th></tr>
          <tr><td>5</td><td>23CSE304</td><td>Embedded Systems</td><td>2026-2027Odd Semester</td><td>Regular</td><td>A+</td></tr>
          <tr><td></td><td></td><td></td><td></td><td>SGPA</td><td>8.1</td></tr>
        </table></div>
        "#;
        let report = parse_grades(html).unwrap();
        assert_eq!(report.cgpa.as_deref(), Some("8.42"));
        assert_eq!(report.sgpa.as_deref(), Some("8.1"));
        assert_eq!(report.grades.len(), 1);
        assert_eq!(report.grades[0].code, "23CSE304");
        assert_eq!(report.grades[0].grade, "A+");
    }

    #[test]
    fn treats_placeholder_cgpa_as_absent() {
        let html = r#"
        <table><tr><td>Current CGPA :</td><td>0.0</td></tr></table>
        <div id="Grades"><table>
          <tr><th>Sem</th><th>Course Code</th><th>Course Name</th><th>Academic Term Period</th><th>Type</th><th>Grade</th></tr>
        </table></div>
        "#;
        let report = parse_grades(html).unwrap();
        assert_eq!(report.cgpa, None);
        assert!(report.grades.is_empty());
    }

    #[test]
    fn parses_marks_matrix() {
        let html = r#"
        <div id="marks"><table>
          <tr><th>Exam Name</th><th>Academic Period</th><th>Exam Type</th><th>23CSE304</th><th>23CSE463</th></tr>
          <tr><td>Assignment</td><td>2026-2027</td><td>Regular</td><td>9.0</td><td>&nbsp;</td></tr>
          <tr><td>Quiz</td><td>2026-2027</td><td>Regular</td><td>NP</td><td></td></tr>
          <tr><td>Empty</td><td>2026-2027</td><td>Regular</td><td>&nbsp;</td><td></td></tr>
        </table></div>
        "#;
        let report = parse_marks(html).unwrap();
        assert_eq!(report.courses, ["23CSE304", "23CSE463"]);
        assert_eq!(report.rows.len(), 2);
        assert_eq!(report.rows[0].values, [Some("9.0".into()), None]);
        assert_eq!(report.rows[1].values, [Some("NP".into()), None]);
    }

    #[test]
    fn parses_empty_marks_container() {
        let html = r#"<div id="marks"><table></table></div>"#;
        let report = parse_marks(html).unwrap();
        assert!(report.courses.is_empty());
        assert!(report.rows.is_empty());
    }
}
