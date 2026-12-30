//! Actionable GoogleSQL diagnostics: column typo suggestions on BigQuery errors
//! and 1-click partition filter injection.
use crate::bq::types::{Field, Ty};
use crate::sql::{Kind, lex};

/// Extracts an unknown identifier from common BigQuery error messages such as:
/// - `Unrecognized name: revnue at [1:8]`
/// - `Unrecognized name: revnue; Did you mean revenue? at [1:8]`
/// - `Name revnue not found inside t at [1:8]`
/// - `Column name revnue is ambiguous ...`
pub fn missing_identifier(err: &str) -> Option<&str> {
    for prefix in ["Unrecognized name: ", "Name ", "Column ", "Field "] {
        if let Some(rest) = err.find(prefix).map(|i| &err[i + prefix.len()..]) {
            let ident = rest
                .trim_start_matches(['`', '\'', '"'])
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap_or("");
            if !ident.is_empty() {
                return Some(ident);
            }
        }
    }
    None
}

/// Damerau-Levenshtein-like edit distance for short ASCII/UTF-8 identifiers.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (m, n) = (a.len(), b.len());
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0; n + 1];
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

/// Suggests up to 3 likely column names from `candidates` when a BigQuery error
/// references an unrecognized column/field name.
pub fn suggest_columns(err: &str, candidates: &[String]) -> Vec<String> {
    let Some(bad) = missing_identifier(err) else {
        return vec![];
    };
    let bad_lo = bad.to_ascii_lowercase();
    let max_dist = (bad_lo.len() / 2).clamp(2, 4);
    let mut scored: Vec<(usize, usize, String)> = vec![];
    let mut seen = std::collections::HashSet::new();
    for cand in candidates {
        let lo = cand.to_ascii_lowercase();
        if lo == bad_lo || !seen.insert(lo.clone()) {
            continue;
        }
        let d = edit_distance(&bad_lo, &lo);
        let contains = lo.contains(&bad_lo) || bad_lo.contains(&lo);
        let prefix = lo.starts_with(&bad_lo[..bad_lo.len().min(3)]);
        if d <= max_dist || (contains && bad_lo.len() >= 3) {
            let rank = if d <= 1 {
                0
            } else if contains {
                1
            } else if prefix {
                2
            } else {
                3
            };
            scored.push((rank, d, cand.clone()));
        }
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    scored.into_iter().take(3).map(|x| x.2).collect()
}

/// Flattens top-level and 1-level nested field names from table schemas.
pub fn collect_field_names<'a>(fields: impl Iterator<Item = &'a Field>) -> Vec<String> {
    let mut out = vec![];
    for f in fields {
        out.push(f.name.clone());
        for sub in &f.fields {
            out.push(sub.name.clone());
            out.push(format!("{}.{}", f.name, sub.name));
        }
    }
    out
}

/// Builds a default 7-day partition filter expression for `col` of BigQuery type `ty`.
pub fn partition_predicate(col: &str, ty: Ty) -> String {
    let quoted = if col.bytes().all(crate::sql::is_ident) && !crate::sql::dict::is_reserved(col) {
        col.to_string()
    } else {
        format!("`{col}`")
    };
    match ty {
        Ty::Timestamp => format!("{quoted} >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 7 DAY)"),
        Ty::Datetime => format!("{quoted} >= DATETIME_SUB(CURRENT_DATETIME(), INTERVAL 7 DAY)"),
        Ty::Int => format!("{quoted} >= 0"),
        _ => format!("{quoted} >= DATE_SUB(CURRENT_DATE(), INTERVAL 7 DAY)"),
    }
}

/// Injects a partition filter predicate into a SELECT statement cleanly:
/// - If the outer query already has a `WHERE`, adds `<predicate> AND` right after `WHERE`.
/// - Otherwise inserts `WHERE <predicate>` right before the first outer
///   `GROUP BY`, `HAVING`, `QUALIFY`, `WINDOW`, `ORDER BY`, `LIMIT`, `UNION`, or `;`.
pub fn inject_partition_filter(sql: &str, col: &str, ty: Ty) -> String {
    let pred = partition_predicate(col, ty);
    let toks = lex(sql);
    let mut depth = 0usize;
    let mut where_end: Option<usize> = None;
    let mut clause_start: Option<usize> = None;
    let mut semi_start: Option<usize> = None;

    for t in &toks {
        if t.kind == Kind::Comment {
            continue;
        }
        let w = t.text(sql);
        if w == "(" {
            depth += 1;
            continue;
        }
        if w == ")" {
            depth = depth.saturating_sub(1);
            continue;
        }
        if depth > 0 {
            continue;
        }
        if w == ";" {
            semi_start = Some(t.start);
            break;
        }
        if t.kind == Kind::Keyword {
            if w.eq_ignore_ascii_case("WHERE") {
                where_end = Some(t.end);
            } else if clause_start.is_none()
                && ["GROUP", "HAVING", "QUALIFY", "WINDOW", "ORDER", "LIMIT", "UNION", "INTERSECT", "EXCEPT"]
                    .iter()
                    .any(|k| w.eq_ignore_ascii_case(k))
            {
                clause_start = Some(t.start);
            }
        }
    }

    let lower = crate::sql::writes_lower(sql);
    let kw_where = if lower { "where" } else { "WHERE" };
    let kw_and = if lower { "and" } else { "AND" };

    if let Some(pos) = where_end {
        let rest = &sql[pos..];
        let ws_len = rest.len() - rest.trim_start().len();
        let insert_at = pos + ws_len;
        let pred_end = clause_start.or(semi_start).unwrap_or(sql.len());
        // If the existing WHERE clause contains a top-level OR, parenthesize it
        // so `WHERE a OR b` becomes `WHERE pred AND (a OR b)` instead of corrupting precedence.
        let mut has_top_or = false;
        let mut d = 0i32;
        for t in &toks {
            if t.start < insert_at || t.start >= pred_end {
                continue;
            }
            let w = t.text(sql);
            if t.kind == Kind::Punct {
                match w {
                    "(" | "[" => d += 1,
                    ")" | "]" => d = (d - 1).max(0),
                    _ => {}
                }
            } else if d == 0 && t.kind == Kind::Keyword && w.eq_ignore_ascii_case("OR") {
                has_top_or = true;
                break;
            }
        }
        let mut out = String::with_capacity(sql.len() + pred.len() + 14);
        out.push_str(&sql[..insert_at]);
        out.push_str(&pred);
        out.push(' ');
        out.push_str(kw_and);
        out.push(' ');
        if has_top_or {
            let body = sql[insert_at..pred_end].trim_end();
            let trail = &sql[insert_at + body.len()..];
            out.push('(');
            out.push_str(body);
            out.push(')');
            out.push_str(trail);
        } else {
            out.push_str(&sql[insert_at..]);
        }
        return out;
    }

    let insert_at = clause_start.or(semi_start).unwrap_or(sql.len());
    let before = sql[..insert_at].trim_end();
    let after = &sql[insert_at..];
    let sep = if sql.contains('\n') { "\n" } else { " " };
    let mut out = String::with_capacity(sql.len() + pred.len() + 12);
    out.push_str(before);
    out.push_str(sep);
    out.push_str(kw_where);
    out.push(' ');
    out.push_str(&pred);
    if !after.is_empty() {
        if !after.starts_with(';') {
            out.push_str(sep);
        }
        out.push_str(after);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_close_column_names() {
        let cols: Vec<String> = ["order_id", "revenue", "rev_usd", "status", "created_at"]
            .iter()
            .map(|s| (*s).into())
            .collect();
        let got = suggest_columns("Unrecognized name: revnue at [1:8]", &cols);
        assert_eq!(got.first().map(String::as_str), Some("revenue"), "{got:?}");

        let got2 = suggest_columns("Name statu not found inside o at [2:10]", &cols);
        assert_eq!(got2.first().map(String::as_str), Some("status"), "{got2:?}");

        assert!(suggest_columns("Syntax error: unexpected end of input", &cols).is_empty());
    }

    #[test]
    fn injects_partition_filter_cleanly() {
        let s1 = "SELECT status, COUNT(*) FROM shop.orders GROUP BY 1 LIMIT 10";
        let out1 = inject_partition_filter(s1, "created_at", Ty::Timestamp);
        assert!(
            out1.contains("WHERE created_at >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 7 DAY) GROUP BY 1"),
            "{out1}"
        );

        let s2 = "SELECT * FROM shop.orders WHERE status = 'Complete' ORDER BY 1";
        let out2 = inject_partition_filter(s2, "order_date", Ty::Date);
        assert!(
            out2.contains("WHERE order_date >= DATE_SUB(CURRENT_DATE(), INTERVAL 7 DAY) AND status = 'Complete'"),
            "{out2}"
        );

        let s3 = "select * from shop.orders;";
        let out3 = inject_partition_filter(s3, "day", Ty::Date);
        assert_eq!(out3, "select * from shop.orders where day >= DATE_SUB(CURRENT_DATE(), INTERVAL 7 DAY);");

        let with_or = "SELECT * FROM t WHERE status = 'A' OR status = 'B' ORDER BY id";
        let out_or = inject_partition_filter(with_or, "created_at", Ty::Date);
        assert!(
            out_or.contains("WHERE created_at >= DATE_SUB(CURRENT_DATE(), INTERVAL 7 DAY) AND (status = 'A' OR status = 'B') ORDER BY id"),
            "OR precedence must be parenthesized: {out_or}"
        );
    }
}
