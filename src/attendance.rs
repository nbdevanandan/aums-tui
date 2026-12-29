use anyhow::{Result, bail};
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const SEMESTER_FIELD: &str = "htmlPageTopContainer_selectSem";
pub const ACTION_FIELD: &str = "htmlPageTopContainer_action";

/// Exact rational number so half-classes (e.g. 1.5) and attendance thresholds
/// never suffer from floating-point rounding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frac {
    pub num: i64,
    pub den: i64,
}

impl Frac {
    pub fn new(num: i64, den: i64) -> Result<Self> {
        if den == 0 {
            bail!("division by zero in Frac");
        }
        let (n, d) = if den < 0 { (-num, -den) } else { (num, den) };
        let g = gcd(n.abs(), d);
        Ok(Self {
            num: n / g,
            den: d / g,
        })
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let s = raw.trim();
        if s.is_empty() {
            bail!("empty fraction");
        }
        if let Some((a, b)) = s.split_once('/') {
            let num: i64 = a.trim().parse()?;
            let den: i64 = b.trim().parse()?;
            return Self::new(num, den);
        }
        if let Some((whole, frac)) = s.split_once('.') {
            let neg = whole.starts_with('-');
            let whole_abs: i64 = if whole.is_empty() || whole == "-" {
                0
            } else {
                whole.trim_start_matches('-').parse()?
            };
            let digits = frac.trim();
            let scale = 10_i64.pow(digits.len() as u32);
            let frac_val: i64 = if digits.is_empty() {
                0
            } else {
                digits.parse()?
            };
            let combined = whole_abs * scale + frac_val;
            return Self::new(if neg { -combined } else { combined }, scale);
        }
        let num: i64 = s.parse()?;
        Self::new(num, 1)
    }

    pub fn as_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    pub fn format_compact(self) -> String {
        if self.den == 1 {
            self.num.to_string()
        } else {
            format!("{:.1}", self.as_f64())
        }
    }

    pub fn checked_add(self, rhs: Self) -> Self {
        let num = self.num * rhs.den + rhs.num * self.den;
        let den = self.den * rhs.den;
        Self::new(num, den).unwrap_or(self)
    }
}

fn gcd(mut a: i64, mut b: i64) -> i64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttendanceRecord {
    pub code: String,
    pub name: String,
    pub kind: String,
    pub period: String,
    pub total: Frac,
    pub attended: Frac,
}

impl AttendanceRecord {
    pub fn percent(&self) -> Option<f64> {
        if self.total.num == 0 {
            None
        } else {
            Some((self.attended.as_f64() / self.total.as_f64()) * 100.0)
        }
    }

    /// AUMS leaves IAM rows out of the course total.
    pub fn counted(&self) -> bool {
        !self.kind.eq_ignore_ascii_case("iam")
    }

    pub fn is_below(&self, minimum: u32) -> bool {
        let min = minimum as i128;
        let att = self.attended.num as i128 * self.total.den as i128;
        let tot = self.total.num as i128 * self.attended.den as i128;
        att * 100 < tot * min
    }

    /// Classes that can be missed in a row while staying >= minimum%.
    pub fn can_miss(&self, minimum: u32) -> Option<i64> {
        if minimum == 0 {
            return None;
        }
        let min = minimum as i128;
        // floor(attended * 100 / minimum - total)
        let num = self.attended.num as i128 * 100 * self.total.den as i128
            - self.total.num as i128 * min * self.attended.den as i128;
        let den = min * self.attended.den as i128 * self.total.den as i128;
        if num <= 0 {
            Some(0)
        } else {
            Some((num / den) as i64)
        }
    }

    /// Classes to attend in a row to reach >= minimum%.
    pub fn must_attend(&self, minimum: u32) -> Option<i64> {
        if !self.is_below(minimum) {
            return Some(0);
        }
        if minimum >= 100 {
            return None;
        }
        let min = minimum as i128;
        let gap_num = self.total.num as i128 * min * self.attended.den as i128
            - self.attended.num as i128 * 100 * self.total.den as i128;
        let denom = (100 - min) * self.attended.den as i128 * self.total.den as i128;
        let ceil_val = (gap_num + denom - 1) / denom;
        Some(ceil_val.max(0) as i64)
    }

    pub fn margin_phrase(&self, minimum: u32) -> String {
        if !self.counted() {
            return "IAM (not counted)".to_string();
        }
        if self.is_below(minimum) {
            match self.must_attend(minimum) {
                Some(1) => "must attend 1 class".to_string(),
                Some(n) => format!("must attend {n} classes"),
                None => "target unreachable".to_string(),
            }
        } else {
            match self.can_miss(minimum) {
                Some(1) => "can miss 1 class".to_string(),
                Some(n) => format!("can miss {n} classes"),
                None => "on track".to_string(),
            }
        }
    }
}

pub fn overall_summary(records: &[AttendanceRecord]) -> Option<AttendanceRecord> {
    let mut total = Frac::new(0, 1).ok()?;
    let mut attended = Frac::new(0, 1).ok()?;
    let mut count = 0usize;

    for r in records.iter().filter(|r| r.counted()) {
        total = total.checked_add(r.total);
        attended = attended.checked_add(r.attended);
        count += 1;
    }

    if count == 0 || total.num == 0 {
        return None;
    }

    Some(AttendanceRecord {
        code: "OVERALL".to_string(),
        name: "All Counted Courses".to_string(),
        kind: "Summary".to_string(),
        period: String::new(),
        total,
        attended,
    })
}

pub struct AttendanceForm {
    pub fields: HashMap<String, String>,
    pub semesters: Vec<(String, String)>,
}

pub fn parse_attendance_form(html: &str) -> Option<AttendanceForm> {
    let doc = Html::parse_document(html);
    let select_sel = Selector::parse(&format!("select[name='{SEMESTER_FIELD}']")).ok()?;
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

    Some(AttendanceForm { fields, semesters })
}

pub fn parse_attendance(html: &str) -> Result<Option<Vec<AttendanceRecord>>> {
    let doc = Html::parse_document(html);
    let table_sel = Selector::parse("table").unwrap();
    let tr_sel = Selector::parse("tr").unwrap();
    let cell_sel = Selector::parse("td, th").unwrap();

    for table in doc.select(&table_sel) {
        // Skip outer layout tables that wrap inner tables.
        let has_nested = table.select(&table_sel).nth(1).is_some();
        if has_nested {
            continue;
        }

        let mut columns: Option<HashMap<String, usize>> = None;
        let mut records = Vec::new();

        for row in table.select(&tr_sel) {
            let cells: Vec<String> = row
                .select(&cell_sel)
                .map(|c| {
                    c.text()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();

            if columns.is_none() {
                let headers: HashMap<String, usize> = cells
                    .iter()
                    .enumerate()
                    .map(|(i, h)| (h.to_ascii_lowercase(), i))
                    .collect();
                let required = [
                    "course code",
                    "course name",
                    "type",
                    "academic period",
                    "no of classes",
                    "class attended",
                ];
                if required.iter().all(|k| headers.contains_key(*k)) {
                    columns = Some(headers);
                }
                continue;
            }

            let cols = columns.as_ref().unwrap();
            let code_idx = cols["course code"];
            if cells.len() <= code_idx || cells[code_idx].is_empty() {
                continue;
            }

            let get = |k: &str| -> Result<&str> {
                let idx = cols[k];
                cells
                    .get(idx)
                    .map(String::as_str)
                    .ok_or_else(|| anyhow::anyhow!("missing cell {k}"))
            };

            records.push(AttendanceRecord {
                code: get("course code")?.to_string(),
                name: get("course name")?.to_string(),
                kind: get("type")?.to_string(),
                period: get("academic period")?.to_string(),
                total: Frac::parse(get("no of classes")?)?,
                attended: Frac::parse(get("class attended")?)?,
            });
        }

        if columns.is_some() {
            return Ok(Some(records));
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attendance_math_and_iam() {
        let rec = AttendanceRecord {
            code: "23CSE311".into(),
            name: "OS".into(),
            kind: "Theory".into(),
            period: "Odd".into(),
            total: Frac::parse("32").unwrap(),
            attended: Frac::parse("28").unwrap(),
        };
        assert!(!rec.is_below(75));
        assert_eq!(rec.can_miss(75), Some(5));
        assert_eq!(rec.must_attend(75), Some(0));

        let low = AttendanceRecord {
            code: "23CSE312".into(),
            name: "CN".into(),
            kind: "Theory".into(),
            period: "Odd".into(),
            total: Frac::parse("20").unwrap(),
            attended: Frac::parse("12").unwrap(),
        };
        assert!(low.is_below(75));
        assert_eq!(low.can_miss(75), Some(0));
        assert_eq!(low.must_attend(75), Some(12));

        let iam = AttendanceRecord {
            code: "23CSE311".into(),
            name: "OS".into(),
            kind: "IAM".into(),
            period: "Odd".into(),
            total: Frac::parse("2").unwrap(),
            attended: Frac::parse("0").unwrap(),
        };
        assert!(!iam.counted());

        let overall = overall_summary(&[rec, low, iam]).unwrap();
        assert_eq!(overall.total, Frac::parse("52").unwrap());
        assert_eq!(overall.attended, Frac::parse("40").unwrap());
        assert!(!overall.is_below(75));
        assert_eq!(overall.can_miss(75), Some(1));
        assert_eq!(overall.margin_phrase(75), "can miss 1 class");
    }

    #[test]
    fn parses_attendance_table() {
        let html = r#"
        <table>
          <tr><th>Course Code</th><th>Course Name</th><th>Type</th><th>Academic Period</th><th>No of Classes</th><th>Class Attended</th></tr>
          <tr><td>23CSE311</td><td>Operating Systems</td><td>Theory</td><td>S5</td><td>32</td><td>28</td></tr>
          <tr><td></td><td>Total</td><td></td><td></td><td>32</td><td>28</td></tr>
        </table>
        "#;
        let parsed = parse_attendance(html).unwrap().unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].code, "23CSE311");
        assert_eq!(parsed[0].attended.format_compact(), "28");
    }
}
