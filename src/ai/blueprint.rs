//! AI Mini-Dashboard Blueprint contract, JSON parser, per-widget SQL prompt, and deterministic axis binding.
use super::recipes;
use crate::bq::types::{Field, Ty};
use crate::dashboard::{CardWidth, ChartCfg, DashFilter, WidgetKind};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

// ---- Phase 2: AI Mini-Dashboard Blueprint Contract ---------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Blueprint {
    pub name: String,
    #[serde(default = "default_range")]
    pub date_range: String,
    #[serde(default)]
    pub filters: Vec<BlueprintFilter>,
    #[serde(default)]
    pub widgets: Vec<BlueprintWidget>,
}

fn default_range() -> String {
    "14d".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlueprintFilter {
    pub name: String,
    #[serde(default = "default_filter_ty")]
    pub ty: String,
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub options: Vec<String>,
}

fn default_filter_ty() -> String {
    "STRING".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlueprintWidget {
    pub title: String,
    #[serde(default = "default_widget_kind")]
    pub kind: String,
    #[serde(default = "default_width")]
    pub width: String,
    pub goal: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_widget_kind() -> String {
    "line".into()
}

fn default_width() -> String {
    "half".into()
}

fn default_enabled() -> bool {
    true
}

impl BlueprintWidget {
    pub fn kind_enum(&self) -> (WidgetKind, bool) {
        match self.kind.trim().to_ascii_lowercase().as_str() {
            "tile" | "kpi" | "metric" => (WidgetKind::Tile, false),
            "bar" | "bars" | "barchart" => (WidgetKind::Chart, true),
            "table" | "grid" | "list" => (WidgetKind::Table, false),
            _ => (WidgetKind::Chart, false),
        }
    }

    pub fn width_enum(&self) -> CardWidth {
        if self.width.eq_ignore_ascii_case("full") { CardWidth::Full } else { CardWidth::Half }
    }

    pub fn cycle_kind(&mut self) {
        self.kind = match self.kind.trim().to_ascii_lowercase().as_str() {
            "tile" | "kpi" | "metric" => "line".into(),
            "bar" | "bars" | "barchart" => "table".into(),
            "table" | "grid" | "list" => "tile".into(),
            _ => "bar".into(),
        };
    }

    pub fn toggle_width(&mut self) {
        self.width = if self.width.eq_ignore_ascii_case("full") { "half".into() } else { "full".into() };
    }
}

pub const BLUEPRINT_SYSTEM: &str = "You design compact BigQuery monitoring mini-dashboards for bqx.
Reply with ONE valid JSON object and nothing else (no markdown explanation).
Schema:
{
  \"name\": \"Short dashboard title (2-5 words)\",
  \"date_range\": \"7d\" | \"14d\" | \"30d\" | \"90d\",
  \"filters\": [
    {\"name\": \"param_name\", \"ty\": \"STRING\", \"default\": \"\", \"options\": [\"val1\", \"val2\"]}
  ],
  \"widgets\": [
    {\"title\": \"Short card title\", \"kind\": \"tile\" | \"line\" | \"bar\" | \"table\", \"width\": \"half\" | \"full\", \"goal\": \"One concise sentence describing the exact BigQuery metric/breakdown using only the given tables & columns\"}
  ]
}
Rules:
- Plan 3 to 5 high-signal widgets: typically 1-2 headline KPI tiles (half width), 1-2 trend/breakdown charts (line or bar), and 1 detail table (full width).
- Only include 0 to 2 shared filters that actually match real categorical columns in the given tables.
- Every widget goal must be answerable solely from the given tables and columns.
- Do NOT write SQL yet — only the JSON blueprint.";

/// Extracts and validates a `Blueprint` JSON object from model output (tolerating fences/prose).
pub fn parse_blueprint(raw: &str) -> Result<Blueprint> {
    let stripped = match raw.split_once("```") {
        Some((_, rest)) => {
            let inner = rest.split_once("```").map_or(rest, |x| x.0);
            inner.split_once('\n').filter(|(l, _)| l.trim().chars().all(char::is_alphanumeric)).map_or(inner, |x| x.1)
        }
        None => raw,
    };
    let start = stripped.find('{').context("AI reply did not contain a JSON blueprint")?;
    let end = stripped.rfind('}').filter(|&e| e > start).context("AI reply JSON blueprint was truncated")?;
    let json_str = &stripped[start..=end];
    let mut bp: Blueprint = serde_json::from_str(json_str).context("Could not parse dashboard blueprint JSON")?;
    if bp.name.trim().is_empty() {
        bp.name = "AI Mini Dashboard".into();
    }
    if !["7d", "14d", "30d", "90d", "today", "ytd"].contains(&bp.date_range.as_str()) {
        bp.date_range = "14d".into();
    }
    bp.filters.retain(|f| !f.name.trim().is_empty());
    bp.filters.truncate(3);
    for f in &mut bp.filters {
        f.name = f.name.trim().trim_start_matches('@').replace(' ', "_");
        if f.ty.trim().is_empty() {
            f.ty = "STRING".into();
        }
    }
    bp.widgets.retain(|w| !w.title.trim().is_empty() && !w.goal.trim().is_empty());
    bp.widgets.truncate(6);
    for w in &mut bp.widgets {
        w.enabled = true;
    }
    if bp.widgets.is_empty() {
        bail!("Blueprint contained no widgets");
    }
    Ok(bp)
}

/// Builds the per-widget SQL prompt enforcing bqx's shared dashboard filter parameters.
pub fn widget_sql_prompt(tables_notes: &str, value_notes: &str, team_ctx: &str, date_range: &str, filters: &[DashFilter], w: &BlueprintWidget) -> String {
    let kind_hint = match w.kind_enum() {
        (WidgetKind::Tile, _) => "Output 1 row with 1-2 headline numeric columns (e.g. total value, optionally a comparison/secondary column).",
        (WidgetKind::Chart, false) => "Output a time-series or ordered X column first (DATE/TIMESTAMP), a numeric metric column, and optionally 1 low-cardinality STRING series column. Order by the X column ascending.",
        (WidgetKind::Chart, true) => "Output a category or date column first, then 1-2 numeric metric columns. Limit to top 12 categories if categorical.",
        (WidgetKind::Table, _) => "Output a clean summary table (3-6 columns, LIMIT 50) ordered by the most important metric descending.",
    };
    let mut param_rules = format!(
        "Shared dashboard parameters (always bound at runtime):\n- @start_date (DATE) and @end_date (DATE), currently covering {date_range}. Filter the main date/timestamp column using `DATE(col) BETWEEN @start_date AND @end_date` when a date/timestamp column exists."
    );
    for f in filters {
        if f.ty.eq_ignore_ascii_case("STRING") {
            param_rules += &format!("\n- @{} (STRING): optional filter. Handle empty string with `(@{} = '' OR col = @{})`.", f.name, f.name, f.name);
        } else {
            param_rules += &format!("\n- @{} ({}): optional filter. Handle NULL with `(@{} IS NULL OR col = @{})`.", f.name, f.ty, f.name, f.name);
        }
    }
    let ctx_block = if team_ctx.trim().is_empty() { String::new() } else { format!("\n\n{team_ctx}") };
    format!(
        "Tables:\n{tables_notes}{value_notes}{ctx_block}\n{param_rules}\n\nWidget: {}\nLayout requirement: {kind_hint}\n{}Request: {}",
        w.title,
        recipes(&w.goal),
        w.goal
    )
}

/// Deterministically binds chart axes from BigQuery's free dry-run output fields.
pub fn bind_widget_from_fields(fields: &[Field], kind_hint: (WidgetKind, bool)) -> (WidgetKind, Option<ChartCfg>) {
    let (kind, bars) = kind_hint;
    if kind != WidgetKind::Chart {
        return (kind, None);
    }
    // For bar charts, respect an explicit leading STRING category column instead of
    // hijacking X with a trailing `updated_at` timestamp column.
    let x_idx = if bars && fields.first().is_some_and(|f| matches!(f.ty, Ty::String) && !f.repeated) {
        0
    } else {
        fields
            .iter()
            .position(|f| matches!(f.ty, Ty::Date | Ty::Timestamp | Ty::Datetime))
            .or_else(|| fields.iter().position(|f| matches!(f.ty, Ty::String) && !f.repeated))
            .unwrap_or(0)
    };
    let num_cols: Vec<usize> = fields.iter().enumerate().filter(|(i, f)| *i != x_idx && f.ty.numeric() && !f.repeated).map(|(i, _)| i).collect();
    if num_cols.is_empty() {
        return (WidgetKind::Table, None);
    }
    let split = fields
        .iter()
        .enumerate()
        .find(|(i, f)| *i != x_idx && !num_cols.contains(i) && matches!(f.ty, Ty::String) && !f.repeated)
        .map(|(_, f)| f.name.clone());
    let x = fields.get(x_idx).map(|f| f.name.clone()).unwrap_or_default();
    let y = if split.is_some() {
        vec![fields[num_cols[0]].name.clone()]
    } else {
        num_cols.iter().take(3).map(|&i| fields[i].name.clone()).collect()
    };
    let grain = if fields.get(x_idx).is_some_and(|f| matches!(f.ty, Ty::Date | Ty::Timestamp | Ty::Datetime)) {
        "day".into()
    } else {
        "auto".into()
    };
    (
        WidgetKind::Chart,
        Some(ChartCfg {
            x,
            y,
            split,
            agg: "sum".into(),
            grain,
            bars,
        }),
    )
}

#[test]
fn a_reply_with_its_braces_the_wrong_way_round_is_an_error() {
    assert!(parse_blueprint("} {").is_err());
}
