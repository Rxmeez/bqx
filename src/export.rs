//! Writing frames to CSV, Parquet and JSON Lines, and reading local files back.
use crate::bq::Client;
use crate::bq::decode::write_json_float;
use crate::bq::types::{Field, TableRef, Ty};
use crate::grid::frame::{Col, Data, Frame, day_of, moment_of, write_day, write_moment, write_ts};
use crate::grid::par_map;
use anyhow::{Context, Result, bail};
use arrow_array as aa;
use arrow_array::cast::AsArray;
use arrow_buffer::{BooleanBuffer, NullBuffer, OffsetBuffer};
use arrow_schema::{DataType, Field as AField, Schema, TimeUnit};
use parquet::arrow::ArrowWriter;
use parquet::arrow::arrow_writer::{ArrowColumnWriter, ArrowRowGroupWriterFactory, compute_leaves};
use parquet::file::writer::SerializedFileWriter;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    Parquet,
    Jsonl,
}

impl Format {
    pub const ALL: [Self; 3] = [Self::Csv, Self::Parquet, Self::Jsonl];
    pub fn ext(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Parquet => "parquet",
            Self::Jsonl => "jsonl",
        }
    }
}

enum Sink {
    /// CSV, or JSON lines when the flag is set.
    Text(BufWriter<File>, bool),
    Parquet(Box<Parquet>),
}

/// Appends frames one page at a time, so memory stays flat for huge results.
pub struct Writer {
    sink: Sink,
    json_keys: Vec<String>,
}

impl Writer {
    pub fn create(path: &Path, format: Format, fields: &[Field]) -> Result<Self> {
        if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d)?;
        }
        let file = File::create(path).with_context(|| format!("Cannot write {}", path.display()))?;
        let mut json_keys = Vec::new();
        let sink = match format {
            Format::Csv => {
                let mut head = String::new();
                csv_line(fields.iter().map(|f| f.name.as_str()), &mut head);
                let mut out = BufWriter::with_capacity(64 * 1024, file);
                out.write_all(head.as_bytes())?;
                Sink::Text(out, false)
            }
            Format::Jsonl => {
                json_keys = precompute_json_keys(fields);
                Sink::Text(BufWriter::with_capacity(64 * 1024, file), true)
            }
            Format::Parquet => {
                let fields: Vec<_> = fields.iter().map(|f| AField::new(&f.name, arrow_type(f), true)).collect();
                Sink::Parquet(Box::new(Parquet::new(file, Arc::new(Schema::new(fields)))?))
            }
        };
        Ok(Self { sink, json_keys })
    }

    /// Creates a Parquet writer directly from an Arrow schema (for zero-copy Storage API exports).
    pub fn create_parquet_arrow(path: &Path, schema: Arc<Schema>) -> Result<Self> {
        if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d)?;
        }
        let file = File::create(path).with_context(|| format!("Cannot write {}", path.display()))?;
        Ok(Self { sink: Sink::Parquet(Box::new(Parquet::new(file, schema)?)), json_keys: vec![] })
    }

    /// Writes an Arrow `RecordBatch` straight to Parquet without converting through `Frame`.
    pub fn write_arrow_batch(&mut self, batch: &aa::RecordBatch) -> Result<()> {
        match &mut self.sink {
            Sink::Parquet(w) => w.write(batch.num_rows(), usize::MAX, |i, rows| batch.column(i).slice(rows.start, rows.len())),
            _ => bail!("write_arrow_batch is only supported for Parquet writers"),
        }
    }

    pub fn write(&mut self, f: &Frame) -> Result<()> {
        match &mut self.sink {
            Sink::Text(w, true) => write_blocks(w, f, |r| json_lines(f, r, &self.json_keys)),
            Sink::Text(w, false) => write_blocks(w, f, |r| csv_lines(f, r)),
            Sink::Parquet(w) => {
                // The text of one column in one piece stays below 2 GB.
                let step = (f.len as u64 * (1 << 30) / (f.bytes() as u64).max(1)).max(1) as usize;
                w.write(f.len, step, |i, rows| arrow_array(f, i, rows))
            }
        }
    }

    pub fn finish(self) -> Result<()> {
        match self.sink {
            Sink::Text(mut w, _) => w.flush()?,
            Sink::Parquet(w) => w.close()?,
        }
        Ok(())
    }
}

/// Writes a stored table or answer to a file with the Storage Read API; the
/// file is written on a thread of its own while the next rows arrive. `progress`
/// hears how many rows are in it. After an error nobody holds the file any more,
/// so another way can start it again. `ordered` rows come in one stream.
#[allow(clippy::too_many_arguments)]
pub async fn stream(bq: &Client, billing: &str, table: &TableRef, limit: Option<u64>, ordered: bool, path: &Path, format: Format, fields: &[Field], progress: impl Fn(u64) + Send + 'static) -> Result<u64> {
    enum Part {
        Arrow(Arc<Schema>, aa::RecordBatch),
        Rows(Frame),
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    let (to, columns) = (path.to_path_buf(), fields.to_vec());
    let writing = tokio::task::spawn_blocking(move || {
        let (mut out, mut n) = (None, 0);
        for part in rx {
            let w = match (&mut out, &part) {
                (Some(w), _) => w,
                // Parquet takes the columns the way they come.
                (none, Part::Arrow(schema, _)) => none.insert(Writer::create_parquet_arrow(&to, schema.clone())?),
                (none, _) => none.insert(Writer::create(&to, format, &columns)?),
            };
            n += match part {
                Part::Arrow(_, b) => w.write_arrow_batch(&b).map(|()| b.num_rows())?,
                Part::Rows(f) => w.write(&f).map(|()| f.len)?,
            } as u64;
            progress(n);
        }
        match out {
            Some(w) => w.finish()?,
            None => Writer::create(&to, format, &columns)?.finish()?,
        }
        anyhow::Ok(n)
    });
    let send = |p| tx.send(p).map_err(|_| anyhow::anyhow!("The file cannot be written"));
    let read = match format {
        Format::Parquet => bq.read_table_storage_batches(billing, table, limit, ordered, |s, b| send(Part::Arrow(s, b))).await,
        _ => bq.read_table_storage(billing, table, fields, limit, ordered, |f| send(Part::Rows(f))).await,
    };
    drop(tx);
    // Its own error says more than that of the stream it stopped.
    let n = writing.await??;
    read.map(|_| n)
}

/// A Parquet file whose columns are written side by side.
struct Parquet {
    file: SerializedFileWriter<File>,
    groups: ArrowRowGroupWriterFactory,
    schema: Arc<Schema>,
    /// The writers of the group at work, a struct has several, and its rows.
    open: Vec<Vec<ArrowColumnWriter>>,
    rows: usize,
    group: usize,
    /// Rows that go into one group at most.
    most: usize,
}

impl Parquet {
    fn new(file: File, schema: Arc<Schema>) -> Result<Self> {
        let props = parquet::file::properties::WriterProperties::builder().set_compression(parquet::basic::Compression::SNAPPY).build();
        let (file, groups) = ArrowWriter::try_new(file, schema.clone(), Some(props))?.into_serialized_writer()?;
        Ok(Self { file, groups, schema, open: vec![], rows: 0, group: 0, most: 1 << 20 })
    }

    /// Adds `n` rows, at most `step` at a time. `col` makes a part of a column.
    fn write(&mut self, n: usize, step: usize, col: impl Fn(usize, Range<usize>) -> aa::ArrayRef + Sync) -> Result<()> {
        let mut at = 0;
        while at < n {
            if self.open.is_empty() {
                self.open = self.schema.fields().iter().map(|_| vec![]).collect();
                for (i, w) in self.groups.create_column_writers(self.group)?.into_iter().enumerate() {
                    self.open[self.file.schema_descr().get_column_root_idx(i)].push(w);
                }
            }
            let rows = at..n.min(at.saturating_add(step)).min(at + self.most - self.rows);
            let one = |(i, mut writers): (usize, Vec<ArrowColumnWriter>)| {
                let leaves = compute_leaves(self.schema.field(i), &col(i, rows.clone()))?;
                writers.iter_mut().zip(&leaves).try_for_each(|(w, l)| w.write(l))?;
                anyhow::Ok(writers)
            };
            let work: Vec<_> = std::mem::take(&mut self.open).into_iter().enumerate().collect();
            // A few rows are written sooner than threads are started.
            let few = rows.len() * work.len() < 20_000;
            let done = if few { work.into_iter().map(one).collect() } else { par_map(work, one) };
            self.open = done.into_iter().collect::<Result<_>>()?;
            self.rows += rows.len();
            at = rows.end;
            if self.rows == self.most {
                self.end_group()?;
            }
        }
        Ok(())
    }

    fn end_group(&mut self) -> Result<()> {
        if self.rows > 0 {
            let columns = std::mem::take(&mut self.open).into_iter().flatten().collect();
            let mut group = self.file.next_row_group()?;
            for chunk in par_map(columns, ArrowColumnWriter::close) {
                chunk?.append_to_row_group(&mut group)?;
            }
            group.close()?;
            (self.rows, self.group) = (0, self.group + 1);
        }
        Ok(())
    }

    fn close(mut self) -> Result<()> {
        self.end_group()?;
        self.file.close()?;
        Ok(())
    }
}

/// The rows of a frame in pieces that are worth a thread each.
fn blocks(f: &Frame) -> Vec<Range<usize>> {
    let (len, rows) = (f.len, (131_072 / f.cols.len().max(1)).clamp(16, 16_384));
    (0..len).step_by(rows).map(|a| a..(a + rows).min(len)).collect()
}

/// Writes the text of each block, made on several threads. While a round of them
/// is written the next one is made, so the memory stays flat and nobody waits.
fn write_blocks(out: &mut dyn Write, f: &Frame, text: impl Fn(Range<usize>) -> Vec<u8> + Sync) -> Result<()> {
    let mut ready: Vec<Vec<u8>> = vec![];
    for round in blocks(f).chunks(crate::grid::cores() * 2) {
        let make = || par_map(round.to_vec(), &text);
        let (wrote, next) = if ready.is_empty() {
            (Ok(()), make())
        } else {
            std::thread::scope(|s| {
                let next = s.spawn(make);
                (ready.iter().try_for_each(|t| out.write_all(t)), next.join().expect("writing text does not panic"))
            })
        };
        wrote?;
        ready = next;
    }
    ready.iter().try_for_each(|t| out.write_all(t))?;
    Ok(())
}

/// Streams all rows of `f` as CSV (without header) directly into `out`.
pub fn write_csv_rows(out: &mut dyn Write, f: &Frame) -> Result<()> {
    write_blocks(out, f, |r| csv_lines(f, r))
}

/// Streams all rows of `f` as JSON Lines directly into `out`.
pub fn write_jsonl_rows(out: &mut dyn Write, f: &Frame) -> Result<()> {
    let keys = precompute_json_keys(&f.fields);
    write_blocks(out, f, |r| json_lines(f, r, &keys))
}

fn csv_lines(f: &Frame, rows: Range<usize>) -> Vec<u8> {
    let mut out = String::with_capacity(rows.len() * f.cols.len() * 12);
    for r in rows {
        let start = out.len();
        for (i, c) in f.cols.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            match (&c.data, c.is_null(r)) {
                (_, true) => {}
                (Data::Text(t), _) => csv_text(t.get(r), &mut out),
                (Data::Int(v), _) => push_i64(v[r], &mut out),
                // Nothing in numbers and times needs quotes.
                _ => c.write(r, &mut out),
            }
        }
        end_csv_line(start, &mut out);
    }
    out.into_bytes()
}

fn csv_line<'a>(cells: impl Iterator<Item = &'a str>, out: &mut String) {
    let start = out.len();
    for (i, s) in cells.enumerate() {
        if i > 0 {
            out.push(',');
        }
        csv_text(s, out);
    }
    end_csv_line(start, out);
}

/// A line with nothing in it would be skipped by whoever reads the file.
fn end_csv_line(start: usize, out: &mut String) {
    out.push_str(if out.len() == start { "\"\"\n" } else { "\n" });
}

fn csv_text(s: &str, out: &mut String) {
    let quote = s.bytes().fold(false, |q, b| q | matches!(b, b'"' | b',' | b'\n' | b'\r'));
    if !quote {
        return out.push_str(s);
    }
    out.push('"');
    for (i, part) in s.split('"').enumerate() {
        out.push_str(if i > 0 { "\"\"" } else { "" });
        out.push_str(part);
    }
    out.push('"');
}

fn json_lines(f: &Frame, rows: Range<usize>, keys: &[String]) -> Vec<u8> {
    let mut out = String::with_capacity(rows.len() * f.cols.len() * 16);
    for r in rows {
        write_json_row_keys(f, r, keys, &mut out);
        out.push('\n');
    }
    out.into_bytes()
}

/// Appends `s` as a JSON-quoted string into `out` without intermediate allocations.
pub fn push_json_str(s: &str, out: &mut String) {
    use std::fmt::Write;
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            0x08 => "\\b",
            0x0c => "\\f",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x00..=0x1f => {
                if start < i {
                    out.push_str(&s[start..i]);
                }
                let _ = write!(out, "\\u{b:04x}");
                start = i + 1;
                continue;
            }
            _ => continue,
        };
        if start < i {
            out.push_str(&s[start..i]);
        }
        out.push_str(esc);
        start = i + 1;
    }
    if start < s.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

fn precompute_json_keys(fields: &[Field]) -> Vec<String> {
    fields
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let mut s = String::with_capacity(f.name.len() + 4);
            if i > 0 {
                s.push(',');
            }
            push_json_str(&f.name, &mut s);
            s.push(':');
            s
        })
        .collect()
}

#[inline]
fn push_i64(n: i64, out: &mut String) {
    let mut buf = [0u8; 20];
    let neg = n < 0;
    let mut u = n.unsigned_abs();
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (u % 10) as u8;
        u /= 10;
        if u == 0 {
            break;
        }
    }
    if neg {
        out.push('-');
    }
    if let Ok(s) = std::str::from_utf8(&buf[i..]) {
        out.push_str(s);
    }
}

/// Formats one row as a JSON object using pre-escaped column keys.
fn write_json_row_keys(f: &Frame, r: usize, keys: &[String], out: &mut String) {
    use std::fmt::Write;
    out.push('{');
    for (idx, (field, c)) in f.fields.iter().zip(&f.cols).enumerate() {
        if let Some(k) = keys.get(idx) {
            out.push_str(k);
        } else {
            if idx > 0 {
                out.push(',');
            }
            push_json_str(&field.name, out);
            out.push(':');
        }
        if c.is_null(r) {
            out.push_str("null");
            continue;
        }
        match &c.data {
            Data::Int(v) => push_i64(v[r], out),
            Data::Float(v) => {
                if v[r].is_finite() {
                    _ = write!(out, "{}", v[r]);
                } else {
                    out.push_str("null");
                }
            }
            Data::Bool(v) => out.push_str(if v[r] { "true" } else { "false" }),
            Data::Text(t) if field.repeated || matches!(field.ty, Ty::Record | Ty::Json) => {
                let raw = t.get(r);
                if serde_json::from_str::<serde::de::IgnoredAny>(raw).is_ok() {
                    out.push_str(raw);
                } else {
                    push_json_str(raw, out);
                }
            }
            Data::Text(t) => push_json_str(t.get(r), out),
            Data::Ts(v) => {
                out.push('"');
                write_ts(v[r], out);
                out.push('"');
            }
        }
    }
    out.push('}');
}

/// Formats one row as a JSON object directly into `out` with zero per-cell heap allocations.
/// Integers beyond 2^53 stay exact: they are written as JSON integers.
pub fn write_json_row(f: &Frame, r: usize, out: &mut String) {
    write_json_row_keys(f, r, &[], out);
}

fn arrow_type(f: &Field) -> DataType {
    match f.ty {
        // Structs, also in arrays, are stored as JSON text.
        Ty::Record | Ty::Json if f.repeated => DataType::Utf8,
        _ if f.repeated => DataType::List(Arc::new(AField::new_list_field(list_item(f.ty), true))),
        Ty::Int => DataType::Int64,
        Ty::Float => DataType::Float64,
        Ty::Bool => DataType::Boolean,
        Ty::Timestamp => DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
        Ty::Datetime => DataType::Timestamp(TimeUnit::Microsecond, None),
        Ty::Date => DataType::Date32,
        Ty::Time => DataType::Time64(TimeUnit::Microsecond),
        Ty::Numeric => DataType::Decimal128(38, 9),
        Ty::Bytes => DataType::Binary,
        _ => DataType::Utf8,
    }
}

fn list_item(ty: Ty) -> DataType {
    match ty {
        Ty::Int => DataType::Int64,
        Ty::Float => DataType::Float64,
        Ty::Bool => DataType::Boolean,
        _ => DataType::Utf8,
    }
}

/// An array column, kept in the frame as JSON text, as a list per row.
fn list_array<'a>(ty: Ty, rows: impl Iterator<Item = Option<&'a str>>) -> aa::ArrayRef {
    use aa::builder::{BooleanBuilder, Float64Builder, Int64Builder, ListBuilder, StringBuilder};
    use serde_json::Value;
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    let rows = rows.map(|r| r.and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok()));
    macro_rules! build {
        ($b:expr, $get:expr) => {{
            let mut b = ListBuilder::new($b);
            for r in rows {
                let some = r.is_some();
                r.into_iter().flatten().for_each(|v| b.values().append_option(if v.is_null() { None } else { $get(&v) }));
                b.append(some);
            }
            Arc::new(b.finish())
        }};
    }
    match ty {
        Ty::Int => build!(Int64Builder::new(), |v: &Value| text(v).parse::<i64>().ok()),
        Ty::Float => build!(Float64Builder::new(), |v: &Value| text(v).parse::<f64>().ok()),
        Ty::Bool => build!(BooleanBuilder::new(), |v: &Value| text(v).parse::<bool>().ok()),
        _ => build!(StringBuilder::new(), |v: &Value| Some(text(v))),
    }
}

/// Which of these rows have a value; `None` if all do.
fn valid(c: &Col, rows: Range<usize>) -> Option<NullBuffer> {
    let words = &c.null_words()?[rows.start / 64..rows.end.div_ceil(64)];
    let bits = arrow_buffer::Buffer::from_vec(words.iter().map(|w| !w).collect::<Vec<u64>>());
    Some(NullBuffer::new(BooleanBuffer::new(bits, rows.start % 64, rows.len()))).filter(|n| n.null_count() > 0)
}

fn strings(c: &Col, t: &crate::grid::frame::Text, rows: Range<usize>) -> aa::StringArray {
    let mut ends = Vec::with_capacity(rows.len() + 1);
    ends.push(0);
    let mut end = 0;
    rows.clone().for_each(|r| {
        end += t.bytes_at(r).len() as i32;
        ends.push(end);
    });
    aa::StringArray::new(OffsetBuffer::new(ends.into()), t.slice(rows.clone()).as_bytes().to_vec().into(), valid(c, rows))
}

fn arrow_array(f: &Frame, i: usize, rows: Range<usize>) -> aa::ArrayRef {
    let (c, field) = (&f.cols[i], &f.fields[i]);
    let n = rows.len();
    let nulls = || valid(c, rows.clone());
    match &c.data {
        Data::Int(v) => Arc::new(aa::Int64Array::new(v[rows.clone()].to_vec().into(), nulls())),
        Data::Float(v) => Arc::new(aa::Float64Array::new(v[rows.clone()].to_vec().into(), nulls())),
        Data::Bool(v) => Arc::new(aa::BooleanArray::new(v[rows.clone()].iter().copied().collect(), nulls())),
        Data::Ts(v) => Arc::new(aa::TimestampMicrosecondArray::new(v[rows.clone()].to_vec().into(), nulls()).with_timezone("UTC")),
        Data::Text(t) => {
            let texts = rows.clone().map(|r| c.str(r));
            if field.repeated && !matches!(field.ty, Ty::Record | Ty::Json) {
                return list_array(field.ty, texts);
            }
            if field.repeated {
                return Arc::new(strings(c, t, rows));
            }
            match field.ty {
                Ty::Date => Arc::new(texts.map(|s| s.and_then(day_of).map(|d| d as i32)).collect::<aa::Date32Array>()),
                Ty::Datetime => Arc::new(texts.map(|s| s.and_then(moment_of)).collect::<aa::TimestampMicrosecondArray>()),
                Ty::Time => {
                    use chrono::Timelike;
                    let p = |s: &str| {
                        let t = s.parse::<chrono::NaiveTime>().ok()?;
                        Some(i64::from(t.num_seconds_from_midnight()) * 1_000_000 + i64::from(t.nanosecond() / 1000))
                    };
                    Arc::new(texts.map(|s| s.and_then(p)).collect::<aa::Time64MicrosecondArray>())
                }
                Ty::Numeric => {
                    let a: aa::Decimal128Array = texts.map(|s| s.and_then(decimal9)).collect();
                    Arc::new(a.with_precision_and_scale(38, 9).expect("fixed NUMERIC scale"))
                }
                Ty::Bytes => {
                    use base64::Engine;
                    let mut b = aa::builder::BinaryBuilder::with_capacity(n, n * 16);
                    let mut dec = Vec::new();
                    for s in texts {
                        dec.clear();
                        match s.and_then(|v| base64::engine::general_purpose::STANDARD.decode_vec(v, &mut dec).ok()) {
                            Some(()) => b.append_value(&dec),
                            None => b.append_null(),
                        }
                    }
                    Arc::new(b.finish())
                }
                _ => Arc::new(strings(c, t, rows)),
            }
        }
    }
}

/// Parses NUMERIC text exactly into an integer scaled by 10^9.
fn decimal9(s: &str) -> Option<i128> {
    let (neg, s) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    let (a, b) = s.split_once('.').unwrap_or((s, ""));
    // The first nine digits after the point, as if there were always nine.
    let mut frac = 0;
    for i in 0..9 {
        let d = b.as_bytes().get(i).copied().unwrap_or(b'0');
        frac = frac * 10 + i128::from(d.is_ascii_digit().then(|| d - b'0')?);
    }
    let v = a.parse::<i128>().ok()?.checked_mul(1_000_000_000)? + frac;
    Some(if neg { -v } else { v })
}

#[cfg(test)]
pub fn write_file(path: &Path, format: Format, f: &Frame) -> Result<()> {
    let mut w = Writer::create(path, format, &f.fields)?;
    w.write(f)?;
    w.finish()
}

/// The size of a file that `read_file` can read, by its name.
pub fn readable(path: &Path) -> Result<u64> {
    let ext = extension(path);
    if !matches!(ext.as_str(), "csv" | "tsv" | "txt" | "parquet") {
        bail!("Cannot open .{ext} files. Use .csv, .tsv or .parquet");
    }
    let file = File::open(path).with_context(|| format!("Cannot open {}", path.display()))?;
    Ok(file.metadata()?.len())
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase()
}

/// Opens a local CSV, TSV or Parquet file for `bqx file.parquet`.
pub fn read_file(path: &Path) -> Result<Frame> {
    readable(path)?;
    match extension(path).as_str() {
        "tsv" => read_csv(path, b'\t'),
        "parquet" => read_parquet(path),
        _ => read_csv(path, b','),
    }
}

/// What a CSV column holds. A column is the widest kind among its values.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Empty,
    Int,
    Float,
    Str,
}

impl Kind {
    /// Codes like 007, phone numbers like +49 and ids too long for a number
    /// are texts: as numbers they would lose a part of themselves.
    fn plain(s: &str) -> bool {
        let n = s.strip_prefix('-').unwrap_or(s);
        let long = n.len() > 18 && n.bytes().all(|b| b.is_ascii_digit()) && s.parse::<i64>().is_err();
        !s.starts_with('+') && !long && (n.len() < 2 || !n.starts_with('0') || n.starts_with("0."))
    }

    /// The kind that holds this value as well.
    fn with(self, s: &str) -> Self {
        let of = match s {
            _ if self == Self::Str || s.is_empty() => return self,
            _ if !Self::plain(s) => Self::Str,
            _ if s.parse::<i64>().is_ok() => Self::Int,
            _ if s.parse::<f64>().is_ok() => Self::Float,
            _ => Self::Str,
        };
        self.max(of)
    }

    /// Adds a value that is not empty, or says that it does not fit.
    fn add(self, s: &str, c: &mut Col) -> bool {
        match self {
            Self::Str => c.push_str(s),
            Self::Int => match s.parse().ok().filter(|_| Self::plain(s)) {
                Some(n) => c.push_int(n),
                None => return false,
            },
            Self::Float => match s.parse().ok().filter(|_| Self::plain(s)) {
                Some(n) => c.push_float(n),
                None => return false,
            },
            Self::Empty => return false,
        }
        true
    }

    fn ty(self) -> Ty {
        match self {
            Self::Int => Ty::Int,
            Self::Float => Ty::Float,
            _ => Ty::String,
        }
    }
}

fn read_csv(path: &Path, delim: u8) -> Result<Frame> {
    let data = std::fs::read(path).with_context(|| format!("Cannot open {}", path.display()))?;
    let cuts = csv_cuts(&data, (data.len() >> 20).clamp(1, crate::grid::cores()));
    // A stray quote inside a value can put a cut in the middle of a row. That is
    // noticed, and then the file is read in one piece; so is one with a mistake
    // in it, to name the right line.
    let parts = parse_csv(&data, delim, &cuts, 500).or_else(|e| if cuts.len() > 1 { parse_csv(&data, delim, &[0], 500) } else { Err(e) })?;
    // The text of the file is not needed while the parts are joined.
    drop(data);
    Ok(Frame::concat(parts))
}

/// Where to cut a CSV file into about `n` pieces: after line breaks that are
/// not inside quotes, if every quote opens or closes a value.
fn csv_cuts(data: &[u8], n: usize) -> Vec<usize> {
    let mut cuts = vec![0];
    if n > 1 {
        let step = data.len().div_ceil(n);
        let quotes = par_map(data.chunks(step).collect(), |c: &[u8]| c.iter().filter(|b| **b == b'"').count());
        let mut inside = false;
        for (i, q) in quotes.iter().enumerate() {
            inside ^= q % 2 == 1;
            let (from, mut open) = (data.len().min((i + 1) * step), inside);
            let line = data[from..].iter().position(|b| {
                open ^= *b == b'"';
                *b == b'\n' && !open
            });
            if let Some(at) = line.map(|k| from + k + 1).filter(|at| *at < data.len() && cuts.last() < Some(at)) {
                cuts.push(at);
            }
        }
    }
    cuts
}

/// Reads the pieces on several threads. The first `look` rows tell the types, so that
/// one look at each value is enough. Only a value that does not fit makes all
/// pieces be read again, with the types that the first round has found.
fn parse_csv(data: &[u8], delim: u8, cuts: &[usize], look: usize) -> Result<Vec<Frame>> {
    let mut rd = csv::ReaderBuilder::new().delimiter(delim).flexible(true).from_reader(data);
    let head = rd.headers()?.clone();
    let from = rd.position().byte();
    // Kinds and bytes of the columns, in as many rows.
    let (mut kinds, mut bytes, mut rows) = (vec![Kind::Empty; head.len()], vec![0; head.len()], 0);
    let mut r = csv::StringRecord::new();
    while rows < look && rd.read_record(&mut r).unwrap_or(false) {
        rows += 1;
        for ((k, n), s) in kinds.iter_mut().zip(&mut bytes).zip(&r) {
            *n += s.len();
            *k = k.with(s);
        }
    }
    let seen = (rd.position().byte() - from).max(1) as usize;
    let ends = cuts[1..].iter().copied().chain([data.len()]);
    let parts: Vec<(usize, usize)> = cuts.iter().copied().zip(ends).collect();
    loop {
        let fields = head.iter().zip(&kinds).map(|(h, k)| Field::new(h, k.ty())).collect();
        let empty = Frame::new(fields);
        let read = par_map(parts.clone(), |(a, z)| {
            let (mut f, mut found) = (empty.clone(), kinds.clone());
            // A little more than expected costs nothing, moving everything does.
            let expect = |n: usize| (n as u64 * (z - a) as u64 / seen as u64) as usize * 21 / 20 + 16;
            f.cols.iter_mut().zip(&bytes).for_each(|(c, n)| c.reserve_exact(expect(rows), expect(*n)));
            f.len = csv_rows(data, delim, a, z, |r| {
                for (i, c) in f.cols.iter_mut().enumerate() {
                    let s = r.get(i).unwrap_or("");
                    if s.is_empty() {
                        c.push_null();
                    } else if !kinds[i].add(s, c) {
                        found[i] = found[i].with(s);
                        c.push_null();
                    }
                }
            })?;
            anyhow::Ok((found, f))
        });
        let read = read.into_iter().collect::<Result<Vec<_>>>()?;
        let mut all = kinds.clone();
        read.iter().for_each(|(found, _)| all.iter_mut().zip(found).for_each(|(k, x)| *k = (*k).max(*x)));
        if all == kinds {
            return Ok(read.into_iter().map(|x| x.1).collect());
        }
        kinds = all;
    }
}

/// Hands over the rows from `a` to `z` and counts them. Fails when no row ends
/// at `z`.
fn csv_rows(data: &[u8], delim: u8, a: usize, z: usize, mut row: impl FnMut(&csv::StringRecord)) -> Result<usize> {
    // The reader would skip a byte order mark here, where it is part of a value.
    anyhow::ensure!(a == 0 || !data[a..].starts_with(b"\xef\xbb\xbf"), "a piece starts with a byte order mark");
    let mut rd = csv::ReaderBuilder::new().delimiter(delim).flexible(true).has_headers(a == 0).buffer_capacity(1 << 16).from_reader(&data[a..]);
    if a == 0 {
        rd.headers()?;
    }
    let (mut r, mut n) = (csv::StringRecord::new(), 0);
    loop {
        let at = a + rd.position().byte() as usize;
        anyhow::ensure!(at <= z, "a row crosses a cut");
        // Only the rest of a line break, or empty lines.
        if data[at..z].iter().all(|b| matches!(b, b'\r' | b'\n')) || !rd.read_record(&mut r)? {
            return Ok(n);
        }
        row(&r);
        n += 1;
    }
}

/// Reads the columns side by side, however the rows are grouped in the file.
fn read_parquet(path: &Path) -> Result<Frame> {
    use parquet::arrow::ProjectionMask;
    use parquet::arrow::arrow_reader::{ArrowReaderMetadata, ParquetRecordBatchReaderBuilder};
    let open = || File::open(path).with_context(|| format!("Cannot open {}", path.display()));
    let meta = ArrowReaderMetadata::load(&open()?, Default::default())?;
    let mut f = frame_from_arrow_schema(meta.schema());
    f.len = meta.metadata().file_metadata().num_rows() as usize;
    let cols = par_map((0..f.fields.len()).collect(), |i| {
        let mut one = Frame::new(vec![f.fields[i].clone()]);
        let b = ParquetRecordBatchReaderBuilder::new_with_metadata(open()?, meta.clone());
        let only = ProjectionMask::roots(b.parquet_schema(), [i]);
        for batch in b.with_projection(only).with_batch_size(8192).build()? {
            append_arrow_batch(&mut one, &batch?);
        }
        anyhow::ensure!(one.len == f.len, "Column {} has {} of {} rows", f.fields[i].name, one.len, f.len);
        Ok(one.cols.remove(0))
    });
    f.cols = cols.into_iter().collect::<Result<_>>()?;
    Ok(f)
}

/// Converts an Arrow schema into an empty `Frame` with matching BigQuery types.
pub fn frame_from_arrow_schema(schema: &Schema) -> Frame {
    Frame::new(schema.fields().iter().map(|f| field_from_arrow(f)).collect())
}

fn field_from_arrow(af: &AField) -> Field {
    let (ty, repeated) = bq_type_from_arrow(af.data_type());
    let mut dt = af.data_type();
    while let DataType::List(f) | DataType::LargeList(f) | DataType::FixedSizeList(f, _) = dt {
        dt = f.data_type();
    }
    let fields = if let DataType::Struct(sub) = dt { sub.iter().map(|f| field_from_arrow(f)).collect() } else { vec![] };
    Field { repeated, required: !af.is_nullable(), fields, ..Field::new(af.name(), ty) }
}

fn bq_type_from_arrow(dt: &DataType) -> (Ty, bool) {
    match dt {
        DataType::List(f) | DataType::LargeList(f) | DataType::FixedSizeList(f, _) => (bq_type_from_arrow(f.data_type()).0, true),
        DataType::Int8 | DataType::Int16 | DataType::Int32 | DataType::Int64 | DataType::UInt8 | DataType::UInt16 | DataType::UInt32 | DataType::UInt64 => (Ty::Int, false),
        DataType::Float16 | DataType::Float32 | DataType::Float64 => (Ty::Float, false),
        DataType::Boolean => (Ty::Bool, false),
        DataType::Timestamp(_, Some(_)) => (Ty::Timestamp, false),
        DataType::Timestamp(_, None) => (Ty::Datetime, false),
        DataType::Date32 | DataType::Date64 => (Ty::Date, false),
        DataType::Time32(_) | DataType::Time64(_) => (Ty::Time, false),
        DataType::Decimal128(_, _) | DataType::Decimal256(_, _) => (Ty::Numeric, false),
        DataType::Binary | DataType::LargeBinary | DataType::FixedSizeBinary(_) => (Ty::Bytes, false),
        DataType::Struct(_) => (Ty::Record, false),
        DataType::Interval(_) => (Ty::Interval, false),
        _ => (Ty::String, false),
    }
}

/// Appends one Arrow `RecordBatch` directly into columnar `Frame` storage.
pub fn append_arrow_batch(f: &mut Frame, batch: &aa::RecordBatch) {
    use aa::Array;
    let n = batch.num_rows();
    if n == 0 {
        return;
    }
    f.reserve(n);
    for (ci, col_arr) in batch.columns().iter().enumerate() {
        if ci >= f.cols.len() {
            break;
        }
        let (dest, field) = (&mut f.cols[ci], &f.fields[ci]);
        let a = col_arr.as_ref();
        match a.data_type() {
            DataType::Int64 => dest.extend_int(a.as_any().downcast_ref::<aa::Int64Array>().unwrap().values(), null_bits(a)),
            DataType::Int32 => push_prim::<aa::types::Int32Type, _>(a, dest, |c, v| c.push_int(i64::from(v))),
            DataType::Int16 => push_prim::<aa::types::Int16Type, _>(a, dest, |c, v| c.push_int(i64::from(v))),
            DataType::Int8 => push_prim::<aa::types::Int8Type, _>(a, dest, |c, v| c.push_int(i64::from(v))),
            DataType::UInt64 => push_prim::<aa::types::UInt64Type, _>(a, dest, |c, v| c.push_int(v as i64)),
            DataType::UInt32 => push_prim::<aa::types::UInt32Type, _>(a, dest, |c, v| c.push_int(i64::from(v))),
            DataType::UInt16 => push_prim::<aa::types::UInt16Type, _>(a, dest, |c, v| c.push_int(i64::from(v))),
            DataType::UInt8 => push_prim::<aa::types::UInt8Type, _>(a, dest, |c, v| c.push_int(i64::from(v))),
            DataType::Float64 => dest.extend_float(a.as_any().downcast_ref::<aa::Float64Array>().unwrap().values(), null_bits(a)),
            DataType::Timestamp(TimeUnit::Microsecond, Some(_)) => dest.extend_int(a.as_any().downcast_ref::<aa::TimestampMicrosecondArray>().unwrap().values(), null_bits(a)),
            DataType::Float32 => push_prim::<aa::types::Float32Type, _>(a, dest, |c, v| c.push_float(f64::from(v))),
            DataType::Boolean => {
                let b = a.as_any().downcast_ref::<aa::BooleanArray>().unwrap();
                for r in 0..n {
                    if b.is_null(r) { dest.push_null() } else { dest.push_bool(b.value(r)) }
                }
            }
            DataType::Timestamp(TimeUnit::Second, Some(_)) => push_prim::<aa::types::TimestampSecondType, _>(a, dest, |c, v| c.push_int(v * 1_000_000)),
            DataType::Timestamp(TimeUnit::Millisecond, Some(_)) => push_prim::<aa::types::TimestampMillisecondType, _>(a, dest, |c, v| c.push_int(v * 1_000)),
            DataType::Timestamp(TimeUnit::Nanosecond, Some(_)) => push_prim::<aa::types::TimestampNanosecondType, _>(a, dest, |c, v| c.push_int(v / 1_000)),
            DataType::Timestamp(unit, None) => {
                let mut buf = String::new();
                let mut push_dt = |c: &mut Col, us: i64| {
                    buf.clear();
                    write_moment(us, 'T', &mut buf);
                    c.push_str(&buf);
                };
                match unit {
                    TimeUnit::Second => push_prim::<aa::types::TimestampSecondType, _>(a, dest, |c, v| push_dt(c, v * 1_000_000)),
                    TimeUnit::Millisecond => push_prim::<aa::types::TimestampMillisecondType, _>(a, dest, |c, v| push_dt(c, v * 1_000)),
                    TimeUnit::Microsecond => push_prim::<aa::types::TimestampMicrosecondType, _>(a, dest, push_dt),
                    TimeUnit::Nanosecond => push_prim::<aa::types::TimestampNanosecondType, _>(a, dest, |c, v| push_dt(c, v / 1_000)),
                }
            }
            DataType::Date32 => {
                let mut buf = String::new();
                push_prim::<aa::types::Date32Type, _>(a, dest, |c, v| {
                    buf.clear();
                    write_day(i64::from(v), &mut buf);
                    c.push_str(&buf);
                });
            }
            DataType::Date64 => {
                let epoch = chrono::NaiveDate::default();
                push_prim::<aa::types::Date64Type, _>(a, dest, |c, v| c.push_str(&(epoch + chrono::Duration::milliseconds(v)).to_string()));
            }
            DataType::Time64(TimeUnit::Microsecond) => {
                let mut buf = String::new();
                push_prim::<aa::types::Time64MicrosecondType, _>(a, dest, |c, v| {
                    buf.clear();
                    write_time(v, &mut buf);
                    c.push_str(&buf);
                });
            }
            DataType::Decimal128(_, scale) => {
                let mut buf = String::new();
                push_prim::<aa::types::Decimal128Type, _>(a, dest, |c, v| {
                    buf.clear();
                    write_decimal(v, *scale, &mut buf);
                    c.push_str(&buf);
                });
            }
            DataType::Decimal256(_, scale) => {
                let scale = *scale;
                push_prim::<aa::types::Decimal256Type, _>(a, dest, |c, v| c.push_str(&fmt_decimal256(v, scale)));
            }
            DataType::Binary => {
                use base64::Engine;
                let b = a.as_any().downcast_ref::<aa::BinaryArray>().unwrap();
                for r in 0..n {
                    if b.is_null(r) { dest.push_null() } else { dest.push_str(&base64::engine::general_purpose::STANDARD.encode(b.value(r))) }
                }
            }
            DataType::LargeBinary => {
                use base64::Engine;
                let b = a.as_any().downcast_ref::<aa::LargeBinaryArray>().unwrap();
                for r in 0..n {
                    if b.is_null(r) { dest.push_null() } else { dest.push_str(&base64::engine::general_purpose::STANDARD.encode(b.value(r))) }
                }
            }
            DataType::Utf8 => {
                let s = a.as_any().downcast_ref::<aa::StringArray>().unwrap();
                let ends = s.value_offsets();
                let text = &s.value_data()[ends[0] as usize..ends[n] as usize];
                let text = std::str::from_utf8(text).expect("Arrow strings are UTF-8");
                dest.extend_text(text, ends[1..].iter().map(|e| (e - ends[0]) as usize), null_bits(a));
            }
            DataType::LargeUtf8 => {
                let s = a.as_any().downcast_ref::<aa::LargeStringArray>().unwrap();
                for r in 0..n {
                    if s.is_null(r) { dest.push_null() } else { dest.push_str(s.value(r)) }
                }
            }
            _ => {
                let mut buf = String::new();
                for r in 0..n {
                    if a.is_null(r) {
                        dest.push_null();
                        continue;
                    }
                    buf.clear();
                    if field.repeated || !write_plain(a, Some(field), r, &mut buf) {
                        write_arrow_json(a, Some(field), r, &mut buf);
                    }
                    dest.push_str(&buf);
                }
            }
        }
    }
    f.len += n;
}

/// One bit for each row, set for a null; `None` if there are none.
fn null_bits(a: &dyn aa::Array) -> Option<Vec<u64>> {
    let nulls = a.nulls().filter(|n| n.null_count() > 0)?;
    let mut bits: Vec<u64> = nulls.inner().bit_chunks().iter_padded().map(|w| !w).collect();
    bits.truncate(nulls.len().div_ceil(64));
    if let Some(last) = bits.last_mut().filter(|_| nulls.len() % 64 > 0) {
        *last &= (1 << (nulls.len() % 64)) - 1;
    }
    Some(bits)
}

fn push_prim<T, F>(a: &dyn aa::Array, dest: &mut Col, mut f: F)
where
    T: aa::ArrowPrimitiveType,
    F: FnMut(&mut Col, T::Native),
{
    use aa::Array;
    let arr = a.as_any().downcast_ref::<aa::PrimitiveArray<T>>().unwrap();
    for r in 0..arr.len() {
        if arr.is_null(r) {
            dest.push_null();
        } else {
            f(dest, arr.value(r));
        }
    }
}

fn write_decimal(v: i128, scale: i8, out: &mut String) {
    use std::fmt::Write;
    if scale <= 0 {
        _ = write!(out, "{v}");
        return;
    }
    let pow = 10u128.pow(scale as u32);
    let (whole, frac) = (v.unsigned_abs() / pow, v.unsigned_abs() % pow);
    _ = write!(out, "{}{whole}", if v < 0 { "-" } else { "" });
    if frac > 0 {
        _ = write!(out, ".{frac:0>width$}", width = scale as usize);
        out.truncate(out.trim_end_matches('0').len());
    }
}

fn fmt_decimal256(v: impl std::fmt::Display, scale: i8) -> String {
    let raw = v.to_string();
    if scale <= 0 {
        return raw;
    }
    let scale = scale as usize;
    let (sign, digits) = match raw.strip_prefix('-') {
        Some(d) => ("-", d),
        None => ("", raw.as_str()),
    };
    let (whole, frac) = if digits.len() <= scale {
        let padded = format!("{digits:0>scale$}");
        ("0".to_string(), padded)
    } else {
        let split = digits.len() - scale;
        (digits[..split].to_string(), digits[split..].to_string())
    };
    let f = frac.trim_end_matches('0');
    if f.is_empty() { format!("{sign}{whole}") } else { format!("{sign}{whole}.{f}") }
}

/// `09:30:00[.ffffff]`: the time of a moment on the first day of 1970.
fn write_time(us: i64, out: &mut String) {
    let at = out.len();
    write_moment(us, 'T', out);
    out.drain(at..at + 11);
}

/// `[-]years-months days [-]hours:minutes:seconds[.fff[fff]]`
fn write_interval(v: aa::types::IntervalMonthDayNano, out: &mut String) {
    use std::fmt::Write;
    let sign = |minus| if minus { "-" } else { "" };
    let (m, us) = (v.months.unsigned_abs(), (v.nanoseconds / 1000).unsigned_abs());
    let (s, frac) = (us / 1_000_000, us % 1_000_000);
    _ = write!(out, "{}{}-{} {} {}{}:{}:{}", sign(v.months < 0), m / 12, m % 12, v.days, sign(v.nanoseconds < 0), s / 3600, s / 60 % 60, s % 60);
    _ = match frac {
        0 => Ok(()),
        _ if frac % 1000 == 0 => write!(out, ".{:03}", frac / 1000),
        _ => write!(out, ".{frac:06}"),
    };
}

/// Days, times, intervals and ranges the way the pages of BigQuery have them, so
/// that rows are the same whichever way they came. `false` for any other type.
fn write_plain(a: &dyn aa::Array, field: Option<&Field>, r: usize, out: &mut String) -> bool {
    use aa::types::*;
    match a.data_type() {
        DataType::Date32 => write_day(i64::from(a.as_primitive::<Date32Type>().value(r)), out),
        DataType::Date64 => write_day(a.as_primitive::<Date64Type>().value(r).div_euclid(86_400_000), out),
        DataType::Timestamp(unit, zone) => {
            let us = match unit {
                TimeUnit::Second => a.as_primitive::<TimestampSecondType>().value(r) * 1_000_000,
                TimeUnit::Millisecond => a.as_primitive::<TimestampMillisecondType>().value(r) * 1000,
                TimeUnit::Microsecond => a.as_primitive::<TimestampMicrosecondType>().value(r),
                TimeUnit::Nanosecond => a.as_primitive::<TimestampNanosecondType>().value(r) / 1000,
            };
            write_moment(us, if zone.is_some() { ' ' } else { 'T' }, out);
        }
        DataType::Time64(TimeUnit::Microsecond) => write_time(a.as_primitive::<Time64MicrosecondType>().value(r), out),
        DataType::Interval(arrow_schema::IntervalUnit::MonthDayNano) => write_interval(a.as_primitive::<IntervalMonthDayNanoType>().value(r), out),
        DataType::Struct(ends) if ends.len() == 2 && field.is_some_and(|f| f.ty == Ty::Range) => {
            for (i, before) in ["[", ", "].into_iter().enumerate() {
                out.push_str(before);
                let end = a.as_struct().column(i);
                if end.is_null(r) || !write_plain(end, None, r, out) {
                    out.push_str("UNBOUNDED");
                }
            }
            out.push(')');
        }
        _ => return false,
    }
    true
}

/// A value as JSON, arrays and structs with all that is in them. `field` tells
/// what Arrow does not: which texts are JSON and which structs are ranges.
fn write_arrow_json(a: &dyn aa::Array, field: Option<&Field>, r: usize, out: &mut String) {
    use aa::Array;
    use aa::types::*;
    use base64::Engine;
    use std::fmt::Write;
    if a.is_null(r) {
        return out.push_str("null");
    }
    let list = |l: aa::ArrayRef, out: &mut String| {
        out.push('[');
        for i in 0..l.len() {
            out.push_str(if i > 0 { "," } else { "" });
            write_arrow_json(&l, field, i, out);
        }
        out.push(']');
    };
    let quoted = |bytes: &[u8], out: &mut String| {
        out.push('"');
        base64::engine::general_purpose::STANDARD.encode_string(bytes, out);
        out.push('"');
    };
    macro_rules! number {
        ($t:ty) => {
            _ = write!(out, "{}", a.as_primitive::<$t>().value(r))
        };
    }
    let at = out.len();
    out.push('"');
    if write_plain(a, field, r, out) {
        return out.push('"');
    }
    out.truncate(at);
    let json = field.is_some_and(|f| f.ty == Ty::Json);
    match a.data_type() {
        DataType::List(_) => list(a.as_list::<i32>().value(r), out),
        DataType::LargeList(_) => list(a.as_list::<i64>().value(r), out),
        DataType::Struct(names) => {
            for (i, (name, col)) in names.iter().zip(a.as_struct().columns()).enumerate() {
                out.push(if i > 0 { ',' } else { '{' });
                push_json_str(name.name(), out);
                out.push(':');
                write_arrow_json(col, field.and_then(|f| f.fields.get(i)), r, out);
            }
            out.push_str(if names.is_empty() { "{}" } else { "}" });
        }
        DataType::Map(_, _) => {
            let m = a.as_map().value(r);
            out.push('{');
            for i in 0..m.len() {
                out.push_str(if i > 0 { "," } else { "" });
                let mut key = String::new();
                write_arrow_json(m.column(0), None, i, &mut key);
                push_json_str(&key, out);
                out.push(':');
                write_arrow_json(m.column(1), None, i, out);
            }
            out.push('}');
        }
        DataType::Int8 => number!(Int8Type),
        DataType::Int16 => number!(Int16Type),
        DataType::Int32 => number!(Int32Type),
        DataType::Int64 => number!(Int64Type),
        DataType::UInt8 => number!(UInt8Type),
        DataType::UInt16 => number!(UInt16Type),
        DataType::UInt32 => number!(UInt32Type),
        DataType::UInt64 => number!(UInt64Type),
        DataType::Float32 => write_json_float(f64::from(a.as_primitive::<Float32Type>().value(r)), out),
        DataType::Float64 => write_json_float(a.as_primitive::<Float64Type>().value(r), out),
        DataType::Boolean => out.push_str(if a.as_boolean().value(r) { "true" } else { "false" }),
        DataType::Utf8 if json => out.push_str(a.as_string::<i32>().value(r)),
        DataType::Utf8 => push_json_str(a.as_string::<i32>().value(r), out),
        DataType::LargeUtf8 => push_json_str(a.as_string::<i64>().value(r), out),
        DataType::Decimal128(_, scale) => {
            out.push('"');
            write_decimal(a.as_primitive::<Decimal128Type>().value(r), *scale, out);
            out.push('"');
        }
        DataType::Decimal256(_, scale) => _ = write!(out, "\"{}\"", fmt_decimal256(a.as_primitive::<Decimal256Type>().value(r), *scale)),
        DataType::Binary => quoted(a.as_binary::<i32>().value(r), out),
        DataType::LargeBinary => quoted(a.as_binary::<i64>().value(r), out),
        other => push_json_str(&format!("<{other:?}>"), out),
    }
}

/// Selection as text for the clipboard.
pub fn to_text(f: &Frame, style: &str) -> String {
    if f.cols.is_empty() {
        return String::new();
    }
    let names: Vec<_> = f.fields.iter().map(|x| x.name.clone()).collect();
    let nc = names.len();
    // Every row on its own line, written by several threads when there are many.
    let lines = |row: &(dyn Fn(usize, &mut String) + Sync)| {
        let text = par_map(blocks(f), |rows| {
            let mut out = String::with_capacity(rows.len() * nc * 8);
            rows.for_each(|r| row(r, &mut out));
            out
        });
        text.concat()
    };
    // Cells with a text for each character the format cannot hold.
    let cells = |r: usize, between: &str, swap: &[(char, &str)], out: &mut String| {
        for (i, c) in f.cols.iter().enumerate() {
            if i > 0 {
                out.push_str(between);
            }
            match c.str(r) {
                Some(s) if s.contains(|ch| swap.iter().any(|x| x.0 == ch)) => s.chars().for_each(|ch| match swap.iter().find(|x| x.0 == ch) {
                    Some(x) => out.push_str(x.1),
                    None => out.push(ch),
                }),
                Some(s) => out.push_str(s),
                None => c.write(r, out),
            }
        }
    };
    match style {
        "json" => {
            let keys = precompute_json_keys(&f.fields);
            let rows = lines(&|r, out| {
                out.push_str(if r > 0 { ",\n  " } else { "" });
                write_json_row_keys(f, r, &keys, out);
            });
            format!("[\n  {rows}\n]")
        }
        "csv" => {
            let mut out = String::new();
            csv_line(names.iter().map(String::as_str), &mut out);
            let mut out = out.into_bytes();
            par_map(blocks(f), |rows| csv_lines(f, rows)).into_iter().for_each(|t| out.extend(t));
            String::from_utf8(out).unwrap_or_default()
        }
        "unnest" => {
            let bq_lit = |c: usize, r: usize| -> String {
                if f.cols[c].is_null(r) {
                    return format!("CAST(NULL AS {})", f.fields[c].ty.sql());
                }
                let raw = f.text(c, r);
                match f.fields[c].ty {
                    Ty::Int | Ty::Float | Ty::Bool => raw,
                    Ty::Numeric => format!("NUMERIC '{raw}'"),
                    Ty::BigNumeric => format!("BIGNUMERIC '{raw}'"),
                    Ty::Date => format!("DATE '{raw}'"),
                    Ty::Datetime => format!("DATETIME '{raw}'"),
                    Ty::Timestamp => format!("TIMESTAMP '{raw}'"),
                    Ty::Time => format!("TIME '{raw}'"),
                    _ => {
                        let mut q = String::with_capacity(raw.len() + 2);
                        q.push('\'');
                        for ch in raw.chars() {
                            match ch {
                                '\\' => q.push_str("\\\\"),
                                '\'' => q.push_str("\\'"),
                                '\n' => q.push_str("\\n"),
                                _ => q.push(ch),
                            }
                        }
                        q.push('\'');
                        q
                    }
                }
            };
            let cap = f.len.min(200);
            let mut structs = Vec::with_capacity(cap);
            for r in 0..cap {
                let cols: Vec<String> = (0..nc)
                    .map(|c| {
                        let lit = bq_lit(c, r);
                        if r == 0 {
                            let n = &f.fields[c].name;
                            format!("{lit} AS `{n}`")
                        } else {
                            lit
                        }
                    })
                    .collect();
                structs.push(format!("    STRUCT({})", cols.join(", ")));
            }
            format!("WITH slice AS (\n  SELECT * FROM UNNEST([\n{}\n  ])\n)\nSELECT * FROM slice\n", structs.join(",\n"))
        }
        "markdown" => {
            let head = format!("| {} |\n|{}\n", names.join(" | "), " --- |".repeat(nc));
            head + &lines(&|r, out| {
                out.push_str("| ");
                cells(r, " | ", &[('|', "\\|"), ('\n', " ")], out);
                out.push_str(" |\n");
            })
        }
        // Ready to paste after WHERE x IN.
        "in" => {
            let (c, plain) = (&f.cols[0], f.fields[0].ty.numeric());
            // Each value once, in the order of the rows.
            let rows: Vec<u32> = (0..f.len as u32).filter(|&r| !c.is_null(r as usize)).collect();
            let mut once: Vec<u32> = crate::grid::ops::counts(c, &rows).into_iter().map(|x| x.0).collect();
            once.sort_unstable();
            let texts = par_map(crate::grid::parts(once.len()), |p| {
                let (mut out, mut buf) = (String::with_capacity(p.len() * 12), String::new());
                for (i, r) in p.clone().zip(&once[p]) {
                    out.push_str(if i > 0 { ", " } else { "" });
                    if plain {
                        c.write(*r as usize, &mut out);
                        continue;
                    }
                    buf.clear();
                    c.write(*r as usize, &mut buf);
                    out.push('\'');
                    if buf.contains(['\\', '\'', '\n']) {
                        for ch in buf.chars() {
                            match ch {
                                '\\' => out.push_str("\\\\"),
                                '\'' => out.push_str("\\'"),
                                '\n' => out.push_str("\\n"),
                                _ => out.push(ch),
                            }
                        }
                    } else {
                        out.push_str(&buf);
                    }
                    out.push('\'');
                }
                out
            });
            format!("({})", texts.concat())
        }
        _ => {
            names.join("\t")
                + "\n"
                + &lines(&|r, out| {
                    cells(r, "\t", &[('\t', " "), ('\n', " ")], out);
                    out.push('\n');
                })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_that_would_lose_a_part_stay_text() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ids.csv");
        std::fs::write(&p, "id,phone,code,n\n12345678901234567890,+4915112345,-007,-7\n12345678901234567891,+4915112346,-008,8\n").unwrap();
        let f = read_file(&p).unwrap();
        let line: Vec<_> = (0..4).map(|c| f.text(c, 0)).collect();
        assert_eq!(line, ["12345678901234567890", "+4915112345", "-007", "-7"]);
        assert_eq!(f.fields.iter().map(|f| f.ty.numeric()).collect::<Vec<_>>(), [false, false, false, true]);
    }

    #[test]
    fn nothing_is_copied_of_a_frame_without_columns() {
        let mut f = Frame::new(vec![]);
        f.len = 3;
        for style in ["csv", "tsv", "json", "md", "in"] {
            assert_eq!(to_text(&f, style), "", "{style}");
        }
    }

    #[tokio::test]
    async fn a_stream_writes_every_row_and_lets_go_of_the_file() {
        let base = crate::bq::storage::tests::mock(60, 1000, std::time::Duration::ZERO).await;
        let bq = Client::with_mock(&base, vec![], u64::MAX);
        let dir = tempfile::tempdir().unwrap();
        let fields = [Field::new("id", Ty::Int), Field::new("note", Ty::String)];
        for format in Format::ALL {
            for ordered in [true, false] {
                let (path, seen) = (dir.path().join(format!("x.{}", format.ext())), Arc::new(std::sync::atomic::AtomicU64::new(0)));
                let progress = { let seen = seen.clone(); move |n| seen.store(n, std::sync::atomic::Ordering::Relaxed) };
                let n = stream(&bq, "p", &TableRef::new("p", "d", "t"), None, ordered, &path, format, &fields, progress).await.unwrap();
                assert_eq!((n, seen.load(std::sync::atomic::Ordering::Relaxed)), (60_000, 60_000));
                let mut ids: Vec<i64> = if format == Format::Jsonl {
                    let row = |l: &str| serde_json::from_str::<serde_json::Value>(l).unwrap()["id"].as_i64().unwrap();
                    std::fs::read_to_string(&path).unwrap().lines().map(row).collect()
                } else {
                    let f = read_file(&path).unwrap();
                    assert!((0..f.len).all(|r| f.text(1, r) == format!("a note about {}", f.text(0, r))));
                    (0..f.len).map(|r| f.cols[0].num(r).unwrap() as i64).collect()
                };
                assert_eq!(ids.is_sorted(), ordered);
                ids.sort_unstable();
                assert!(ids.into_iter().eq(0..60_000));
                // What came before the break is in the file, and nobody adds to it later.
                stream(&bq, "p", &TableRef::new("p", "d", "broken"), None, ordered, &path, format, &fields, |_| {}).await.unwrap_err();
                let left = std::fs::metadata(&path).unwrap().len();
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                assert_eq!(std::fs::metadata(&path).unwrap().len(), left);
            }
            // No rows at all are a file too.
            let path = dir.path().join(format!("none.{}", format.ext()));
            let empty = Client::with_mock(&crate::bq::storage::tests::mock(0, 1, std::time::Duration::ZERO).await, vec![], u64::MAX);
            assert_eq!(stream(&empty, "p", &TableRef::new("p", "d", "t"), None, true, &path, format, &fields, |_| {}).await.unwrap(), 0);
            assert!(path.exists());
        }
    }

    fn frame() -> Frame {
        let tys = [Ty::Int, Ty::Float, Ty::Bool, Ty::Timestamp, Ty::Date, Ty::Datetime, Ty::Time, Ty::Numeric, Ty::String, Ty::Bytes];
        let mut f = Frame::new(tys.iter().enumerate().map(|(i, t)| Field::new(&format!("c{i}"), *t)).collect());
        let row = ["9007199254740993", "1.5", "true", "1700000000123456", "2024-02-29", "2024-02-29T01:02:03.5", "23:59:59", "-12.000000001", "a,\"b\"\nc", "aGk="];
        for (c, v) in f.cols.iter_mut().zip(row) {
            c.push_api(v);
            c.push_null();
        }
        f.len = 2;
        f
    }

    #[test]
    fn parquet_round_trip_is_typed() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.parquet");
        write_file(&p, Format::Parquet, &frame()).unwrap();
        let g = read_file(&p).unwrap();
        assert_eq!(g.len, 2);
        assert_eq!(g.text(0, 0), "9007199254740993");
        assert_eq!(g.text(3, 0), "2023-11-14 22:13:20.123456");
        assert_eq!(g.text(4, 0), "2024-02-29");
        assert_eq!(g.text(7, 0), "-12.000000001");
        assert_eq!(g.text(8, 0), "a,\"b\"\nc");
        assert!((0..10).all(|c| g.cols[c].is_null(1)));
    }

    #[test]
    fn csv_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.csv");
        write_file(&p, Format::Csv, &frame()).unwrap();
        let g = read_file(&p).unwrap();
        assert_eq!((g.len, g.text(0, 0), g.text(8, 0)), (2, "9007199254740993".into(), "a,\"b\"\nc".into()));
        assert_eq!(g.fields[0].ty, Ty::Int);
    }

    /// The straightforward way: every row at once, one after the other.
    fn read_csv_plainly(data: &[u8]) -> Result<Vec<Vec<Option<String>>>> {
        let mut rd = csv::ReaderBuilder::new().flexible(true).from_reader(data);
        let n = rd.headers()?.len();
        rd.records().map(|r| r.map(|r| (0..n).map(|i| r.get(i).filter(|s| !s.is_empty()).map(str::to_string)).collect()).map_err(Into::into)).collect()
    }

    #[test]
    fn csv_in_pieces_equals_csv_in_one() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as usize % n
        };
        // Line breaks and quotes in values, stray quotes, short and long rows,
        // empty lines, and a byte order mark in the middle.
        let atoms = ["a", "7", "-1.5", "007", "", "\"x\"", "\"two\nlines\"", "\"say \"\"hi\"\"\n\"", "5\" pipe", "\"", "é", "\u{feff}b", "\"\"", "NaN"];
        let (mut whole, mut cut) = (0, 0);
        for round in 0..3000 {
            // Rounds without stray quotes keep their cuts; the others may not.
            let tidy = round % 2 == 0;
            let mut s = String::from("a,b,c\n");
            for _ in 0..rnd(30) {
                for i in 0..rnd(5) {
                    let mut a = atoms[rnd(atoms.len())];
                    if tidy && matches!(a, "5\" pipe" | "\"" | "\u{feff}b") {
                        a = "b";
                    }
                    s += if i > 0 { "," } else { "" };
                    s += a;
                }
                s += ["\n", "\r\n", "\n\n"][rnd(3)];
            }
            let data = s.as_bytes();
            let one = Frame::concat(parse_csv(data, b',', &[0], rnd(4)).unwrap());
            let want = read_csv_plainly(data).unwrap();
            assert_eq!(one.len, want.len(), "{s:?}");
            for (r, row) in want.iter().enumerate() {
                for (c, v) in row.iter().enumerate() {
                    // Numbers are stored as numbers.
                    let v = v.as_ref().map(|v| if one.fields[c].ty == Ty::String { v.clone() } else { v.parse::<f64>().unwrap().to_string() });
                    assert_eq!((!one.cols[c].is_null(r)).then(|| one.text(c, r)), v, "{s:?} at {r},{c}");
                }
            }
            let cuts = csv_cuts(data, 1 + rnd(6));
            match parse_csv(data, b',', &cuts, rnd(4)).map(Frame::concat) {
                Ok(f) => {
                    cut += usize::from(cuts.len() > 1);
                    assert_eq!(f.len, one.len, "{s:?} {cuts:?}");
                    for c in 0..3 {
                        assert_eq!(f.fields[c].ty, one.fields[c].ty, "{s:?}");
                        for r in 0..f.len {
                            assert_eq!((f.cols[c].is_null(r), f.text(c, r)), (one.cols[c].is_null(r), one.text(c, r)), "{s:?} {cuts:?} at {r},{c}");
                        }
                    }
                }
                Err(e) => {
                    assert!(!tidy, "{e}: {s:?} {cuts:?}");
                    whole += 1;
                }
            }
        }
        assert!(cut > 1000 && whole > 50, "both ways were taken: {cut} {whole}");
    }

    #[test]
    fn many_rows_survive_parquet_and_csv() {
        let f = crate::grid::sheet::tests::odd_frame(60_123);
        let d = tempfile::tempdir().unwrap();
        // Parts that do not start at a full word of null bits, and small groups.
        let p = d.path().join("x.parquet");
        let mut w = Writer::create(&p, Format::Parquet, &f.fields).unwrap();
        let Sink::Parquet(pq) = &mut w.sink else { panic!() };
        pq.most = 7_001;
        for rows in [0..45_677u32, 45_677..45_700, 45_700..60_123] {
            w.write(&f.take(&(0..f.cols.len()).collect::<Vec<_>>(), &rows.collect::<Vec<_>>())).unwrap();
        }
        w.finish().unwrap();
        let g = read_file(&p).unwrap();
        assert_eq!(g.len, f.len);
        for c in 0..f.cols.len() {
            for r in 0..f.len {
                let mut want = (!f.cols[c].is_null(r)).then(|| f.text(c, r));
                if f.fields[c].ty == Ty::Numeric {
                    want = want.and_then(|s| decimal9(&s)).map(|v| {
                        let mut s = String::new();
                        write_decimal(v, 9, &mut s);
                        s
                    });
                }
                assert_eq!((!g.cols[c].is_null(r)).then(|| g.text(c, r)), want, "{r},{c}");
            }
        }
        // The same text as the `csv` crate writes.
        let mut want = csv::Writer::from_writer(vec![]);
        let few = f.take(&[5], &(0..40).collect::<Vec<_>>());
        for f in [&f, &few] {
            want.write_record(f.fields.iter().map(|f| &f.name)).unwrap();
            (0..f.len).for_each(|r| want.write_record((0..f.cols.len()).map(|c| f.text(c, r))).unwrap());
            let p = d.path().join("x.csv");
            write_file(&p, Format::Csv, f).unwrap();
            assert!(std::fs::read(&p).unwrap() == std::mem::replace(&mut want, csv::Writer::from_writer(vec![])).into_inner().unwrap());
        }
        let mut odd = String::new();
        csv_line(["a\"b", "c,d", "e\nf", "g\rh", " i ", "", "é\""].into_iter(), &mut odd);
        want.write_record(["a\"b", "c,d", "e\nf", "g\rh", " i ", "", "é\""]).unwrap();
        assert_eq!(odd.as_bytes(), want.into_inner().unwrap());
    }

    #[test]
    fn a_broken_line_far_into_a_csv_is_named() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.csv");
        let mut data = b"a,b\n".to_vec();
        for i in 0..400_000 {
            data.extend(format!("{i},some text\n").bytes());
        }
        data.extend(b"1,\xff\n");
        std::fs::write(&p, &data).unwrap();
        let e = read_file(&p).unwrap_err().to_string();
        assert!(e.contains("line: 400002") || e.contains("line 400002"), "{e}");
    }

    #[test]
    fn json_and_text() {
        let f = frame();
        let mut row = String::new();
        write_json_row(&f, 0, &mut row);
        assert!(row.contains("9007199254740993") && row.contains("\"c3\":\"2023-11-14 22:13:20.123456\""), "{row}");
        let mut s = Frame::new(vec![Field::new("n", Ty::String)]);
        ["a", "o'k", "a"].iter().for_each(|v| s.cols[0].push_str(v));
        s.len = 3;
        assert_eq!(to_text(&s, "in"), r"('a', 'o\'k')");
        let csv = to_text(&s, "csv");
        assert!(csv.starts_with("n\na\no'k\na\n"), "{csv}");
        let unnest = to_text(&s, "unnest");
        assert!(unnest.contains("WITH slice AS (") && unnest.contains("STRUCT('a' AS `n`)") && unnest.contains("STRUCT('o\\'k')"), "{unnest}");
        assert_eq!(decimal9("1.5"), Some(1_500_000_000));
        assert_eq!(decimal9("-0.000000001"), Some(-1));
    }

    #[test]
    fn arrays_become_lists_in_parquet() {
        use aa::Array;
        let a = list_array(Ty::Int, [Some("[1,\"2\",null]"), None, Some("[]")].into_iter());
        let l = a.as_any().downcast_ref::<aa::ListArray>().unwrap();
        assert_eq!((l.len(), l.is_null(1), l.value(0).len(), l.value(2).len(), l.value(0).null_count()), (3, true, 3, 0, 1));
        let s = list_array(Ty::Date, [Some("[\"2026-01-31\"]")].into_iter());
        assert_eq!(s.data_type(), &DataType::List(Arc::new(AField::new_list_field(DataType::Utf8, true))));
    }

    #[test]
    fn structs_of_a_parquet_file_unfold() {
        let ts: aa::ArrayRef = Arc::new(aa::TimestampMicrosecondArray::from(vec![1_700_000_000_120_000]).with_timezone("UTC"));
        let half: aa::ArrayRef = Arc::new(aa::Float64Array::from(vec![0.5]));
        let st: aa::ArrayRef = Arc::new(aa::StructArray::try_from(vec![("ts", ts), ("half", half)]).unwrap());
        let batch = aa::RecordBatch::try_from_iter([("st", st)]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.parquet");
        let mut w = Writer::create_parquet_arrow(&path, batch.schema()).unwrap();
        w.write_arrow_batch(&batch).unwrap();
        w.finish().unwrap();
        let mut s = crate::grid::sheet::Sheet::new("t", crate::grid::sheet::Kind::Data, Arc::new(read_file(&path).unwrap()));
        assert!(s.expand_struct());
        assert_eq!((s.frame.text(1, 0), s.frame.text(2, 0)), ("2023-11-14 22:13:20.120".into(), "0.5".into()));
    }

    /// The texts are what the pages of BigQuery have for these values.
    #[test]
    fn values_of_arrow_read_like_those_of_pages() {
        use aa::Array;
        use aa::types::IntervalMonthDayNano as Iv;
        let us = |v: &[Option<i64>], zone: bool| -> aa::ArrayRef {
            let a = aa::TimestampMicrosecondArray::from(v.to_vec());
            if zone { Arc::new(a.with_timezone("UTC")) } else { Arc::new(a) }
        };
        let of = |cols: Vec<(&str, aa::ArrayRef)>| -> aa::ArrayRef { Arc::new(aa::StructArray::from(cols.into_iter().map(|(n, a)| (Arc::new(AField::new(n, a.data_type().clone(), true)), a)).collect::<Vec<_>>())) };
        let sec = 1_000_000_000;
        let cols: Vec<(&str, Ty, aa::ArrayRef)> = vec![
            ("d", Ty::Date, Arc::new(aa::Date32Array::from(vec![19782, -719_162]))),
            ("num", Ty::Numeric, Arc::new(aa::Decimal128Array::from(vec![12345, -5]).with_precision_and_scale(10, 2).unwrap())),
            ("ts", Ty::Timestamp, us(&[Some(1_700_000_000_000_000), Some(1_700_000_000_120_000)], true)),
            ("dt", Ty::Datetime, us(&[Some(1_700_000_000_000_000), Some(1_700_000_000_120_000)], false)),
            ("t", Ty::Time, Arc::new(aa::Time64MicrosecondArray::from(vec![500_000, 11_045_000_000]))),
            ("f", Ty::Float, Arc::new(aa::Float64Array::from(vec![1.0, f64::NEG_INFINITY]))),
            ("js", Ty::Json, Arc::new(aa::StringArray::from(vec!["{\"a\":[1,2.0]}", "\"text\""]))),
            ("s", Ty::String, Arc::new(aa::StringArray::from(vec!["{\"a\":1}", "\"text\""]))),
            ("iv", Ty::Interval, Arc::new(aa::IntervalMonthDayNanoArray::from(vec![Iv::new(-14, -3, -(4 * 3600 + 5 * 60 + 6) * sec - 789_000_000), Iv::new(1, 0, 360_000 * sec + 1000)]))),
            ("r", Ty::Range, of(vec![("start", us(&[Some(0), None], true)), ("end", us(&[None, Some(1)], true))])),
        ];
        let want = [
            r#"{"d":"2024-02-29","num":"123.45","ts":"2023-11-14 22:13:20","dt":"2023-11-14T22:13:20","t":"00:00:00.500000","f":1.0,"js":{"a":[1,2.0]},"s":"{\"a\":1}","iv":"-1-2 -3 -4:5:6.789","r":"[1970-01-01 00:00:00, UNBOUNDED)"}"#,
            r#"{"d":"0001-01-01","num":"-0.05","ts":"2023-11-14 22:13:20.120","dt":"2023-11-14T22:13:20.120000","t":"03:04:05","f":"-Infinity","js":"text","s":"\"text\"","iv":"0-1 0 100:0:0.000001","r":"[UNBOUNDED, 1970-01-01 00:00:00.000001)"}"#,
        ];
        let sub: Vec<Field> = cols.iter().map(|(n, ty, _)| Field::new(n, *ty)).collect();
        let st = of(cols.iter().map(|(n, _, a)| (*n, a.clone())).collect());
        let field = Field { fields: sub.clone(), ..Field::new("st", Ty::Record) };
        let lists = aa::ListArray::new(Arc::new(AField::new_list_field(st.data_type().clone(), true)), OffsetBuffer::from_lengths([2, 0]), st.clone(), None);
        for (r, want) in want.iter().enumerate() {
            let mut out = String::new();
            write_arrow_json(&st, Some(&field), r, &mut out);
            assert_eq!(out, *want);
        }
        let mut out = String::new();
        write_arrow_json(&lists, Some(&Field { repeated: true, ..field.clone() }), 0, &mut out);
        assert_eq!(out, format!("[{}]", want.join(",")));
        // Columns of their own have the same texts, without quotes.
        let batch = aa::RecordBatch::try_from_iter(cols.iter().map(|(n, _, a)| (*n, a.clone()))).unwrap();
        let mut f = Frame::new(sub);
        append_arrow_batch(&mut f, &batch);
        let row = |r| (0..f.cols.len()).map(|c| f.text(c, r)).collect::<Vec<_>>();
        assert_eq!(row(1)[2..], ["2023-11-14 22:13:20.120", "2023-11-14T22:13:20.120000", "03:04:05", "-inf", "\"text\"", "\"text\"", "0-1 0 100:0:0.000001", "[UNBOUNDED, 1970-01-01 00:00:00.000001)"]);
        // A file has no fields of BigQuery, but structs keep their columns.
        let file = frame_from_arrow_schema(&Schema::new(vec![AField::new("st", lists.data_type().clone(), true)]));
        assert!(file.fields[0].repeated && file.fields[0].ty == Ty::Record && file.fields[0].fields.len() == cols.len());
        assert_eq!(fmt_decimal256(-12345i128, 3), "-12.345");
        assert_eq!(fmt_decimal256(5i128, 4), "0.0005");
    }
}
