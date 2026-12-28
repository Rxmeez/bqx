//! Interactive Cell & JSON/STRUCT Path Inspector (`Enter` on any result cell).
//! Pretty-prints nested JSON, `RECORD`/`STRUCT`, and `ARRAY` values into
//! navigable paths with live `/` search and 1-key BigQuery SQL extraction
//! (`JSON_VALUE` / `JSON_QUERY` for JSON, dotted field / `UNNEST` for STRUCTs).
use super::overlay::Input;
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct JsonEntry {
    pub indent: usize,
    pub key: String,
    pub val: String,
    pub path: String,
    pub sql_expr: String,
    pub raw_value: String,
    pub is_string: bool,
    pub is_container: bool,
}

pub struct CellView {
    pub title: String,
    pub text: String,
    pub sql: bool,
    pub top: usize,
    pub is_record: bool,
    pub entries: Vec<JsonEntry>,
    pub view: Vec<usize>,
    pub sel: usize,
    pub filter: Input,
    pub searching: bool,
}

impl CellView {
    /// Plain text / SQL / comparison viewer (no structured JSON tree).
    pub fn plain(title: impl Into<String>, text: impl Into<String>, sql: bool) -> Self {
        Self {
            title: title.into(),
            text: text.into(),
            sql,
            top: 0,
            is_record: false,
            entries: vec![],
            view: vec![],
            sel: 0,
            filter: Input::default(),
            searching: false,
        }
    }

    /// Cell viewer for a result column cell; automatically parses JSON/STRUCT/ARRAY
    /// values into navigable paths with BigQuery SQL extraction expressions.
    pub fn for_cell(col_name: impl Into<String>, raw: String, is_record: bool) -> Self {
        let col_name = col_name.into();
        let trimmed = raw.trim();
        if trimmed.starts_with(['{', '['])
            && let Ok(v) = serde_json::from_str::<Value>(trimmed)
        {
            let pretty = serde_json::to_string_pretty(&v).unwrap_or_else(|_| raw.clone());
            let mut entries = Vec::new();
            flatten_json(&v, &col_name, is_record, &mut vec![], 0, &mut entries);
            let view = (0..entries.len()).collect();
            return Self {
                title: col_name.clone(),
                text: pretty,
                sql: false,
                top: 0,
                is_record,
                entries,
                view,
                sel: 0,
                filter: Input::default(),
                searching: false,
            };
        }
        Self::plain(col_name, raw, false)
    }

    pub fn has_tree(&self) -> bool {
        !self.entries.is_empty()
    }

    pub fn selected(&self) -> Option<&JsonEntry> {
        self.view.get(self.sel).and_then(|&i| self.entries.get(i))
    }

    pub fn refilter(&mut self) {
        let q = self.filter.text.trim().to_ascii_lowercase();
        if q.is_empty() {
            self.view = (0..self.entries.len()).collect();
        } else {
            self.view = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    e.path.to_ascii_lowercase().contains(&q)
                        || e.key.to_ascii_lowercase().contains(&q)
                        || e.val.to_ascii_lowercase().contains(&q)
                })
                .map(|(i, _)| i)
                .collect();
        }
        self.sel = self.sel.min(self.view.len().saturating_sub(1));
        self.top = self.top.min(self.sel);
    }

    pub fn step(&mut self, delta: isize) {
        if self.has_tree() {
            let n = self.view.len();
            if n == 0 {
                return;
            }
            self.sel = self.sel.saturating_add_signed(delta).min(n - 1);
        } else {
            self.top = self.top.saturating_add_signed(delta);
        }
    }
}

#[derive(Clone, Debug)]
enum Seg {
    Key(String),
    Index(usize),
}

fn quote_ident(name: &str) -> String {
    if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.is_empty() && !name.as_bytes()[0].is_ascii_digit() {
        name.to_string()
    } else {
        format!("`{}`", name.replace('`', "\\`"))
    }
}

fn json_path(segs: &[Seg]) -> String {
    let mut s = String::from("$");
    for seg in segs {
        match seg {
            Seg::Key(k) => {
                if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !k.is_empty() {
                    s.push('.');
                    s.push_str(k);
                } else {
                    s.push_str("[\"");
                    s.push_str(&k.replace('"', "\\\""));
                    s.push_str("\"]");
                }
            }
            Seg::Index(i) => s.push_str(&format!("[{i}]")),
        }
    }
    s
}

/// Builds a ready-to-paste BigQuery SQL extraction expression for `segs`.
fn bq_extract_expr(col_name: &str, is_record: bool, segs: &[Seg], is_container: bool) -> String {
    let col = quote_ident(col_name);
    if is_record {
        // Native BigQuery STRUCT / ARRAY<STRUCT> path
        if let Some(arr_pos) = segs.iter().position(|s| matches!(s, Seg::Index(_))) {
            let mut prefix = col;
            for seg in &segs[..arr_pos] {
                if let Seg::Key(k) = seg {
                    prefix.push('.');
                    prefix.push_str(&quote_ident(k));
                }
            }
            let alias = match segs[..arr_pos].last() {
                Some(Seg::Key(k)) => k.trim_end_matches('s').chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect::<String>(),
                _ => "item".into(),
            };
            let alias = if alias.is_empty() { "item".into() } else { alias };
            let mut tail = String::new();
            for seg in &segs[arr_pos + 1..] {
                if let Seg::Key(k) = seg {
                    tail.push('.');
                    tail.push_str(&quote_ident(k));
                }
            }
            if tail.is_empty() {
                format!("UNNEST({prefix}) AS {alias}")
            } else {
                format!("{alias}{tail}  -- FROM UNNEST({prefix}) AS {alias}")
            }
        } else {
            let mut expr = col;
            for seg in segs {
                if let Seg::Key(k) = seg {
                    expr.push('.');
                    expr.push_str(&quote_ident(k));
                }
            }
            expr
        }
    } else {
        let jp = json_path(segs);
        let fn_name = if is_container { "JSON_QUERY" } else { "JSON_VALUE" };
        format!("{fn_name}({col}, '{jp}')")
    }
}

fn flatten_json(v: &Value, col_name: &str, is_record: bool, segs: &mut Vec<Seg>, indent: usize, out: &mut Vec<JsonEntry>) {
    if out.len() >= 2000 {
        return;
    }
    match v {
        Value::Object(map) => {
            for (k, child) in map {
                segs.push(Seg::Key(k.clone()));
                let path = json_path(segs);
                let is_container = matches!(child, Value::Object(_) | Value::Array(_));
                let sql_expr = bq_extract_expr(col_name, is_record, segs, is_container);
                let (val, raw_value, is_string) = match child {
                    Value::Object(m) => (format!("{{ {} keys }}", m.len()), serde_json::to_string_pretty(child).unwrap_or_default(), false),
                    Value::Array(a) => (format!("[ {} items ]", a.len()), serde_json::to_string_pretty(child).unwrap_or_default(), false),
                    Value::String(s) => (format!("\"{s}\""), s.clone(), true),
                    Value::Null => ("null".into(), "NULL".into(), false),
                    other => {
                        let s = other.to_string();
                        (s.clone(), s, false)
                    }
                };
                out.push(JsonEntry { indent, key: k.clone(), val, path, sql_expr, raw_value, is_string, is_container });
                if is_container {
                    flatten_json(child, col_name, is_record, segs, indent + 1, out);
                }
                segs.pop();
            }
        }
        Value::Array(items) => {
            for (idx, child) in items.iter().enumerate() {
                if out.len() >= 2000 {
                    break;
                }
                segs.push(Seg::Index(idx));
                let path = json_path(segs);
                let is_container = matches!(child, Value::Object(_) | Value::Array(_));
                let sql_expr = bq_extract_expr(col_name, is_record, segs, is_container);
                let (val, raw_value, is_string) = match child {
                    Value::Object(m) => (format!("{{ {} keys }}", m.len()), serde_json::to_string_pretty(child).unwrap_or_default(), false),
                    Value::Array(a) => (format!("[ {} items ]", a.len()), serde_json::to_string_pretty(child).unwrap_or_default(), false),
                    Value::String(s) => (format!("\"{s}\""), s.clone(), true),
                    Value::Null => ("null".into(), "NULL".into(), false),
                    other => {
                        let s = other.to_string();
                        (s.clone(), s, false)
                    }
                };
                out.push(JsonEntry { indent, key: format!("[{idx}]"), val, path, sql_expr, raw_value, is_string, is_container });
                if is_container {
                    flatten_json(child, col_name, is_record, segs, indent + 1, out);
                }
                segs.pop();
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_json_and_struct_sql_extraction_paths() {
        let raw = r#"{"user":{"geo":{"country":"UK"}},"items":[{"sku":"A1","qty":2}]}"#.to_string();

        // JSON column -> JSON_VALUE / JSON_QUERY
        let cv_json = CellView::for_cell("payload", raw.clone(), false);
        assert!(cv_json.has_tree());
        let country = cv_json.entries.iter().find(|e| e.key == "country").unwrap();
        assert_eq!(country.sql_expr, "JSON_VALUE(payload, '$.user.geo.country')");
        assert_eq!(country.raw_value, "UK");
        let items = cv_json.entries.iter().find(|e| e.key == "items").unwrap();
        assert_eq!(items.sql_expr, "JSON_QUERY(payload, '$.items')");

        // Native BigQuery STRUCT / RECORD column -> dotted path & UNNEST hint
        let cv_rec = CellView::for_cell("event", raw, true);
        let country_r = cv_rec.entries.iter().find(|e| e.key == "country").unwrap();
        assert_eq!(country_r.sql_expr, "event.user.geo.country");
        let sku_r = cv_rec.entries.iter().find(|e| e.key == "sku").unwrap();
        assert_eq!(sku_r.sql_expr, "item.sku  -- FROM UNNEST(event.items) AS item");

        // Search filtering works across paths & values
        let mut cv = cv_json;
        cv.filter = Input::new("sku");
        cv.refilter();
        assert_eq!(cv.view.len(), 1);
        assert_eq!(cv.selected().unwrap().raw_value, "A1");
    }
}
