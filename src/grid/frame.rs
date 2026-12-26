//! Append-only columnar storage. Strings live in one arena per column.
use crate::bq::types::{Field, Ty};
use std::cmp::Ordering;

#[derive(Clone, Default, Debug)]
pub struct Text {
    buf: String,
    ends: Vec<usize>,
}

impl Text {
    pub fn push(&mut self, s: &str) {
        self.buf.push_str(s);
        self.ends.push(self.buf.len());
    }
    pub fn get(&self, i: usize) -> &str {
        let a = if i == 0 { 0 } else { self.ends[i - 1] };
        &self.buf[a..self.ends[i]]
    }
}

#[derive(Clone, Debug)]
pub enum Data {
    Int(Vec<i64>),
    Float(Vec<f64>),
    Bool(Vec<bool>),
    /// Microseconds since the epoch, UTC.
    Ts(Vec<i64>),
    /// Everything else, including DATE and NUMERIC, in canonical text form.
    Text(Text),
}

#[derive(Clone, Debug)]
pub struct Col {
    pub data: Data,
    nulls: Vec<bool>,
}

impl Col {
    pub fn new(ty: Ty, repeated: bool) -> Self {
        let data = match ty {
            _ if repeated => Data::Text(Text::default()),
            Ty::Int => Data::Int(vec![]),
            Ty::Float => Data::Float(vec![]),
            Ty::Bool => Data::Bool(vec![]),
            Ty::Timestamp => Data::Ts(vec![]),
            _ => Data::Text(Text::default()),
        };
        Self { data, nulls: vec![] }
    }

    pub fn is_null(&self, i: usize) -> bool {
        self.nulls[i]
    }

    pub fn push_null(&mut self) {
        match &mut self.data {
            Data::Int(v) | Data::Ts(v) => v.push(0),
            Data::Float(v) => v.push(0.0),
            Data::Bool(v) => v.push(false),
            Data::Text(t) => t.push(""),
        }
        self.nulls.push(true);
    }

    /// Pushes a scalar in BigQuery's wire format.
    pub fn push_api(&mut self, s: &str) {
        let ok = match &mut self.data {
            Data::Int(v) | Data::Ts(v) => s.parse().map(|x| v.push(x)).is_ok(),
            Data::Float(v) => s.parse().map(|x| v.push(x)).is_ok(),
            Data::Bool(v) => {
                v.push(s.eq_ignore_ascii_case("true"));
                true
            }
            Data::Text(t) => {
                t.push(s);
                true
            }
        };
        if ok { self.nulls.push(false) } else { self.push_null() }
    }

    pub fn push_str(&mut self, s: &str) {
        self.push_api(s);
    }

    pub fn push_int(&mut self, n: i64) {
        match &mut self.data {
            Data::Int(v) | Data::Ts(v) => {
                v.push(n);
                self.nulls.push(false);
            }
            _ => self.push_api(&n.to_string()),
        }
    }

    pub fn push_float(&mut self, n: f64) {
        match &mut self.data {
            Data::Float(v) => {
                v.push(n);
                self.nulls.push(false);
            }
            _ => self.push_api(&n.to_string()),
        }
    }

    /// Copies one cell from a column of the same type.
    pub fn push_from(&mut self, src: &Col, i: usize) {
        if src.nulls[i] {
            return self.push_null();
        }
        match (&mut self.data, &src.data) {
            (Data::Int(a), Data::Int(b)) | (Data::Ts(a), Data::Ts(b)) => a.push(b[i]),
            (Data::Float(a), Data::Float(b)) => a.push(b[i]),
            (Data::Bool(a), Data::Bool(b)) => a.push(b[i]),
            (Data::Text(a), Data::Text(b)) => a.push(b.get(i)),
            _ => {
                let mut s = String::new();
                src.write(i, &mut s);
                return self.push_api(&s);
            }
        }
        self.nulls.push(false);
    }

    fn append(&mut self, o: Col) {
        match (&mut self.data, o.data) {
            (Data::Int(a), Data::Int(b)) | (Data::Ts(a), Data::Ts(b)) => a.extend(b),
            (Data::Float(a), Data::Float(b)) => a.extend(b),
            (Data::Bool(a), Data::Bool(b)) => a.extend(b),
            (Data::Text(a), Data::Text(b)) => {
                let base = a.buf.len();
                a.buf.push_str(&b.buf);
                a.ends.extend(b.ends.iter().map(|e| e + base));
            }
            _ => unreachable!("pages of one result share a schema"),
        }
        self.nulls.extend(o.nulls);
    }

    /// Writes the display form. Nulls write nothing; check `is_null` first.
    pub fn write(&self, i: usize, out: &mut String) {
        use std::fmt::Write;
        if self.nulls[i] {
            return;
        }
        match &self.data {
            Data::Int(v) => _ = write!(out, "{}", v[i]),
            Data::Float(v) => _ = write!(out, "{}", v[i]),
            Data::Bool(v) => out.push_str(if v[i] { "true" } else { "false" }),
            Data::Ts(v) => out.push_str(&fmt_ts(v[i])),
            Data::Text(t) => out.push_str(t.get(i)),
        }
    }

    pub fn str(&self, i: usize) -> Option<&str> {
        match &self.data {
            Data::Text(t) if !self.nulls[i] => Some(t.get(i)),
            _ => None,
        }
    }

    /// Numeric view used by aggregates. Text parses, so NUMERIC works too.
    pub fn num(&self, i: usize) -> Option<f64> {
        if self.nulls[i] {
            return None;
        }
        match &self.data {
            Data::Int(v) | Data::Ts(v) => Some(v[i] as f64),
            Data::Float(v) => Some(v[i]),
            Data::Bool(_) => None,
            Data::Text(t) => t.get(i).parse().ok(),
        }
    }

    /// Nulls sort first ascending, matching GoogleSQL.
    pub fn cmp(&self, a: usize, b: usize, numeric_text: bool) -> Ordering {
        match (self.nulls[a], self.nulls[b]) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
        match &self.data {
            Data::Int(v) | Data::Ts(v) => v[a].cmp(&v[b]),
            Data::Float(v) => v[a].total_cmp(&v[b]),
            Data::Bool(v) => v[a].cmp(&v[b]),
            Data::Text(_) if numeric_text => {
                self.num(a).unwrap_or(f64::NAN).total_cmp(&self.num(b).unwrap_or(f64::NAN))
            }
            Data::Text(t) => t.get(a).cmp(t.get(b)),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub fields: Vec<Field>,
    pub cols: Vec<Col>,
    pub len: usize,
}

impl Frame {
    pub fn new(fields: Vec<Field>) -> Self {
        let cols = fields.iter().map(|f| Col::new(f.ty, f.repeated)).collect();
        Self { fields, cols, len: 0 }
    }

    pub fn reserve(&mut self, n: usize) {
        for c in &mut self.cols {
            c.nulls.reserve(n);
            match &mut c.data {
                Data::Int(v) | Data::Ts(v) => v.reserve(n),
                Data::Float(v) => v.reserve(n),
                Data::Bool(v) => v.reserve(n),
                Data::Text(t) => t.ends.reserve(n),
            }
        }
    }

    /// Rough size in memory.
    pub fn bytes(&self) -> usize {
        self.cols
            .iter()
            .map(|c| match &c.data {
                Data::Text(t) => t.buf.len() + t.ends.len() * 8,
                Data::Bool(v) => v.len(),
                Data::Int(v) | Data::Ts(v) => v.len() * 8,
                Data::Float(v) => v.len() * 8,
            })
            .sum()
    }

    pub fn append(&mut self, o: Frame) {
        for (a, b) in self.cols.iter_mut().zip(o.cols) {
            a.append(b);
        }
        self.len += o.len;
    }

    pub fn text(&self, col: usize, row: usize) -> String {
        let mut s = String::new();
        self.cols[col].write(row, &mut s);
        s
    }

    /// True when the column holds numbers stored as text (NUMERIC family).
    pub fn numeric_text(&self, col: usize) -> bool {
        self.fields[col].ty.numeric() && matches!(self.cols[col].data, Data::Text(_))
    }

    /// A new frame with the chosen rows and columns, for exports.
    pub fn take(&self, cols: &[usize], rows: &[u32]) -> Frame {
        let mut f = Frame::new(cols.iter().map(|&c| self.fields[c].clone()).collect());
        for (d, &c) in f.cols.iter_mut().zip(cols) {
            for &r in rows {
                d.push_from(&self.cols[c], r as usize);
            }
        }
        f.len = rows.len();
        f
    }
}

/// `2024-01-31 09:30:00[.ffffff]`, always UTC.
pub fn fmt_ts(us: i64) -> String {
    match chrono::DateTime::from_timestamp_micros(us) {
        Some(t) if us % 1_000_000 == 0 => t.format("%Y-%m-%d %H:%M:%S").to_string(),
        Some(t) => t.format("%Y-%m-%d %H:%M:%S%.f").to_string(),
        None => us.to_string(),
    }
}
