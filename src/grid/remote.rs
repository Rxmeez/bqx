//! Compiles grid operations to GoogleSQL, for data that stays in BigQuery.
use super::sheet::{Filter, Op};
use crate::bq::client::Source;
use crate::bq::types::{Field, Ty};

/// Most rows a sorted or oversized slice keeps.
pub const TOP: u64 = 100_000;
/// BigQuery refuses to store larger answers without a destination table.
pub const MAX_ANSWER: u64 = 8 << 30;

/// The complete data behind a grid, described rather than downloaded.
#[derive(Clone, Debug)]
pub struct Remote {
    pub base: Source,
    pub conds: Vec<String>,
    pub order: Vec<String>,
    /// What was done so far, for the heading.
    pub steps: Vec<String>,
}

/// A field as GoogleSQL. Fields of expanded structs carry a dotted name.
fn path(f: &Field) -> String {
    f.name.split('.').map(|p| format!("`{p}`")).collect::<Vec<_>>().join(".")
}

fn alias(f: &Field, taken: &[&str]) -> String {
    let n = f.name.replace('.', "_");
    if taken.contains(&n.to_lowercase().as_str()) { format!("`{n}_`") } else { format!("`{n}`") }
}

pub fn quote(s: &str) -> String {
    let mut o = String::from("'");
    for c in s.chars() {
        match c {
            '\'' | '\\' => o.extend(['\\', c]),
            '\n' => o += "\\n",
            '\r' => o += "\\r",
            '\t' => o += "\\t",
            _ => o.push(c),
        }
    }
    o + "'"
}

fn scalar(f: &Field) -> bool {
    !f.repeated && !matches!(f.ty, Ty::Record | Ty::Json | Ty::Geography | Ty::Bytes | Ty::Range | Ty::Interval)
}

/// The value as text, as the grid shows it: people filter by what they see.
fn text(f: &Field) -> String {
    let p = path(f);
    match f.ty {
        Ty::String if !f.repeated => p,
        // The grid leaves out the zone, writes a T and six digits, as the API does.
        Ty::Timestamp if !f.repeated => format!("replace(cast({p} as string), '+00', '')"),
        Ty::Datetime | Ty::Time if !f.repeated => format!(r"regexp_replace(replace(cast({p} as string), ' ', 'T'), r'(\.\d\d\d)$', r'\1000')"),
        // Of days, datetimes or timestamps: only the last have a zone, and each is written like the value alone.
        Ty::Range if !f.repeated => format!(
            r"if(cast({p} as string) like '%+00%', replace(cast({p} as string), '+00', ''), regexp_replace(regexp_replace(cast({p} as string), r'(\d) (\d)', r'\1T\2'), r'(\.\d\d\d)([,)])', r'\1000\2'))"
        ),
        Ty::Interval if !f.repeated => format!("cast({p} as string)"),
        Ty::Bytes if !f.repeated => format!("to_base64({p})"),
        Ty::Geography if !f.repeated => format!("st_astext({p})"),
        _ if scalar(f) => format!("cast({p} as string)"),
        // It writes a null as a text, too.
        Ty::Json | Ty::Record if !f.repeated => format!("nullif(to_json_string({p}), 'null')"),
        _ => format!("to_json_string({p})"),
    }
}

/// A typed literal, or `None` when `v` is not a value of the column's type and
/// the comparison has to happen on text, as it does on loaded rows.
fn literal(f: &Field, v: &str) -> Option<String> {
    if !scalar(f) {
        return None;
    }
    let plain = v.replace(',', "");
    let number = || plain.parse::<f64>().ok().filter(|n| n.is_finite()).map(|_| plain.clone());
    let day = chrono::NaiveDate::parse_from_str(v.get(..10).unwrap_or(""), "%Y-%m-%d").is_ok();
    let tail = v.len() == 10 || matches!(v.as_bytes().get(10), Some(b' ' | b'T'));
    match f.ty {
        Ty::String => Some(quote(v)),
        Ty::Int | Ty::Float => number(),
        Ty::Numeric => number().map(|n| format!("numeric '{n}'")),
        Ty::BigNumeric => number().map(|n| format!("bignumeric '{n}'")),
        Ty::Bool => v.parse::<bool>().ok().map(|b| b.to_string()),
        Ty::Date if v.len() == 10 && day => Some(format!("date '{v}'")),
        Ty::Time if chrono::NaiveTime::parse_from_str(v, "%H:%M:%S%.f").is_ok() => Some(format!("time '{v}'")),
        Ty::Datetime if day && tail => Some(format!("datetime {}", quote(v))),
        Ty::Timestamp if day && tail => Some(format!("timestamp {}", quote(v))),
        _ => None,
    }
}

pub fn condition(f: &Field, op: &Op, v: &str) -> String {
    let p = path(f);
    let (l, r) = match literal(f, v) {
        Some(x) => (p.clone(), x),
        None => (text(f), quote(v)),
    };
    let has = || format!("contains_substr({}, {})", text(f), quote(v));
    let re = || format!("regexp_contains({}, {})", text(f), quote(v));
    match op {
        Op::Contains => has(),
        Op::NotContains => format!("not ifnull({}, false)", has()),
        Op::Regex => re(),
        Op::NotRegex => format!("not ifnull({}, false)", re()),
        Op::Null => format!("{p} is null"),
        Op::NotNull => format!("{p} is not null"),
        Op::Eq => format!("{l} = {r}"),
        // Keeps nulls, like the same filter on loaded rows.
        Op::Ne => format!("{l} is distinct from {r}"),
        Op::Lt => format!("{l} < {r}"),
        Op::Le => format!("{l} <= {r}"),
        Op::Gt => format!("{l} > {r}"),
        Op::Ge => format!("{l} >= {r}"),
        Op::OneOf { vals, include_null } => {
            let mut parts = Vec::new();
            if !vals.is_empty() {
                let lits: Vec<Option<String>> = vals.iter().map(|x| literal(f, x)).collect();
                let all_typed = lits.iter().all(Option::is_some);
                if all_typed {
                    let list: Vec<String> = lits.into_iter().flatten().collect();
                    parts.push(format!("{p} in ({})", list.join(", ")));
                } else {
                    let list: Vec<String> = vals.iter().map(|x| quote(x)).collect();
                    parts.push(format!("{} in ({})", text(f), list.join(", ")));
                }
            }
            if *include_null {
                parts.push(format!("{p} is null"));
            }
            match parts.len() {
                0 => "false".into(),
                1 => parts.remove(0),
                _ => format!("({})", parts.join(" or ")),
            }
        }
    }
}

pub fn order(f: &Field, desc: bool) -> String {
    let key = if scalar(f) { path(f) } else { text(f) };
    if desc { format!("{key} desc") } else { key }
}

impl Remote {
    pub fn new(base: Source) -> Self {
        Self { base, conds: vec![], order: vec![], steps: vec![] }
    }

    pub fn filter(&mut self, f: &Filter, fields: &[Field]) {
        self.conds.push(condition(&fields[f.col], &f.op, &f.val));
    }

    fn filtered(&self, table: &str) -> String {
        let mut s = format!("from {table}");
        for (i, c) in self.conds.iter().enumerate() {
            s += &format!("\n{} {c}", if i == 0 { "where" } else { "  and" });
        }
        s
    }

    /// The rows themselves. Only `cols` are read, so hidden columns cost nothing.
    pub fn rows(&self, table: &str, cols: Option<&[&Field]>, limit: bool) -> String {
        let list = match cols {
            None => "*".into(),
            Some(c) => c.iter().map(|f| if f.name.contains('.') { format!("{} as {}", path(f), alias(f, &[])) } else { path(f) }).collect::<Vec<_>>().join(", "),
        };
        let mut s = format!("select {list}\n{}", self.filtered(table));
        if !self.order.is_empty() {
            s += &format!("\norder by {}", self.order.join(", "));
        }
        if limit || !self.order.is_empty() {
            s += &format!("\nlimit {TOP}");
        }
        s
    }

    pub fn freq(&self, table: &str, f: &Field) -> String {
        let (n, from) = (alias(f, &["count", "percent", "share"]), self.filtered(table));
        let v = if scalar(f) { path(f) } else { text(f) };
        let sub = from.replace('\n', "\n    ");
        format!(
            "select *, repeat('█', cast(round(24 * `count` / max(`count`) over ()) as int64)) as share\nfrom (\n  select {v} as {n}, count(*) as `count`,\n    round(100 * count(*) / (select count(*) {sub}), 2) as percent\n  {}\n  group by 1\n  order by 2 desc\n  limit {TOP}\n)\norder by 2 desc",
            from.replace('\n', "\n  ")
        )
    }

    pub fn group(&self, table: &str, by: &[&Field], nums: &[&Field]) -> String {
        let mut out: Vec<String> = by.iter().map(|f| format!("{} as {}", if scalar(f) { path(f) } else { text(f) }, alias(f, &["count"]))).collect();
        out.push("count(*) as `count`".into());
        for f in nums {
            let n = f.name.replace('.', "_");
            out.push(format!("sum({}) as `sum_{n}`", path(f)));
            out.push(format!("round(avg({}), 6) as `avg_{n}`", path(f)));
        }
        let keys: Vec<String> = (1..=by.len()).map(|i| i.to_string()).collect();
        format!("select\n  {}\n{}\ngroup by {}\norder by {} desc\nlimit {TOP}", out.join(",\n  "), self.filtered(table), keys.join(", "), by.len() + 1)
    }

    /// Rows, sum, count, lowest and highest value for each point of a chart.
    /// Fine enough to be grouped further here, without asking again.
    pub fn chart(&self, table: &str, x: &Field, y: Option<&Field>, split: Option<&Field>, time: bool) -> String {
        let p = path(x);
        let at = match x.ty {
            Ty::Timestamp => format!("timestamp_trunc({p}, hour)"),
            Ty::Datetime => format!("datetime_trunc({p}, hour)"),
            _ if scalar(x) => p,
            _ => text(x),
        };
        let v = y.map_or("1".into(), path);
        let part = split.map_or(String::new(), |s| format!("ifnull({}, 'null') as part_,\n  ", text(s)));
        let points = format!(
            "select {at} as x_,\n  {part}count(*) as n_, cast(sum({v}) as float64) as total_, count({v}) as vals_,\n  cast(min({v}) as float64) as low_, cast(max({v}) as float64) as high_\n{}\ngroup by {}",
            self.filtered(table),
            if split.is_some() { "1, 2" } else { "1" }
        );
        if split.is_none() {
            return format!("{points}\norder by {}\nlimit {TOP}", if time { "1" } else { "abs(total_) desc" });
        }
        // Without its table, `total_` in the order means the sum above it.
        // Only the five largest parts get a colour, so the others are added up.
        let order = if time { "1" } else { "sum(abs(sum(ranked.total_))) over (partition by x_) desc" };
        format!(
            "with points as (\n  {}\n), sized as (\n  select *, sum(abs(total_)) over (partition by part_) as size_\n  from points\n), ranked as (\n  select *, dense_rank() over (order by size_ desc, part_) as rank_\n  from sized\n)\nselect x_, if(rank_ <= 5, part_, 'other') as part_,\n  sum(n_) as n_, sum(total_) as total_, sum(vals_) as vals_, min(low_) as low_, max(high_) as high_\nfrom ranked\ngroup by 1, 2\norder by {order}\nlimit {TOP}",
            points.replace('\n', "\n  ")
        )
    }

    /// One pass over the table, then one row per column.
    pub fn describe(&self, table: &str, cols: &[&Field]) -> String {
        let (mut agg, mut out) = (vec!["count(*) as n".to_string()], vec![]);
        for (i, f) in cols.iter().enumerate() {
            let (p, t) = (path(f), text(f));
            let ends = |g: &str| if f.ty == Ty::Timestamp && !f.repeated {
                format!("format_timestamp('%F %T', {g}({p}))")
            } else if scalar(f) { format!("cast({g}({p}) as string)") } else { format!("substr({g}({t}), 1, 200)") };
            agg.push(format!("countif({p} is null) as z{i}, approx_count_distinct({t}) as d{i}, {} as a{i}, {} as b{i}", ends("min"), ends("max")));
            let (mean, median) = if f.ty.numeric() && !f.repeated {
                agg.push(format!("cast(avg({p}) as float64) as m{i}, cast(approx_quantiles({p}, 2)[offset(1)] as float64) as q{i}"));
                (format!("m{i}"), format!("q{i}"))
            } else {
                ("null".into(), "null".into())
            };
            out.push(format!(
                "struct({} as `column`, {} as `type`, z{i} as `nulls`, round(100 * z{i} / nullif(n, 0), 1) as `null_pct`, d{i} as `approx_distinct`, a{i} as `min`, b{i} as `max`, cast({mean} as float64) as `mean`, cast({median} as float64) as `approx_median`)",
                quote(&f.name),
                quote(&f.type_label())
            ));
        }
        format!("select c.*\nfrom (\n  select\n    {}\n  {}\n), unnest([\n  {}\n]) as c", agg.join(",\n    "), self.filtered(table).replace('\n', "\n  "), out.join(",\n  "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bq::types::TableRef;

    #[test]
    fn conditions_are_typed_and_escaped() {
        let c = |ty, s: &str| {
            let f = Filter::parse(0, s).unwrap();
            condition(&Field::new("x", ty), &f.op, &f.val)
        };
        assert_eq!(c(Ty::Int, ">1,000"), "`x` > 1000");
        assert_eq!(c(Ty::Int, "=abc"), "cast(`x` as string) = 'abc'");
        assert_eq!(c(Ty::String, "=it's \\"), r"`x` = 'it\'s \\'");
        assert_eq!(c(Ty::String, "!=a"), "`x` is distinct from 'a'");
        assert_eq!(c(Ty::Date, ">=2026-01-31"), "`x` >= date '2026-01-31'");
        assert_eq!(c(Ty::Date, ">=2026"), "cast(`x` as string) >= '2026'");
        assert_eq!(c(Ty::Timestamp, "<2026-01-31 10:00:00"), "`x` < timestamp '2026-01-31 10:00:00'");
        assert_eq!(c(Ty::Json, "a"), "contains_substr(nullif(to_json_string(`x`), 'null'), 'a')");
        // As the grid shows them, or a value seen there would not be found.
        assert_eq!(c(Ty::Bytes, "=aGk="), "to_base64(`x`) = 'aGk='");
        assert_eq!(c(Ty::Geography, "=POINT(1 2)"), "st_astext(`x`) = 'POINT(1 2)'");
        let range = c(Ty::Range, "~^.2020");
        assert!(range.starts_with("regexp_contains(if(cast(`x` as string) like '%+00%', ") && range.ends_with(", '^.2020')"), "{range}");
        assert_eq!(c(Ty::Time, "=10:00:00.500000"), "`x` = time '10:00:00.500000'");
        assert_eq!(c(Ty::Datetime, "31T10"), r"contains_substr(regexp_replace(replace(cast(`x` as string), ' ', 'T'), r'(\.\d\d\d)$', r'\1000'), '31T10')");
        assert_eq!(c(Ty::Timestamp, "~:00$"), "regexp_contains(replace(cast(`x` as string), '+00', ''), ':00$')");
        assert_eq!(c(Ty::String, "!a"), "not ifnull(contains_substr(`x`, 'a'), false)");
        assert_eq!(c(Ty::Float, "=1e400"), "cast(`x` as string) = '1e400'");
    }

    #[test]
    fn slices_read_only_what_they_need() {
        let mut r = Remote::new(Source::Table(TableRef::new("p", "d", "t")));
        let (a, b) = (Field::new("a", Ty::Int), Field::new("s.b", Ty::String));
        r.conds.push("`a` > 1".into());
        assert_eq!(r.rows("t", Some(&[&a, &b]), false), "select `a`, `s`.`b` as `s_b`\nfrom t\nwhere `a` > 1");
        r.order.push(order(&a, true));
        assert!(r.rows("t", None, false).ends_with("order by `a` desc\nlimit 100000"));
        assert!(r.group("t", &[&b], &[&a]).contains("group by 1\norder by 2 desc"));
        assert!(r.freq("t", &Field::new("count", Ty::Int)).contains("`count` as `count_`"));
        let (d, n) = (Field::new("ts", Ty::Timestamp), Field::new("n", Ty::Numeric));
        let q = r.chart("t", &d, Some(&n), None, true);
        assert!(q.contains("timestamp_trunc(`ts`, hour) as x_") && q.contains("where `a` > 1") && q.contains("order by 1"));
        let q = r.chart("t", &b, None, Some(&a), false);
        assert!(q.contains("sum(1)") && q.contains("ifnull(cast(`a` as string), 'null') as part_") && q.contains("rank_ <= 5") && q.contains("sum(ranked.total_)"));
    }

    /// The same filters on the same rows, here and in BigQuery. Generated rows, so free.
    /// BQX_PROJECT=.. cargo test --release live_filters -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "needs BigQuery"]
    async fn live_filters() {
        use crate::bq::client::{Client, RunOpts};
        use crate::grid::sheet::{Kind, Sheet};
        let table = format!("({})", include_str!("../bq/live_rows.sql").replace("@thousands", "1"));
        let project = std::env::var("BQX_PROJECT").unwrap();
        let (bq, o) = (Client::new().unwrap(), RunOpts { max_bytes: Some(1), ..Default::default() });
        let (_, all) = bq.start_wait(&project, &format!("select * from {table} where id <= 40 order by id"), &o, 100).await.unwrap();
        let f = std::sync::Arc::new(all.frame);
        assert_eq!(f.len, 40);
        let mut jobs = vec![];
        for (col, field) in f.fields.iter().enumerate() {
            // Lists of fractions are written with other digits, and nobody filters by them.
            if field.name == "floats" {
                continue;
            }
            let seen: Vec<String> = [0, 9, 12, 21].iter().filter(|&&r| !f.cols[col].is_null(r)).map(|&r| f.text(col, r)).filter(|v| v.len() < 80 && !v.contains('\n')).collect();
            let mut filters = vec![Filter { col, op: Op::Null, val: String::new() }, Filter { col, op: Op::NotNull, val: String::new() }];
            for v in seen.iter().filter(|v| !v.is_empty()) {
                let part: String = v.chars().skip(v.chars().count() / 3).take(4).collect();
                filters.extend([Op::Eq, Op::Ne, Op::Lt, Op::Le, Op::Gt, Op::Ge, Op::Contains].map(|op| Filter { col, op, val: v.clone() }));
                filters.extend([Op::Contains, Op::NotContains].map(|op| Filter { col, op, val: part.clone() }));
                let end: String = v.chars().skip(v.chars().count().saturating_sub(2)).collect();
                filters.extend([Op::Regex, Op::NotRegex].map(|op| Filter { col, op, val: format!("{}$", end.replace(['(', ')', '[', ']', '{', '}', '"'], ".")) }));
            }
            filters.push(Filter { col, op: Op::OneOf { vals: seen, include_null: true }, val: String::new() });
            let list: Vec<_> = filters.iter().enumerate().map(|(i, x)| format!("string_agg(if({}, cast(id as string), null), ',' order by id) as c{i}", condition(field, &x.op, &x.val))).collect();
            let sorts = [false, true].map(|d| format!("string_agg(cast(id as string), ',' order by {}, id) as s{}", order(field, d), d as u8));
            let sql = format!("select {} from {table} where id <= 40", list.into_iter().chain(sorts).collect::<Vec<_>>().join(",\n"));
            jobs.push((field.clone(), filters, sql));
        }
        let ran = futures::future::join_all(jobs.iter().map(|(_, _, sql)| bq.start_wait(&project, sql, &o, 10))).await;
        let mut bad = 0;
        for ((field, filters, _), res) in jobs.iter().zip(ran) {
            let page = match res {
                Ok((_, p)) => p.frame,
                Err(e) => {
                    bad += 1;
                    println!("{} {:?}: {e:#}", field.name, field.ty);
                    continue;
                }
            };
            for desc in [false, true] {
                let mut s = Sheet::new("t", Kind::Data, f.clone());
                s.goto_src(f.fields.iter().position(|x| x.name == field.name).unwrap());
                s.sort(crate::grid::sheet::Sort::Only(desc));
                let here = s.rows.iter().map(|&r| f.text(0, r as usize)).collect::<Vec<_>>().join(",");
                let there = page.text(filters.len() + desc as usize, 0);
                if here != there {
                    bad += 1;
                    println!("{} {:?} sorted, descending {desc}\n  here  {here}\n  there {there}", field.name, field.ty);
                }
            }
            for (i, x) in filters.iter().enumerate() {
                let mut s = Sheet::new("t", Kind::Data, f.clone());
                s.add_filter(x.clone());
                let here = s.rows.iter().map(|&r| f.text(0, r as usize)).collect::<Vec<_>>().join(",");
                let there = if page.cols[i].is_null(0) { String::new() } else { page.text(i, 0) };
                // The last digits of a fraction are written differently.
                if here != there && !(field.ty == Ty::Float && matches!(x.op, Op::Regex | Op::NotRegex)) {
                    bad += 1;
                    println!("{} {:?} {x:?}\n  here  {here}\n  there {there}", field.name, field.ty);
                }
            }
        }
        assert_eq!(bad, 0);
    }
}
