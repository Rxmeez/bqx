//! Disposable mini-dashboards stored as portable TOML files under `dashboards_dir`.
//! Each dashboard defines a name, shared filters (built-in date range + custom
//! BigQuery `@param` filters with dropdown backup), and widgets (KPI tile,
//! single/multi-series chart, or table).
use crate::bq::types::{Field, Param, Ty};
use crate::grid::chart::{self, Agg, Grain};
use crate::grid::frame::{Data, Frame};
use crate::grid::sheet::{Kind as SheetKind, Sheet};
use anyhow::{Context, Result};
use chrono::{Days, NaiveDate};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const DATE_PRESETS: &[(&str, &str)] = &[
    ("1d", "Today"),
    ("7d", "Last 7d"),
    ("14d", "Last 14d"),
    ("30d", "Last 30d"),
    ("90d", "Last 90d"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WidgetKind {
    Tile,
    #[default]
    Chart,
    Table,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CardWidth {
    #[default]
    Half,
    Full,
}

impl CardWidth {
    pub fn toggle(self) -> Self {
        match self {
            Self::Half => Self::Full,
            Self::Full => Self::Half,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChartCfg {
    /// `true` draws bars, `false` draws braille lines (for time series).
    pub bars: bool,
    pub x: String,
    /// One column (optionally paired with `split`), or multiple columns for wide multi-series.
    pub y: Vec<String>,
    /// Optional series column for long/tidy multi-series data.
    pub split: Option<String>,
    /// `sum`, `avg`, `min`, `max`, or `count`.
    pub agg: String,
    /// `auto`, `minute`, `hour`, `day`, `week`, `month`, `quarter`, or `year`.
    pub grain: String,
}

impl ChartCfg {
    pub fn agg_enum(&self) -> Agg {
        match self.agg.to_ascii_lowercase().as_str() {
            "avg" | "average" => Agg::Avg,
            "min" | "lowest" => Agg::Min,
            "max" | "highest" => Agg::Max,
            "count" | "rows" => Agg::Count,
            _ => Agg::Sum,
        }
    }
    pub fn grain_enum(&self) -> Option<Grain> {
        match self.grain.to_ascii_lowercase().as_str() {
            "minute" => Some(Grain::Minute),
            "hour" => Some(Grain::Hour),
            "day" => Some(Grain::Day),
            "week" => Some(Grain::Week),
            "month" => Some(Grain::Month),
            "quarter" => Some(Grain::Quarter),
            "year" => Some(Grain::Year),
            _ => None,
        }
    }
    pub fn agg_str(a: Agg) -> String {
        match a {
            Agg::Sum => "sum",
            Agg::Avg => "avg",
            Agg::Min => "min",
            Agg::Max => "max",
            Agg::Count => "count",
        }
        .into()
    }
    pub fn grain_str(g: Option<Grain>) -> String {
        g.map_or_else(|| "auto".into(), |g| g.name().into())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DashFilter {
    pub name: String,
    /// BigQuery parameter type (`STRING`, `INT64`, `DATE`, `BOOL`).
    pub ty: String,
    /// Current value; empty string means unset / All.
    pub value: String,
    /// Static or previously fetched dropdown choices.
    pub options: Vec<String>,
    /// Optional SQL query returning 1 column of dropdown values (backup when not hardcoded).
    pub options_sql: String,
}

impl DashFilter {
    pub fn ty_enum(&self) -> Ty {
        if self.ty.is_empty() { Ty::String } else { Ty::parse(&self.ty.to_ascii_uppercase()) }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WidgetDef {
    pub id: String,
    pub title: String,
    pub kind: WidgetKind,
    pub width: CardWidth,
    pub sql: String,
    pub chart: Option<ChartCfg>,
    /// Optional KPI alert thresholds: highlight in TUI and fail `bqx dashboard snapshot --check`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warn_below: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warn_above: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DashboardDef {
    pub name: String,
    pub project: String,
    /// `"1d"`, `"7d"`, `"14d"`, `"30d"`, `"90d"`, or `"YYYY-MM-DD..YYYY-MM-DD"`.
    pub date_range: String,
    pub filters: Vec<DashFilter>,
    pub widgets: Vec<WidgetDef>,
}

impl Default for DashboardDef {
    fn default() -> Self {
        Self { name: "Untitled dashboard".into(), project: String::new(), date_range: "14d".into(), filters: vec![], widgets: vec![] }
    }
}

#[derive(Clone, Debug)]
pub struct DashEntry {
    pub path: PathBuf,
    pub def: DashboardDef,
    pub modified: i64,
}

pub fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let out = out.trim_matches('-');
    if out.is_empty() { "dashboard".into() } else { out.into() }
}

pub fn list(dir: &Path) -> Vec<DashEntry> {
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("toml"))
            && let Ok(def) = load(&path)
        {
            let modified = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as i64);
            out.push(DashEntry { path, def, modified });
        }
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.def.name.cmp(&b.def.name)));
    out
}

pub fn load(path: &Path) -> Result<DashboardDef> {
    let text = std::fs::read_to_string(path).with_context(|| format!("Cannot read {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("Invalid dashboard file: {}", path.display()))
}

pub fn save_at(path: &Path, def: &DashboardDef) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let text = toml::to_string_pretty(def)?;
    std::fs::write(path, text).with_context(|| format!("Cannot write {}", path.display()))
}

pub fn save_new(dir: &Path, def: &DashboardDef) -> Result<PathBuf> {
    let base = slug(&def.name);
    let mut path = dir.join(format!("{base}.toml"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{base}-{n}.toml"));
        n += 1;
    }
    save_at(&path, def)?;
    Ok(path)
}

/// Human label for a date range string.
pub fn date_range_label(range: &str) -> String {
    DATE_PRESETS
        .iter()
        .find(|(k, _)| *k == range)
        .map_or_else(|| range.to_string(), |(_, l)| (*l).into())
}

/// Resolves `@start_date`, `@end_date`, `@start_ts`, `@end_ts`, and `@days`.
pub fn date_range_params(range: &str, today: NaiveDate) -> Vec<Param> {
    let (start, end) = if let Some((a, b)) = range.split_once("..")
        && let (Ok(da), Ok(db)) = (NaiveDate::parse_from_str(a.trim(), "%Y-%m-%d"), NaiveDate::parse_from_str(b.trim(), "%Y-%m-%d"))
    {
        (da.min(db), da.max(db))
    } else {
        let days: u64 = range.trim_end_matches('d').parse().unwrap_or(14).clamp(1, 3650);
        let start = today.checked_sub_days(Days::new(days.saturating_sub(1))).unwrap_or(today);
        (start, today)
    };
    let span = (end - start).num_days().max(0) + 1;
    vec![
        Param { name: "start_date".into(), ty: Ty::Date, value: start.format("%Y-%m-%d").to_string() },
        Param { name: "end_date".into(), ty: Ty::Date, value: end.format("%Y-%m-%d").to_string() },
        Param { name: "start_ts".into(), ty: Ty::Timestamp, value: format!("{} 00:00:00 UTC", start.format("%Y-%m-%d")) },
        Param { name: "end_ts".into(), ty: Ty::Timestamp, value: format!("{} 23:59:59 UTC", end.format("%Y-%m-%d")) },
        Param { name: "days".into(), ty: Ty::Int, value: span.to_string() },
    ]
}

/// Returns only the BigQuery `@param` values actually referenced by `sql`.
pub fn bind_params(sql: &str, range: &str, filters: &[DashFilter], today: NaiveDate) -> Vec<Param> {
    let used: HashSet<String> = crate::sql::lex(sql)
        .iter()
        .filter(|t| t.kind == crate::sql::Kind::Param && !t.text(sql).starts_with("@@"))
        .map(|t| t.text(sql)[1..].to_ascii_lowercase())
        .collect();
    if used.is_empty() {
        return vec![];
    }
    let mut by_name: std::collections::BTreeMap<String, Param> = Default::default();
    for p in date_range_params(range, today) {
        let k = p.name.to_ascii_lowercase();
        if used.contains(&k) {
            by_name.insert(k, p);
        }
    }
    for f in filters {
        let k = f.name.to_ascii_lowercase();
        if used.contains(&k) {
            by_name.insert(k, Param { name: f.name.clone(), ty: f.ty_enum(), value: f.value.clone() });
        }
    }
    by_name.into_values().collect()
}

/// Suggests a default widget kind from the shape of a result `Frame`.
pub fn infer_widget_kind(f: &Frame) -> WidgetKind {
    if f.len == 0 || f.cols.is_empty() {
        return WidgetKind::Table;
    }
    if f.len == 1 && f.cols.len() <= 2 {
        return WidgetKind::Tile;
    }
    let has_num = f.fields.iter().any(|c| c.ty.numeric() && !c.repeated);
    let has_dim = (0..f.cols.len()).any(|i| chart::temporal(f, i) || f.fields[i].ty == Ty::String);
    if has_num && has_dim && f.len >= 2 { WidgetKind::Chart } else { WidgetKind::Table }
}

/// Builds a chart `Sheet` from a widget's `Frame` and `ChartCfg` (supporting
/// both long split-series and wide multi-Y series).
pub fn build_chart_sheet(frame: &Arc<Frame>, cfg: &ChartCfg) -> Option<Sheet> {
    let base = Sheet::new("data", SheetKind::Data, frame.clone());
    let idx = |name: &str| frame.fields.iter().position(|f| f.name.eq_ignore_ascii_case(name));
    let x = idx(&cfg.x).or_else(|| chart::suggest(&base).map(|s| s.x))?;
    let ys: Vec<usize> = cfg.y.iter().filter_map(|n| idx(n)).collect();
    let ys = if ys.is_empty() {
        chart::suggest(&base).and_then(|s| s.y).into_iter().collect()
    } else {
        ys
    };
    let split = cfg.split.as_deref().and_then(idx).filter(|&c| c != x && !ys.contains(&c));
    chart::build_multi(&base, x, &ys, split, cfg.agg_enum(), cfg.grain_enum(), cfg.bars)
}

/// Extracted KPI display payload for a `Tile` widget.
#[derive(Clone, Debug, Default)]
pub struct KpiSummary {
    pub value: String,
    pub delta: Option<(String, i8)>, // text + direction (-1 bad/down, 0 neutral, 1 good/up)
    pub spark: Vec<f64>,
    pub subtitle: String,
}

/// Extracts KPI hero value, optional delta, and optional sparkline from a `Frame`.
pub fn extract_kpi(f: &Frame) -> KpiSummary {
    if f.len == 0 || f.cols.is_empty() {
        return KpiSummary { value: "–".into(), ..Default::default() };
    }
    // 1 row × 1..2 cols: hero value + optional comparison/delta column.
    if f.len == 1 {
        let value = fmt_hero(f, 0, 0);
        let (delta, subtitle) = if f.cols.len() >= 2 && !f.cols[1].is_null(0) {
            let raw = f.text(1, 0);
            let dir = if let Some(n) = f.cols[1].num(0) {
                if n > 0.0 { 1 } else if n < 0.0 { -1 } else { 0 }
            } else if raw.trim_start().starts_with('+') {
                1
            } else if raw.trim_start().starts_with(['-', '−']) {
                -1
            } else {
                0
            };
            let arrow = match dir {
                1 => "▲ ",
                -1 => "▼ ",
                _ => "",
            };
            (Some((format!("{arrow}{raw}"), dir)), f.fields[0].name.clone())
        } else {
            (None, f.fields[0].name.clone())
        };
        return KpiSummary { value, delta, spark: vec![], subtitle };
    }
    // N rows: pick the first numeric column as the metric (sorted by time col if present).
    let y = f.fields.iter().position(|c| c.ty.numeric() && !c.repeated).unwrap_or(0);
    let mut vals: Vec<f64> = (0..f.len).filter_map(|r| f.cols[y].num(r)).collect();
    if vals.is_empty() {
        return KpiSummary { value: f.text(0, f.len - 1), subtitle: f.fields[0].name.clone(), ..Default::default() };
    }
    let last = *vals.last().unwrap();
    let value = fmt_num_compact(last, &f.fields[y].name);
    let delta = if vals.len() >= 2 {
        let prev = vals[vals.len() - 2];
        if prev.abs() > 1e-12 {
            let pct = (last - prev) / prev.abs() * 100.0;
            let dir = if pct > 0.05 { 1 } else if pct < -0.05 { -1 } else { 0 };
            let sign = if pct > 0.0 { "▲ +" } else if pct < 0.0 { "▼ " } else { "" };
            Some((format!("{sign}{pct:.1}%"), dir))
        } else {
            None
        }
    } else {
        None
    };
    vals = thin(vals, 48);
    KpiSummary { value, delta, spark: vals, subtitle: f.fields[y].name.clone() }
}

/// `n` of the values from all over, the first and the last among them.
pub fn thin(v: Vec<f64>, n: usize) -> Vec<f64> {
    if v.len() <= n { v } else { (0..n).map(|i| v[i * (v.len() - 1) / (n - 1).max(1)]).collect() }
}

/// Extracts the primary numeric KPI value from `frame` (last row of first numeric column).
pub fn extract_kpi_numeric(f: &Frame) -> Option<f64> {
    if f.len == 0 || f.cols.is_empty() {
        return None;
    }
    let c = f.fields.iter().position(|c| c.ty.numeric() && !c.repeated).unwrap_or(0);
    (0..f.len).rev().find_map(|r| f.cols[c].num(r))
}

/// Evaluates `warn_below` / `warn_above` alert thresholds on `def` against `frame`.
/// Returns `Some(reason)` when a threshold is breached.
pub fn evaluate_alert(def: &WidgetDef, frame: &Frame) -> Option<String> {
    if def.warn_below.is_none() && def.warn_above.is_none() {
        return None;
    }
    let val = extract_kpi_numeric(frame)?;
    if let Some(lo) = def.warn_below
        && val < lo
    {
        return Some(format!("{val:.2} < warn_below {lo}"));
    }
    if let Some(hi) = def.warn_above
        && val > hi
    {
        return Some(format!("{val:.2} > warn_above {hi}"));
    }
    None
}

const MD_SPARK: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Renders a dashboard's current widget results into a crisp GitHub-Flavored
/// Markdown snapshot (KPI table with deltas/sparklines + chart/table previews).
/// Each frame comes with the number of rows of the whole answer.
pub fn snapshot_markdown(def: &DashboardDef, frames: &[Option<(&Frame, u64)>]) -> String {
    let mut out = format!("# {}\n", def.name);
    let mut meta = vec![format!("Date: {}", date_range_label(&def.date_range))];
    for f in &def.filters {
        let v = if f.value.is_empty() { "All" } else { &f.value };
        meta.push(format!("@{}: {}", f.name, v));
    }
    out.push_str(&format!("_{}_\n\n", meta.join(" · ")));

    let tiles: Vec<(usize, &WidgetDef)> = def.widgets.iter().enumerate().filter(|(_, w)| w.kind == WidgetKind::Tile).collect();
    if !tiles.is_empty() {
        out.push_str("## KPIs\n| Metric | Value | Delta | Trend |\n| --- | ---: | ---: | --- |\n");
        for (i, w) in tiles {
            let (val, delta, trend) = match frames.get(i).and_then(|x| *x) {
                Some((f, _)) => {
                    let k = extract_kpi(f);
                    let d = k.delta.map(|(s, _)| s).unwrap_or_default();
                    let sp = if k.spark.is_empty() {
                        k.subtitle
                    } else {
                        let lo = k.spark.iter().copied().fold(f64::INFINITY, f64::min);
                        let hi = k.spark.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                        let span = (hi - lo).max(1e-12);
                        thin(k.spark, 16)
                            .iter()
                            .map(|&v| MD_SPARK[(((v - lo) / span) * 7.0).round().clamp(0.0, 7.0) as usize])
                            .collect()
                    };
                    let alert = evaluate_alert(w, f);
                    let val_s = match alert {
                        Some(msg) => format!("⚠️ {} ({msg})", k.value),
                        None => k.value,
                    };
                    (val_s, d, sp)
                }
                None => ("_not run_".into(), String::new(), String::new()),
            };
            out.push_str(&format!("| {} | {} | {} | {} |\n", md_cell(&w.title), md_cell(&val), md_cell(&delta), md_cell(&trend)));
        }
        out.push('\n');
    }

    for (i, w) in def.widgets.iter().enumerate().filter(|(_, w)| w.kind != WidgetKind::Tile) {
        out.push_str(&format!("## {}\n", w.title));
        if let Some((f, _)) = frames.get(i).and_then(|x| *x)
            && let Some(msg) = evaluate_alert(w, f)
        {
            out.push_str(&format!("> ⚠️ **Alert:** {msg}\n\n"));
        }
        match frames.get(i).and_then(|x| *x) {
            Some((f, total)) if !f.fields.is_empty() && f.len > 0 => {
                let cols = f.fields.len().min(8);
                out.push('|');
                for field in f.fields.iter().take(cols) {
                    out.push_str(&format!(" {} |", md_cell(&field.name)));
                }
                out.push('\n');
                out.push('|');
                for field in f.fields.iter().take(cols) {
                    out.push_str(if field.ty.numeric() { " ---: |" } else { " --- |" });
                }
                out.push('\n');
                for r in 0..f.len.min(15) {
                    out.push('|');
                    for c in 0..cols {
                        let txt = if f.cols[c].is_null(r) { String::new() } else { f.text(c, r) };
                        out.push_str(&format!(" {} |", md_cell(&txt)));
                    }
                    out.push('\n');
                }
                let total = total.max(f.len as u64);
                if total > 15 {
                    out.push_str(&format!("\n_… {} more rows_\n", crate::util::count(total - 15)));
                }
                out.push('\n');
            }
            Some(_) => out.push_str("_0 rows_\n\n"),
            None => out.push_str("_not run_\n\n"),
        }
    }
    out
}

fn md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\n', '\r'], " ")
}

fn fmt_hero(f: &Frame, c: usize, r: usize) -> String {
    if f.cols[c].is_null(r) {
        return "NULL".into();
    }
    if let Some(n) = f.cols[c].num(r) {
        fmt_num_compact(n, &f.fields[c].name)
    } else {
        f.text(c, r)
    }
}

pub fn fmt_num_compact(v: f64, col_name: &str) -> String {
    let low = col_name.to_ascii_lowercase();
    let prefix = if low.contains("usd") || low.contains("revenue") || low.contains("price") || low.contains("cost") { "$" } else { "" };
    let suffix = if low.ends_with("_pct") || low.contains("percent") || low.contains("rate") { "%" } else { "" };
    let a = v.abs();
    let sign = if v < 0.0 { "-" } else { "" };
    let body = if a >= 1e9 {
        format!("{:.2}B", a / 1e9)
    } else if a >= 1e6 {
        format!("{:.2}M", a / 1e6)
    } else if a >= 1e4 {
        format!("{:.1}K", a / 1e3)
    } else if a.fract().abs() < 1e-9 {
        crate::util::count(a as u64)
    } else {
        format!("{a:.2}")
    };
    format!("{sign}{prefix}{body}{suffix}")
}

/// Rows a widget works with. A chart adds up all of them and a number is the
/// last one, so both need them all; a table shows the first ones.
pub fn rows_for(kind: WidgetKind) -> u64 {
    if kind == WidgetKind::Table { 2_000 } else { 50_000 }
}

/// Compact serializable snapshot cached in SQLite so dashboards reopen at $0.
#[derive(Serialize, Deserialize)]
pub struct FrameSnap {
    pub updated_at: i64,
    /// Rows of the whole answer. 0 in copies from before it was kept.
    #[serde(default)]
    pub total: u64,
    pub fields: Vec<Field>,
    pub rows: Vec<Vec<Option<String>>>,
}

impl FrameSnap {
    pub fn from_frame(f: &Frame, total: u64, updated_at: i64) -> Self {
        // As BigQuery sends it: a time as text would not be read again.
        let cell = |c: usize, r: usize| match &f.cols[c].data {
            Data::Ts(v) => v[r].to_string(),
            _ => f.text(c, r),
        };
        let cap = f.len.min(10_000);
        let rows = (0..cap).map(|r| (0..f.cols.len()).map(|c| (!f.cols[c].is_null(r)).then(|| cell(c, r))).collect()).collect();
        Self { updated_at, total, fields: f.fields.clone(), rows }
    }

    /// The rows, how many the whole answer had, and when it came. Copies from
    /// before `total` have lost their times.
    pub fn into_frame(self) -> Option<(Frame, u64, i64)> {
        if self.total == 0 && self.fields.iter().any(|f| f.ty == Ty::Timestamp) {
            return None;
        }
        let total = self.total.max(self.rows.len() as u64);
        let mut f = Frame::new(self.fields);
        for row in &self.rows {
            for (c, v) in f.cols.iter_mut().zip(row) {
                match v {
                    Some(s) => c.push_api(s),
                    None => c.push_null(),
                }
            }
            f.len += 1;
        }
        Some((f, total, self.updated_at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_round_trip_and_slug() {
        let d = tempfile::tempdir().unwrap();
        let def = DashboardDef {
            name: "Checkout Launch!".into(),
            project: "p".into(),
            date_range: "14d".into(),
            filters: vec![DashFilter { name: "region".into(), ty: "STRING".into(), value: "EMEA".into(), options: vec!["".into(), "EMEA".into()], options_sql: String::new() }],
            widgets: vec![WidgetDef {
                id: "w1".into(),
                title: "Revenue".into(),
                kind: WidgetKind::Chart,
                width: CardWidth::Half,
                sql: "select day, rev from t where day >= @start_date and region = @region".into(),
                chart: Some(ChartCfg { bars: false, x: "day".into(), y: vec!["rev".into()], split: None, agg: "sum".into(), grain: "auto".into() }),
                warn_below: Some(100.0),
                warn_above: None,
            }],
        };
        let p = save_new(d.path(), &def).unwrap();
        assert!(p.ends_with("checkout-launch.toml"));
        assert_eq!(load(&p).unwrap(), def);
        assert_eq!(list(d.path()).len(), 1);

        let mut f = Frame::new(vec![Field::new("rev", Ty::Float)]);
        f.cols[0].push_float(42.5);
        f.len = 1;
        assert!(evaluate_alert(&def.widgets[0], &f).is_some());
        let md = snapshot_markdown(&def, &[Some((&f, 2))]);
        assert!(md.contains("42.50") && md.contains("warn_below"), "{md}");
    }

    #[test]
    fn bind_params_only_attaches_referenced_params() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        let filters = vec![
            DashFilter { name: "region".into(), ty: "STRING".into(), value: "EMEA".into(), ..Default::default() },
            DashFilter { name: "unused".into(), ty: "INT64".into(), value: "5".into(), ..Default::default() },
        ];
        let sql = "select * from orders where day between @start_date and @end_date and region = @region";
        let ps = bind_params(sql, "7d", &filters, today);
        let names: Vec<&str> = ps.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["end_date", "region", "start_date"]);
        assert_eq!(ps[2].value, "2026-12-22");
        assert_eq!(ps[0].value, "2026-12-28");
        assert_eq!(ps[1].value, "EMEA");
    }

    #[test]
    fn kpi_and_snapshot_round_trip() {
        let mut f = Frame::new(vec![Field::new("day", Ty::Date), Field::new("revenue_usd", Ty::Float)]);
        for (d, v) in [("2026-12-26", 1000.0), ("2026-12-27", 1250.0)] {
            f.cols[0].push_str(d);
            f.cols[1].push_float(v);
            f.len += 1;
        }
        let kpi = extract_kpi(&f);
        assert_eq!(kpi.value, "$1,250");
        assert_eq!(kpi.delta.unwrap().0, "▲ +25.0%");
        assert_eq!(kpi.spark, [1000.0, 1250.0]);

        let snap = FrameSnap::from_frame(&f, 2, 999);
        let (f2, _, at) = snap.into_frame().unwrap();
        assert_eq!((f2.len, at, f2.text(0, 1)), (2, 999, "2026-12-27".into()));

        // Times survive the copy. Copies from before `total` have lost theirs.
        let mut f = Frame::new(vec![Field::new("at", Ty::Timestamp)]);
        f.cols[0].push_int(1_700_000_000_123_456);
        f.len = 1;
        let mut snap = FrameSnap::from_frame(&f, 70_000, 1);
        let (f2, total, _) = serde_json::from_str::<FrameSnap>(&serde_json::to_string(&snap).unwrap()).unwrap().into_frame().unwrap();
        assert_eq!((f2.text(0, 0), total), (f.text(0, 0), 70_000));
        assert!(!f2.cols[0].is_null(0));
        snap.total = 0;
        assert!(snap.into_frame().is_none());
    }

    /// The trend of a long series ends with its newest value, as the number does.
    #[test]
    fn a_trend_covers_the_whole_series() {
        let mut f = Frame::new(vec![Field::new("n", Ty::Int)]);
        (0..1000).for_each(|i| f.cols[0].push_int(if i < 900 { 0 } else { i }));
        f.len = 1000;
        let k = extract_kpi(&f);
        assert_eq!((k.spark.len(), k.spark[0], k.spark[47]), (48, 0.0, 999.0));
        let def = DashboardDef { widgets: vec![WidgetDef { title: "N".into(), kind: WidgetKind::Tile, ..Default::default() }], ..Default::default() };
        let md = snapshot_markdown(&def, &[Some((&f, 1000))]);
        assert!(md.contains("▁") && md.contains("█"), "{md}");
        let def = DashboardDef { widgets: vec![WidgetDef { kind: WidgetKind::Table, ..Default::default() }], ..Default::default() };
        assert!(snapshot_markdown(&def, &[Some((&f, 70_000))]).contains("69,985 more rows"));
    }
}
