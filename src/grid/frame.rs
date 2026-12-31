//! Append-only columnar storage. Strings live in one arena per column.
use crate::bq::types::{Field, Ty};
use std::cmp::Ordering;

#[derive(Clone, Debug)]
enum Ends {
    /// 4 bytes/row for string arenas up to 4 GiB (almost every column).
    U32(Vec<u32>),
    /// Automatic fallback if a single string column exceeds 4 GiB.
    U64(Vec<usize>),
}

impl Default for Ends {
    fn default() -> Self {
        Self::U32(Vec::new())
    }
}

#[derive(Clone, Default, Debug)]
pub struct Text {
    buf: String,
    ends: Ends,
}

impl Text {
    pub fn push(&mut self, s: &str) {
        self.buf.push_str(s);
        let end = self.buf.len();
        match &mut self.ends {
            Ends::U32(v) if end <= u32::MAX as usize => v.push(end as u32),
            Ends::U32(v) => {
                let mut wide: Vec<usize> = v.iter().map(|&x| x as usize).collect();
                wide.push(end);
                self.ends = Ends::U64(wide);
            }
            Ends::U64(v) => v.push(end),
        }
    }
    #[inline]
    pub fn get(&self, i: usize) -> &str {
        match &self.ends {
            Ends::U32(v) => {
                let a = if i == 0 { 0 } else { v[i - 1] as usize };
                &self.buf[a..v[i] as usize]
            }
            Ends::U64(v) => {
                let a = if i == 0 { 0 } else { v[i - 1] };
                &self.buf[a..v[i]]
            }
        }
    }
    /// The bytes of a value, for comparing. UTF-8 sorts like its letters do.
    #[inline]
    pub fn bytes_at(&self, i: usize) -> &[u8] {
        let (a, z) = match &self.ends {
            Ends::U32(v) => (if i == 0 { 0 } else { v[i - 1] as usize }, v[i] as usize),
            Ends::U64(v) => (if i == 0 { 0 } else { v[i - 1] }, v[i]),
        };
        &self.buf.as_bytes()[a..z]
    }
    /// The text of rows that follow each other, without anything in between.
    pub fn slice(&self, rows: std::ops::Range<usize>) -> &str {
        let end = |i: usize| match &self.ends {
            _ if i == 0 => 0,
            Ends::U32(v) => v[i - 1] as usize,
            Ends::U64(v) => v[i - 1],
        };
        &self.buf[end(rows.start)..end(rows.end)]
    }
    fn reserve(&mut self, n: usize) {
        self.buf.reserve(n.saturating_mul(8));
        match &mut self.ends {
            Ends::U32(v) => v.reserve(n),
            Ends::U64(v) => v.reserve(n),
        }
    }
    fn append(&mut self, o: Text) {
        let base = self.buf.len();
        self.buf.push_str(&o.buf);
        let need_wide = self.buf.len() > u32::MAX as usize;
        if need_wide && let Ends::U32(v) = &self.ends {
            self.ends = Ends::U64(v.iter().map(|&x| x as usize).collect());
        }
        match (&mut self.ends, o.ends) {
            (Ends::U32(a), Ends::U32(b)) => {
                let base = base as u32;
                a.extend(b.iter().map(|&e| e + base));
            }
            (Ends::U32(a), Ends::U64(b)) => {
                a.extend(b.iter().map(|&e| (e + base) as u32));
            }
            (Ends::U64(a), Ends::U32(b)) => {
                a.extend(b.iter().map(|&e| e as usize + base));
            }
            (Ends::U64(a), Ends::U64(b)) => {
                a.extend(b.iter().map(|&e| e + base));
            }
        }
    }
    fn bytes(&self) -> usize {
        self.buf.len()
            + match &self.ends {
                Ends::U32(v) => v.len() * 4,
                Ends::U64(v) => v.len() * 8,
            }
    }
}

/// Compact null bitset: allocates zero bytes until the first null is pushed,
/// and 1 bit per row thereafter (8x smaller than `Vec<bool>`).
#[derive(Clone, Default, Debug)]
struct Nulls {
    len: usize,
    bits: Option<Vec<u64>>,
}

impl Nulls {
    #[inline]
    fn is_null(&self, i: usize) -> bool {
        match &self.bits {
            None => false,
            Some(b) => (b[i >> 6] >> (i & 63)) & 1 != 0,
        }
    }
    #[inline]
    fn has_nulls(&self) -> bool {
        self.bits.is_some()
    }
    #[inline]
    fn push(&mut self, null: bool) {
        let idx = self.len;
        self.len += 1;
        if null {
            let bits = self.bits.get_or_insert_with(|| vec![0u64; self.len.div_ceil(64)]);
            let word = idx >> 6;
            if word >= bits.len() {
                bits.resize(word + 1, 0);
            }
            bits[word] |= 1u64 << (idx & 63);
        } else if let Some(bits) = &mut self.bits {
            let word = idx >> 6;
            if word >= bits.len() {
                bits.push(0);
            }
        }
    }
    fn reserve(&mut self, n: usize) {
        if let Some(bits) = &mut self.bits {
            bits.reserve(n.div_ceil(64));
        }
    }
    fn append(&mut self, o: Nulls) {
        if o.len == 0 {
            return;
        }
        let start = self.len;
        let new_len = start + o.len;
        match (&mut self.bits, o.bits) {
            (None, None) => {}
            (Some(a), None) => {
                a.resize(new_len.div_ceil(64), 0);
            }
            (a_opt, Some(b)) => {
                let a = a_opt.get_or_insert_with(|| vec![0u64; start.div_ceil(64)]);
                a.resize(new_len.div_ceil(64), 0);
                let bit_off = start & 63;
                let word_off = start >> 6;
                if bit_off == 0 {
                    for (k, &w) in b.iter().enumerate() {
                        a[word_off + k] = w;
                    }
                } else {
                    let inv = 64 - bit_off;
                    for (k, &w) in b.iter().enumerate() {
                        a[word_off + k] |= w << bit_off;
                        let hi = w >> inv;
                        if hi != 0 && word_off + k + 1 < a.len() {
                            a[word_off + k + 1] |= hi;
                        }
                    }
                }
            }
        }
        self.len = new_len;
    }
    fn bytes(&self) -> usize {
        self.bits.as_ref().map_or(0, |b| b.len() * 8)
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
    nulls: Nulls,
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
        Self { data, nulls: Nulls::default() }
    }

    #[inline]
    pub fn is_null(&self, i: usize) -> bool {
        self.nulls.is_null(i)
    }

    #[inline]
    pub fn has_nulls(&self) -> bool {
        self.nulls.has_nulls()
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

    pub fn push_bool(&mut self, b: bool) {
        match &mut self.data {
            Data::Bool(v) => {
                v.push(b);
                self.nulls.push(false);
            }
            _ => self.push_api(if b { "true" } else { "false" }),
        }
    }

    /// One bit for each row, set for a null, unless there are none.
    pub fn null_words(&self) -> Option<&[u64]> {
        self.nulls.bits.as_deref()
    }

    /// Adds many whole numbers or times. `nulls` has a bit set for each null.
    pub fn extend_int(&mut self, new: &[i64], nulls: Option<Vec<u64>>) {
        match &mut self.data {
            Data::Int(v) | Data::Ts(v) => {
                v.extend_from_slice(new);
                self.nulls.append(Nulls { len: new.len(), bits: nulls });
            }
            _ => self.extend_each(new.len(), nulls, |c, i| c.push_int(new[i])),
        }
    }

    pub fn extend_float(&mut self, new: &[f64], nulls: Option<Vec<u64>>) {
        match &mut self.data {
            Data::Float(v) => {
                v.extend_from_slice(new);
                self.nulls.append(Nulls { len: new.len(), bits: nulls });
            }
            _ => self.extend_each(new.len(), nulls, |c, i| c.push_float(new[i])),
        }
    }

    /// Adds many texts that follow each other in `new` and stop at `ends`.
    pub fn extend_text(&mut self, new: &str, ends: impl ExactSizeIterator<Item = usize>, nulls: Option<Vec<u64>>) {
        let len = ends.len();
        match &mut self.data {
            Data::Text(t) if t.buf.len() + new.len() <= u32::MAX as usize && matches!(t.ends, Ends::U32(_)) => {
                let base = t.buf.len();
                t.buf.push_str(new);
                if let Ends::U32(v) = &mut t.ends {
                    v.extend(ends.map(|e| (base + e) as u32));
                }
                self.nulls.append(Nulls { len, bits: nulls });
            }
            _ => {
                let ends: Vec<usize> = ends.collect();
                self.extend_each(len, nulls, |c, i| c.push_str(&new[if i == 0 { 0 } else { ends[i - 1] }..ends[i]]));
            }
        }
    }

    /// For a column that keeps its values in another form.
    fn extend_each(&mut self, n: usize, nulls: Option<Vec<u64>>, push: impl Fn(&mut Self, usize)) {
        for i in 0..n {
            if nulls.as_ref().is_some_and(|w| w[i / 64] >> (i % 64) & 1 == 1) { self.push_null() } else { push(self, i) }
        }
    }

    /// Copies one cell from a column of the same type.
    pub fn push_from(&mut self, src: &Col, i: usize) {
        if src.is_null(i) {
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

    /// Room for this many more rows, with `bytes` of text in them.
    pub fn reserve_exact(&mut self, rows: usize, bytes: usize) {
        match &mut self.data {
            Data::Int(v) | Data::Ts(v) => v.reserve_exact(rows),
            Data::Float(v) => v.reserve_exact(rows),
            Data::Bool(v) => v.reserve_exact(rows),
            Data::Text(t) => {
                t.buf.reserve_exact(bytes);
                match &mut t.ends {
                    Ends::U32(v) => v.reserve_exact(rows),
                    Ends::U64(v) => v.reserve_exact(rows),
                }
            }
        }
    }

    /// One column from parts that follow each other, without spare room.
    pub(super) fn concat(parts: Vec<Col>) -> Col {
        let (mut rows, mut bytes) = (0, 0);
        for c in parts.iter().skip(1) {
            rows += c.nulls.len;
            if let Data::Text(t) = &c.data {
                bytes += t.buf.len();
            }
        }
        let mut parts = parts.into_iter();
        let mut all = parts.next().expect("a column has at least one part");
        all.reserve_exact(rows, bytes);
        parts.for_each(|c| all.append(c));
        all
    }

    fn append(&mut self, o: Col) {
        match (&mut self.data, o.data) {
            (Data::Int(a), Data::Int(b)) | (Data::Ts(a), Data::Ts(b)) => a.extend(b),
            (Data::Float(a), Data::Float(b)) => a.extend(b),
            (Data::Bool(a), Data::Bool(b)) => a.extend(b),
            (Data::Text(a), Data::Text(b)) => a.append(b),
            _ => unreachable!("pages of one result share a schema"),
        }
        self.nulls.append(o.nulls);
    }

    /// Writes the display form. Nulls write nothing; check `is_null` first.
    pub fn write(&self, i: usize, out: &mut String) {
        use std::fmt::Write;
        if self.is_null(i) {
            return;
        }
        match &self.data {
            Data::Int(v) => _ = write!(out, "{}", v[i]),
            Data::Float(v) => _ = write!(out, "{}", v[i]),
            Data::Bool(v) => out.push_str(if v[i] { "true" } else { "false" }),
            Data::Ts(v) => write_ts(v[i], out),
            Data::Text(t) => out.push_str(t.get(i)),
        }
    }

    #[inline]
    pub fn str(&self, i: usize) -> Option<&str> {
        match &self.data {
            Data::Text(t) if !self.is_null(i) => Some(t.get(i)),
            _ => None,
        }
    }

    /// False when no value of this type can contain `lower`, which is lowercase.
    pub fn may_contain(&self, lower: &str) -> bool {
        let letters = match &self.data {
            Data::Int(_) => "-0123456789",
            Data::Float(_) => "-.0123456789infa",
            Data::Bool(_) => "truefals",
            Data::Ts(_) => "+-: .0123456789",
            Data::Text(_) => return true,
        };
        lower.chars().all(|c| letters.contains(c))
    }

    /// Numeric view used by aggregates. Text parses, so NUMERIC works too.
    #[inline]
    pub fn num(&self, i: usize) -> Option<f64> {
        if self.is_null(i) {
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
    #[inline]
    pub fn cmp(&self, a: usize, b: usize, numeric_text: bool) -> Ordering {
        match (self.is_null(a), self.is_null(b)) {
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
                Data::Text(t) => t.reserve(n),
            }
        }
    }

    /// Rough size in memory.
    pub fn bytes(&self) -> usize {
        self.cols
            .iter()
            .map(|c| {
                c.nulls.bytes()
                    + match &c.data {
                        Data::Text(t) => t.bytes(),
                        Data::Bool(v) => v.len(),
                        Data::Int(v) | Data::Ts(v) => v.len() * 8,
                        Data::Float(v) => v.len() * 8,
                    }
            })
            .sum()
    }

    pub fn append(&mut self, o: Frame) {
        for (a, b) in self.cols.iter_mut().zip(o.cols) {
            a.append(b);
        }
        self.len += o.len;
    }

    /// One frame from parts that follow each other and share their fields.
    pub fn concat(parts: Vec<Frame>) -> Frame {
        let len = parts.iter().map(|f| f.len).sum();
        let mut fields = vec![];
        let mut cols: Vec<Vec<Col>> = vec![];
        for f in parts {
            if cols.is_empty() {
                (fields, cols) = (f.fields, f.cols.into_iter().map(|c| vec![c]).collect());
            } else {
                cols.iter_mut().zip(f.cols).for_each(|(v, c)| v.push(c));
            }
        }
        Frame { fields, cols: super::par_map(cols, Col::concat), len }
    }

    pub fn text(&self, col: usize, row: usize) -> String {
        let mut s = String::new();
        self.cols[col].write(row, &mut s);
        s
    }

    /// A number with a unit, as people read it.
    pub fn with_unit(&self, col: usize, row: usize) -> Option<String> {
        match self.fields[col].unit {
            // Text would be read as a number for nothing.
            crate::bq::types::Unit::Plain => None,
            unit => self.cols[col].num(row).and_then(|n| unit.write(n)),
        }
    }

    /// True when the column holds numbers stored as text (NUMERIC family). A list
    /// of numbers is none.
    pub fn numeric_text(&self, col: usize) -> bool {
        self.fields[col].ty.numeric() && !self.fields[col].repeated && matches!(self.cols[col].data, Data::Text(_))
    }

    /// The first `n` rows.
    pub fn head(self, n: u64) -> Frame {
        if self.len as u64 <= n {
            return self;
        }
        self.take(&(0..self.cols.len()).collect::<Vec<_>>(), &(0..n as u32).collect::<Vec<_>>())
    }

    /// A new frame with the chosen rows and columns, for exports.
    pub fn take(&self, cols: &[usize], rows: &[u32]) -> Frame {
        let one = |c: usize| {
            let mut f = Frame::new(vec![self.fields[c].clone()]);
            f.reserve(rows.len());
            let mut d = f.cols.remove(0);
            rows.iter().for_each(|&r| d.push_from(&self.cols[c], r as usize));
            d
        };
        let fields = cols.iter().map(|&c| self.fields[c].clone()).collect();
        let many = super::threads(rows.len().saturating_mul(cols.len())) > 1;
        let cols = if many { super::par_map(cols.to_vec(), one) } else { cols.iter().map(|&c| one(c)).collect() };
        Frame { fields, cols, len: rows.len() }
    }
}

/// `2024-01-31 09:30:00[.ffffff]`, always UTC.
pub fn write_ts(us: i64, out: &mut String) {
    write_moment(us, ' ', out);
}

/// Year, month and day of a day counted from 1970, for the years 0 to 9999.
/// From "chrono-Compatible Low-Level Date Algorithms" by Howard Hinnant.
fn civil(day: i64) -> Option<(u32, u32, u32)> {
    if !(-719_528..=2_932_896).contains(&day) {
        return None;
    }
    // Counted from March 1st of the year 0, so that leap days come last.
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    Some((y as u32, m as u32, (doy - (153 * mp + 2) / 5 + 1) as u32))
}

/// The number that these digits stand for.
fn number(b: &[u8]) -> Option<i64> {
    b.iter().try_fold(0, |n, d| d.is_ascii_digit().then(|| n * 10 + i64::from(d - b'0')))
}

/// Days since 1970 of a date like `2024-01-31`.
pub fn day_of(s: &str) -> Option<i64> {
    let quick = || {
        let b: &[u8; 10] = s.as_bytes().try_into().ok()?;
        let (y, m, d) = (number(&b[..4])?, number(&b[5..7])?, number(&b[8..])?);
        let days = days(y, m, d).filter(|_| b[4] == b'-' && b[7] == b'-')?;
        // The 31st of June would be another day.
        (civil(days) == Some((y as u32, m as u32, d as u32))).then_some(days)
    };
    quick().or_else(|| Some((s.parse::<chrono::NaiveDate>().ok()? - chrono::NaiveDate::default()).num_days()))
}

/// The opposite of `civil`.
fn days(y: i64, m: i64, d: i64) -> Option<i64> {
    let y = y - i64::from(m <= 2);
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    ((1..=12).contains(&m) && d > 0).then_some(era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468)
}

/// Microseconds since 1970 of a time like `2024-01-31T09:30:00.5`, UTC.
pub fn moment_of(s: &str) -> Option<i64> {
    let quick = || {
        let b = s.as_bytes();
        let t = b.get(10..19).filter(|t| matches!(t[0], b'T' | b' ') && t[3] == b':' && t[6] == b':')?;
        let (h, m, sec) = (number(&t[1..3])?, number(&t[4..6])?, number(&t[7..])?);
        let frac = match b.get(19) {
            None => 0,
            Some(b'.') if (21..=26).contains(&b.len()) => number(&b[20..])? * 10i64.pow(26 - b.len() as u32),
            _ => return None,
        };
        let day = day_of(s.get(..10)?).filter(|_| h < 24 && m < 60 && sec < 60)?;
        Some((day * 86_400 + h * 3600 + m * 60 + sec) * 1_000_000 + frac)
    };
    quick().or_else(|| Some(s.parse::<chrono::NaiveDateTime>().ok()?.and_utc().timestamp_micros()))
}

/// Appends `n` with exactly `w` digits, at most ten.
fn digits(mut n: u32, w: usize, out: &mut String) {
    let mut b = [b'0'; 10];
    for d in b[..w].iter_mut().rev() {
        *d = b'0' + (n % 10) as u8;
        n /= 10;
    }
    out.push_str(std::str::from_utf8(&b[..w]).expect("digits are ASCII"));
}

/// `2024-01-31`, from days since 1970.
pub fn write_day(day: i64, out: &mut String) {
    use std::fmt::Write;
    let Some((y, m, d)) = civil(day) else {
        let far = chrono::Duration::try_days(day).and_then(|d| chrono::NaiveDate::default().checked_add_signed(d));
        _ = match far {
            Some(x) => write!(out, "{x}"),
            None => write!(out, "{day}"),
        };
        return;
    };
    for (n, w, before) in [(y, 4, ""), (m, 2, "-"), (d, 2, "-")] {
        out.push_str(before);
        digits(n, w, out);
    }
}

/// A day and a time with `sep` between them, from microseconds since 1970, UTC.
/// With a `T` it is a DATETIME, and part of a second has six digits, as BigQuery has it.
/// Large results are full of these, and `chrono` takes five times as long.
pub fn write_moment(us: i64, sep: char, out: &mut String) {
    use std::fmt::Write;
    let day = us.div_euclid(86_400_000_000);
    if civil(day).is_none() {
        let frac = if us % 1_000_000 == 0 { "" } else if sep == 'T' { "%.6f" } else { "%.f" };
        _ = match chrono::DateTime::from_timestamp_micros(us) {
            Some(t) => write!(out, "{}", t.format(&format!("%Y-%m-%d{sep}%H:%M:%S{frac}"))),
            None => write!(out, "{us}"),
        };
        return;
    }
    write_day(day, out);
    out.push(sep);
    let rest = us.rem_euclid(86_400_000_000);
    let (s, frac) = ((rest / 1_000_000) as u32, (rest % 1_000_000) as u32);
    for (n, before) in [(s / 3600, ""), (s / 60 % 60, ":"), (s % 60, ":")] {
        out.push_str(before);
        digits(n, 2, out);
    }
    if frac > 0 {
        out.push('.');
        if frac % 1000 == 0 && sep != 'T' { digits(frac / 1000, 3, out) } else { digits(frac, 6, out) }
    }
}

/// `2024-01-31 09:30:00[.ffffff]`, always UTC.
pub fn fmt_ts(us: i64) -> String {
    let mut s = String::with_capacity(26);
    write_ts(us, &mut s);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moments_read_like_chrono_writes_them() {
        let mut seed = 0xdead_beef_cafe_f00du64;
        let mut cases = vec![0, -1, 1, 999, 1000, -86_400_000_000, -62_167_219_200_000_000, -62_167_219_200_000_001, 253_402_300_799_999_999, 253_402_300_800_000_000, i64::MIN, i64::MAX, 951_782_400_000_000, 4_107_542_399_000_000];
        for i in 0..200_000u32 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let us = seed as i64 >> (i % 40);
            cases.push(match i % 3 { 0 => us, 1 => us / 1000 * 1000, _ => us / 1_000_000 * 1_000_000 });
        }
        for us in cases {
            let t = chrono::DateTime::from_timestamp_micros(us);
            for sep in [' ', 'T'] {
                let want = match t {
                    Some(t) if us % 1_000_000 == 0 => t.format(&format!("%Y-%m-%d{sep}%H:%M:%S")).to_string(),
                    Some(t) if sep == 'T' => t.format("%Y-%m-%dT%H:%M:%S%.6f").to_string(),
                    Some(t) => t.format("%Y-%m-%d %H:%M:%S%.f").to_string(),
                    None => us.to_string(),
                };
                let mut got = String::new();
                write_moment(us, sep, &mut got);
                assert_eq!(got, want, "{us}");
            }
        }
        for day in (-800_000..3_000_000).step_by(7).chain([-719_528, -719_529, 2_932_896, 2_932_897]) {
            let mut got = String::new();
            write_day(day, &mut got);
            assert_eq!(got, (chrono::NaiveDate::default() + chrono::Duration::days(day)).to_string());
        }
    }

    #[test]
    fn days_and_moments_are_read_like_chrono_reads_them() {
        let old_day = |s: &str| s.parse::<chrono::NaiveDate>().ok().map(|d| (d - chrono::NaiveDate::default()).num_days());
        let old = |s: &str| s.parse::<chrono::NaiveDateTime>().ok().map(|d| d.and_utc().timestamp_micros());
        for day in (-719_528..2_932_896).step_by(11) {
            let mut s = String::new();
            write_day(day, &mut s);
            assert_eq!((day_of(&s), old_day(&s)), (Some(day), Some(day)), "{s}");
        }
        for s in ["2024-02-30", "2023-02-29", "2024-13-01", "2024-00-10", "2024-01-00", "2024-1-5", "24-01-05", "+12024-01-05", "-0001-01-05", "2024/01/05", "", "2024-01-3é", " 2024-01-05"] {
            assert_eq!(day_of(s), old_day(s), "{s}");
            let s = format!("{s}T01:02:03");
            assert_eq!(moment_of(&s), old(&s), "{s}");
        }
        for t in ["T00:00:00", " 09:30:00", "T23:59:59.5", "T23:59:59.123456", "T23:59:59.1234567", "T23:59:60", "T24:00:00", "T12:60:00", "T1:02:03", "T01:02", "T01:02:03.", "T01:02:03Z", "t01:02:03", "", "T01:02:03.00é"] {
            let s = format!("2024-02-29{t}");
            // With a space the old way finds nothing, though it is a time as well.
            assert_eq!(moment_of(&s), old(&s.replace(' ', "T")), "{s}");
        }
    }

    #[test]
    fn null_bitset_appends_across_word_boundaries() {
        let mut a = Col::new(Ty::Int, false);
        for i in 0..70 {
            if i % 7 == 0 { a.push_null() } else { a.push_int(i) }
        }
        let mut b = Col::new(Ty::Int, false);
        for i in 0..130 {
            if i % 5 == 0 { b.push_null() } else { b.push_int(i) }
        }
        a.append(b);
        for i in 0..70 {
            assert_eq!(a.is_null(i), i % 7 == 0, "a[{i}]");
        }
        for i in 0..130 {
            assert_eq!(a.is_null(70 + i), i % 5 == 0, "b[{i}]");
        }
        // Non-null column allocates zero bitset memory.
        let mut c = Col::new(Ty::Int, false);
        for i in 0..1000 {
            c.push_int(i);
        }
        assert!(!c.has_nulls());
        assert_eq!(c.nulls.bytes(), 0);
    }
}
