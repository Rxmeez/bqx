//! Compares two queries inside BigQuery, for results of any size. Rows are
//! matched by their dimensions; numbers are summed and compared.
//!
//! Grouping both results together finds the same partners as a full outer join
//! on every dimension, but also matches nulls, and cannot multiply rows when the
//! dimensions do not name a row uniquely.
use super::diff::{By, Diff, Place, measure};
use super::sheet::Sheet;
use crate::bq::types::{Field, Ty, Unit};
use std::collections::HashSet;

/// Most differences that are listed; the counts cover all of them.
pub const TOP: usize = 100_000;
/// Marks a comparison written here.
pub const MARK: &str = "-- bqx compare";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Role {
    /// Part of the key.
    Match,
    Compare,
    Skip,
}

impl Role {
    pub fn next(self) -> Self {
        match self {
            Self::Match => Self::Compare,
            Self::Compare => Self::Skip,
            Self::Skip => Self::Match,
        }
    }
}

/// A column both queries have.
#[derive(Clone, Debug)]
pub struct Shared {
    pub a: Field,
    pub b: Field,
    pub role: Role,
}

/// Lines up the columns of two queries, and lists what cannot be compared and why.
pub fn columns(a: &[Field], b: &[Field]) -> (Vec<Shared>, Vec<String>) {
    // BigQuery calls columns without a name f0_, f1_, and no query can refer to them.
    let nameless = |f: &Field| f.name.strip_prefix('f').and_then(|n| n.strip_suffix('_')).is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()));
    let twin = |f: &Field, of: &[Field]| of.iter().find(|g| g.name.eq_ignore_ascii_case(&f.name)).cloned();
    let (mut out, mut notes) = (vec![], vec![]);
    if a.iter().chain(b).any(nameless) {
        notes.push("A column without a name is left out. Name it with AS to compare it".to_string());
    }
    for f in b.iter().filter(|f| !nameless(f)) {
        if let Some(a) = twin(f, a) {
            out.push(Shared { role: guess(f), a, b: f.clone() });
        }
    }
    for (side, of, other) in [("the first", a, b), ("the second", b, a)] {
        let only: Vec<_> = of.iter().filter(|f| !nameless(f) && twin(f, other).is_none()).map(|f| f.name.as_str()).collect();
        if !only.is_empty() {
            notes.push(format!("Only in {side}: {}", only.join(", ")));
        }
    }
    (out, notes)
}

/// Dimensions name a row, measures are compared, and the time a row was loaded
/// says nothing about it.
fn guess(f: &Field) -> Role {
    let n = f.name.to_lowercase();
    let load = ["loaded_at", "load_time", "ingest", "synced", "inserted_at", "updated_at", "processed_at", "modified_at", "_etl", "_airbyte", "_fivetran"];
    match measure(f) {
        _ if load.iter().any(|l| n.contains(l)) => Role::Skip,
        Some(false) => Role::Match,
        _ => Role::Compare,
    }
}

fn nested(f: &Field) -> bool {
    f.repeated || matches!(f.ty, Ty::Record | Ty::Json | Ty::Geography | Ty::Range | Ty::Interval)
}

fn number(f: &Field) -> bool {
    f.ty.numeric() && !f.repeated
}

/// The name as SQL, in backticks only where it needs them.
fn id(n: &str) -> String {
    crate::sql::quote_path(n)
}

/// The column in a form that can be grouped and compared with the other side.
fn value(f: &Field, other: &Field) -> String {
    let n = id(&f.name);
    if nested(f) {
        format!("to_json_string({n})")
    } else if f.ty != other.ty && !(number(f) && number(other)) {
        format!("cast({n} as string)")
    } else {
        n
    }
}

pub fn sql(a: (&str, &str), b: (&str, &str), cols: &[Shared]) -> String {
    let mut used: HashSet<String> = ["change", "totals", "is_b", "row_count_a", "row_count_b"].map(String::from).into();
    let mut name = |n: &str| {
        let mut n = n.to_string();
        while !["", "_a", "_b"].iter().all(|s| !used.contains(&format!("{n}{s}").to_lowercase())) {
            n.push('_');
        }
        used.extend(["", "_a", "_b"].map(|s| format!("{n}{s}").to_lowercase()));
        n
    };
    let cols: Vec<(&Shared, String)> = cols.iter().filter(|c| c.role != Role::Skip).map(|c| {
        // A key called x_a next to one called x_b would look like two sides of x.
        let clash = c.role == Role::Match && c.b.name.to_lowercase().ends_with("_a");
        (c, name(&if clash { format!("{}_", c.b.name) } else { c.b.name.clone() }))
    }).collect();
    let of = |r: Role| cols.iter().filter(move |c| c.0.role == r);
    let keys: Vec<String> = of(Role::Match).map(|c| id(&c.1)).collect();
    let side = |first: bool| -> String {
        let l = cols.iter().map(|(c, n)| {
            let v = if first { value(&c.a, &c.b) } else { value(&c.b, &c.a) };
            if first && v != id(n) { format!(", {v} as {}", id(n)) } else { format!(", {v}") }
        });
        l.collect()
    };
    let mut pairs = String::new();
    let mut tests = String::new();
    for (c, n) in of(Role::Compare) {
        let f = if number(&c.a) && number(&c.b) { "sum" } else { "max" };
        let (n, x, y) = (id(n), id(&format!("{n}_a")), id(&format!("{n}_b")));
        pairs += &format!("    {f}(if(is_b, null, {n})) as {x}, {f}(if(is_b, {n}, null)) as {y},\n");
        // Sums of FLOAT64 differ in their last digits from run to run.
        tests += &if f == "sum" && (c.a.ty == Ty::Float || c.b.ty == Ty::Float) {
            format!("\n        or not ifnull({x} = {y} or abs({x} - {y}) <= 1e-9 * greatest(abs({x}), abs({y})), {x} is null and {y} is null)")
        } else {
            format!("\n        or {x} is distinct from {y}")
        };
    }
    let list = |end: &str| if keys.is_empty() { String::new() } else { format!("{}{end}", keys.join(", ")) };
    let (group, order) = if keys.is_empty() { Default::default() } else { (format!("\n  group by {}", keys.join(", ")), format!("\norder by {}", keys.join(", "))) };
    let clean = |s: &str| s.replace(['\n', '\r'], " ");
    format!(
        "{MARK}: rows are matched by {by}, numbers are summed
-- a: {na}
-- b: {nb}
with sides as (
  select false as is_b{sa} from (
{qa}
  )
  union all
  select true{sb} from (
{qb}
  )
),
compared as (
  select {klist}
{pairs}    countif(not is_b) as row_count_a, countif(is_b) as row_count_b
  from sides{group}
),
marked as (
  select
    case
      when row_count_a = 0 then 'added'
      when row_count_b = 0 then 'removed'
      when row_count_a != row_count_b{tests}
        then 'changed'
      else 'same'
    end as change,
    *
  from compared
)
select
  *,
  (
    select as struct
      countif(change = 'added') as added,
      countif(change = 'removed') as removed,
      countif(change = 'changed') as changed,
      countif(change = 'same') as same
    from marked
  ) as totals
from marked
where change != 'same'{order}
limit {TOP}",
        by = if keys.is_empty() { "nothing, only totals are compared".into() } else { clean(&keys.join(", ").replace('`', "")) },
        na = clean(a.0),
        nb = clean(b.0),
        sa = side(true),
        sb = side(false),
        qa = a.1,
        qb = b.1,
        klist = list(","),
    )
}

/// Turns the answer of such a query into a comparison to look through.
pub fn adopt(s: &mut Sheet, sql: &str) -> bool {
    let mut lines = sql.lines().skip_while(|l| !l.starts_with(MARK)).skip(1);
    let mut side = |p: &str| lines.next().and_then(|l| l.strip_prefix(p)).map(|n| n.trim().to_string());
    let (Some(a), Some(b)) = (side("-- a:"), side("-- b:")) else { return false };
    let f = &s.frame;
    let n = f.fields.len();
    // An edited query may answer with something else.
    if n < 4 || f.fields[0].name != "change" || f.fields[n - 1].name != "totals" || f.fields[n - 1].ty != Ty::Record || f.fields[n - 2].name != "row_count_b" {
        return false;
    }
    let mut cols = vec![Place { old: None, twin: None, hot: false }; n];
    let mut keys = vec![];
    let mut i = 1;
    while i < n - 1 {
        let next = f.fields[i].name.strip_suffix("_a").map(|x| format!("{x}_b"));
        if i + 1 < n - 1 && next.is_some_and(|x| f.fields[i + 1].name == x) {
            cols[i] = Place { old: Some(true), twin: Some(i + 1), hot: false };
            cols[i + 1] = Place { old: Some(false), twin: Some(i), hot: false };
            i += 2;
        } else {
            keys.push(i);
            i += 1;
        }
    }
    let by = if keys.is_empty() { By::Position } else { By::Columns(keys.iter().map(|&k| f.fields[k].name.clone()).collect()) };
    let mut d = Diff { old: false, names: [a, b], by, added: 0, removed: 0, changed: 0, same: 0, lost: 0, gained: 0, part: [None, None], sql: true, refactor: None, cols };
    if f.len > 0
        && let Ok(t) = serde_json::from_str::<serde_json::Value>(&f.text(n - 1, 0))
    {
        let get = |k: &str| t[k].as_u64().or_else(|| t[k].as_str().and_then(|s| s.parse().ok())).unwrap_or(0) as usize;
        (d.added, d.removed, d.changed, d.same) = (get("added"), get("removed"), get("changed"), get("same"));
        let all = d.added + d.removed + d.changed;
        d.part[1] = (all > TOP).then_some((TOP as u64, all as u64));
    }
    std::sync::Arc::make_mut(&mut s.frame).fields[0].unit = Unit::Change;
    s.cols.retain(|c| !d.is_old(c.src));
    for c in &mut s.cols {
        c.pinned = c.src == 0 || keys.contains(&c.src);
        // Counts of one row each are no news; `scan` brings them back.
        c.hidden = c.src >= n - 2;
    }
    s.diff = Some(d);
    s.autosize();
    scan(s, 0);
    s.first_change();
    true
}

/// Looks for changed columns, and for keys that stand for several rows, in rows
/// from `from` on.
pub(super) fn scan(s: &mut Sheet, from: usize) {
    let Some(d) = s.diff.as_mut().filter(|d| d.sql) else { return };
    let f = &s.frame;
    for c in 1..d.cols.len() {
        if d.cols[c].old == Some(true) && !d.cols[c].hot {
            let t = d.cols[c].twin.unwrap_or(c);
            d.cols[c].hot = true;
            let hot = (from..f.len).any(|r| d.changed(f, c, r));
            (d.cols[c].hot, d.cols[t].hot) = (hot, hot);
        }
    }
    let (a, b) = (f.fields.len() - 3, f.fields.len() - 2);
    if (from..f.len).any(|r| [a, b].iter().any(|&c| f.cols[c].num(r).is_some_and(|n| n > 1.0))) {
        s.cols.iter_mut().filter(|c| c.src == a || c.src == b).for_each(|c| c.hidden = false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(n: &str, t: Ty) -> Field {
        Field::new(n, t)
    }

    #[test]
    fn dimensions_are_the_key_and_numbers_are_compared() {
        let a = [f("city", Ty::String), f("day", Ty::Date), f("store_id", Ty::Int), f("orders", Ty::Int), f("rate", Ty::Float), f("updated_at", Ty::Timestamp), f("gone", Ty::Int), f("tags", Ty::Json)];
        let b = [f("City", Ty::String), f("day", Ty::Date), f("store_id", Ty::Int), f("orders", Ty::Numeric), f("rate", Ty::Float), f("updated_at", Ty::Timestamp), f("f0_", Ty::Int), f("tags", Ty::Json)];
        let (c, notes) = columns(&a, &b);
        let roles: Vec<_> = c.iter().map(|c| (c.b.name.as_str(), c.role)).collect();
        use Role::*;
        assert_eq!(roles, [("City", Match), ("day", Match), ("store_id", Match), ("orders", Compare), ("rate", Compare), ("updated_at", Skip), ("tags", Compare)]);
        assert!(notes[0].contains("Name it with AS") && notes[1] == "Only in the first: gone" && notes.len() == 2, "{notes:?}");
        let q = sql(("Before", "select 1"), ("After", "select 2"), &c);
        for want in ["-- a: Before\n-- b: After\n", "select false as is_b, city as City", "group by City, day, store_id\n", "sum(if(is_b, null, orders)) as orders_a", "max(if(is_b, tags, null)) as tags_b", "to_json_string(tags)", "abs(rate_a - rate_b)", "or orders_a is distinct from orders_b"] {
            assert!(q.contains(want), "{want}\n{q}");
        }
        assert!(!q.contains("updated_at"));
    }

    #[test]
    fn names_never_clash_and_types_meet() {
        let s = |n: &str, a, b, role| Shared { a: f(n, a), b: f(n, b), role };
        let q = sql(("a", "x"), ("b", "y"), &[s("change", Ty::Int, Ty::String, Role::Match), s("x_a", Ty::String, Ty::String, Role::Match), s("x", Ty::Int, Ty::Int, Role::Compare)]);
        assert!(q.contains("cast(change as string) as change_"), "{q}");
        assert!(q.contains("group by change_, x_a_"), "{q}");
        let q = sql(("a", "x"), ("b", "y"), &[s("n", Ty::Int, Ty::Int, Role::Compare)]);
        assert!(!q.contains("group by") && !q.contains("order by"), "without a key the totals are compared\n{q}");
    }
}
