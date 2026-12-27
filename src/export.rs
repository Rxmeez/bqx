//! Writing frames to CSV, Parquet and JSON Lines, and reading local files back.
use crate::bq::types::{Field, Ty};
use crate::grid::frame::{Data, Frame};
use anyhow::{Context, Result, bail};
use arrow_array as aa;
use arrow_schema::{DataType, Field as AField, Schema, TimeUnit};
use parquet::arrow::ArrowWriter;
use std::fs::File;
use std::io::{BufWriter, Write};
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
    Csv(Box<csv::Writer<File>>),
    Parquet(Box<ArrowWriter<File>>, Arc<Schema>),
    Jsonl(BufWriter<File>),
}

/// Appends frames one page at a time, so memory stays flat for huge results.
pub struct Writer {
    sink: Sink,
    fields: Vec<Field>,
}

impl Writer {
    pub fn create(path: &Path, format: Format, fields: &[Field]) -> Result<Self> {
        if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d)?;
        }
        let file = File::create(path).with_context(|| format!("Cannot write {}", path.display()))?;
        let sink = match format {
            Format::Csv => {
                let mut w = csv::Writer::from_writer(file);
                w.write_record(fields.iter().map(|f| f.name.as_str()))?;
                Sink::Csv(Box::new(w))
            }
            Format::Jsonl => Sink::Jsonl(BufWriter::new(file)),
            Format::Parquet => {
                let schema = Arc::new(Schema::new(fields.iter().map(|f| AField::new(&f.name, arrow_type(f), true)).collect::<Vec<_>>()));
                let props = parquet::file::properties::WriterProperties::builder().set_compression(parquet::basic::Compression::SNAPPY).build();
                Sink::Parquet(Box::new(ArrowWriter::try_new(file, schema.clone(), Some(props))?), schema)
            }
        };
        Ok(Self { sink, fields: fields.to_vec() })
    }

    pub fn write(&mut self, f: &Frame) -> Result<()> {
        match &mut self.sink {
            Sink::Csv(w) => {
                let mut buf = String::new();
                for r in 0..f.len {
                    for c in &f.cols {
                        buf.clear();
                        c.write(r, &mut buf);
                        w.write_field(&buf)?;
                    }
                    w.write_record(None::<&[u8]>)?;
                }
            }
            Sink::Jsonl(w) => {
                for r in 0..f.len {
                    writeln!(w, "{}", json_row(f, r))?;
                }
            }
            Sink::Parquet(w, schema) => {
                let arrays = self.fields.iter().enumerate().map(|(i, _)| arrow_array(f, i)).collect();
                w.write(&aa::RecordBatch::try_new(schema.clone(), arrays)?)?;
            }
        }
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        match self.sink {
            Sink::Csv(mut w) => w.flush()?,
            Sink::Jsonl(mut w) => w.flush()?,
            Sink::Parquet(w, _) => _ = w.close()?,
        }
        Ok(())
    }
}

/// Integers beyond 2^53 stay exact: they are written as JSON integers.
pub fn json_row(f: &Frame, r: usize) -> String {
    let mut m = serde_json::Map::new();
    for (field, c) in f.fields.iter().zip(&f.cols) {
        let v = if c.is_null(r) {
            serde_json::Value::Null
        } else {
            match &c.data {
                Data::Int(v) => v[r].into(),
                Data::Float(v) => v[r].into(),
                Data::Bool(v) => v[r].into(),
                Data::Text(t) if field.repeated || matches!(field.ty, Ty::Record | Ty::Json) => {
                    serde_json::from_str(t.get(r)).unwrap_or_else(|_| t.get(r).into())
                }
                _ => {
                    let mut s = String::new();
                    c.write(r, &mut s);
                    s.into()
                }
            }
        };
        m.insert(field.name.clone(), v);
    }
    serde_json::Value::Object(m).to_string()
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

fn arrow_array(f: &Frame, i: usize) -> aa::ArrayRef {
    let (c, field) = (&f.cols[i], &f.fields[i]);
    let n = f.len;
    let null = |r: usize| c.is_null(r);
    macro_rules! typed {
        ($v:expr) => {
            (0..n).map(|r| (!null(r)).then(|| $v[r]))
        };
    }
    match &c.data {
        Data::Int(v) => Arc::new(typed!(v).collect::<aa::Int64Array>()),
        Data::Float(v) => Arc::new(typed!(v).collect::<aa::Float64Array>()),
        Data::Bool(v) => Arc::new(typed!(v).collect::<aa::BooleanArray>()),
        Data::Ts(v) => Arc::new(typed!(v).collect::<aa::TimestampMicrosecondArray>().with_timezone("UTC")),
        Data::Text(_) => {
            let s = |r: usize| c.str(r);
            if field.repeated && !matches!(field.ty, Ty::Record | Ty::Json) {
                return list_array(field.ty, (0..n).map(s));
            }
            if field.repeated {
                return Arc::new((0..n).map(s).collect::<aa::StringArray>());
            }
            match field.ty {
                Ty::Date => {
                    let epoch = chrono::NaiveDate::default();
                    let p = |s: &str| s.parse::<chrono::NaiveDate>().ok().map(|d| (d - epoch).num_days() as i32);
                    Arc::new((0..n).map(|r| s(r).and_then(p)).collect::<aa::Date32Array>())
                }
                Ty::Datetime => {
                    let p = |s: &str| s.parse::<chrono::NaiveDateTime>().ok().map(|d| d.and_utc().timestamp_micros());
                    Arc::new((0..n).map(|r| s(r).and_then(p)).collect::<aa::TimestampMicrosecondArray>())
                }
                Ty::Time => {
                    use chrono::Timelike;
                    let p = |s: &str| {
                        let t = s.parse::<chrono::NaiveTime>().ok()?;
                        Some(i64::from(t.num_seconds_from_midnight()) * 1_000_000 + i64::from(t.nanosecond() / 1000))
                    };
                    Arc::new((0..n).map(|r| s(r).and_then(p)).collect::<aa::Time64MicrosecondArray>())
                }
                Ty::Numeric => {
                    let a: aa::Decimal128Array = (0..n).map(|r| s(r).and_then(decimal9)).collect();
                    Arc::new(a.with_precision_and_scale(38, 9).expect("fixed NUMERIC scale"))
                }
                Ty::Bytes => {
                    use base64::Engine;
                    let d: Vec<Option<Vec<u8>>> = (0..n).map(|r| s(r).and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())).collect();
                    Arc::new(d.iter().map(Option::as_deref).collect::<aa::BinaryArray>())
                }
                _ => Arc::new((0..n).map(s).collect::<aa::StringArray>()),
            }
        }
    }
}

/// Parses NUMERIC text exactly into an integer scaled by 10^9.
fn decimal9(s: &str) -> Option<i128> {
    let (neg, s) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    let (a, b) = s.split_once('.').unwrap_or((s, ""));
    let frac = format!("{:0<9}", b.get(..9.min(b.len()))?);
    let v = a.parse::<i128>().ok()?.checked_mul(1_000_000_000)? + frac.parse::<i128>().ok()?;
    Some(if neg { -v } else { v })
}

pub fn write_file(path: &Path, format: Format, f: &Frame) -> Result<()> {
    let mut w = Writer::create(path, format, &f.fields)?;
    w.write(f)?;
    w.finish()
}

/// Opens a local CSV, TSV or Parquet file for `bqx file.parquet`.
pub fn read_file(path: &Path) -> Result<Frame> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    match ext.as_str() {
        "csv" | "tsv" | "txt" => read_csv(path, if ext == "tsv" { b'\t' } else { b',' }),
        "parquet" => read_parquet(path),
        _ => bail!("Cannot open .{ext} files. Use .csv, .tsv or .parquet"),
    }
}

fn read_csv(path: &Path, delim: u8) -> Result<Frame> {
    let mut rd = csv::ReaderBuilder::new().delimiter(delim).flexible(true).from_path(path).with_context(|| format!("Cannot open {}", path.display()))?;
    let head = rd.headers()?.clone();
    let rows: Vec<csv::StringRecord> = rd.records().collect::<Result<_, _>>()?;
    let ty = |i: usize| {
        let vals = || rows.iter().filter_map(|r| r.get(i)).filter(|s| !s.is_empty());
        // Codes such as `00123` must keep their leading zeros.
        let plain = |s: &str| s.len() < 2 || !s.starts_with('0') || s.starts_with("0.");
        match vals().next() {
            None => Ty::String,
            _ if vals().all(|s| plain(s) && s.parse::<i64>().is_ok()) => Ty::Int,
            _ if vals().all(|s| plain(s) && s.parse::<f64>().is_ok()) => Ty::Float,
            _ => Ty::String,
        }
    };
    let mut f = Frame::new(head.iter().enumerate().map(|(i, h)| Field::new(h, ty(i))).collect());
    for r in &rows {
        for (i, c) in f.cols.iter_mut().enumerate() {
            match r.get(i) {
                None | Some("") => c.push_null(),
                Some(s) => c.push_api(s),
            }
        }
    }
    f.len = rows.len();
    Ok(f)
}

fn read_parquet(path: &Path) -> Result<Frame> {
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    let file = File::open(path).with_context(|| format!("Cannot open {}", path.display()))?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
    let schema = builder.schema().clone();
    let mut f = frame_from_arrow_schema(&schema);
    let reader = builder.with_batch_size(8192).build()?;
    for batch in reader {
        append_arrow_batch(&mut f, &batch?);
    }
    Ok(f)
}

/// Converts an Arrow schema into an empty `Frame` with matching BigQuery types.
pub fn frame_from_arrow_schema(schema: &Schema) -> Frame {
    let fields = schema
        .fields()
        .iter()
        .map(|af| {
            let (ty, repeated) = bq_type_from_arrow(af.data_type());
            let mut field = Field::new(af.name(), ty);
            field.repeated = repeated;
            field.required = !af.is_nullable();
            field
        })
        .collect();
    Frame::new(fields)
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
        let dest = &mut f.cols[ci];
        let a = col_arr.as_ref();
        match a.data_type() {
            DataType::Int64 => push_prim::<aa::types::Int64Type, _>(a, dest, |c, v| c.push_int(v)),
            DataType::Int32 => push_prim::<aa::types::Int32Type, _>(a, dest, |c, v| c.push_int(i64::from(v))),
            DataType::Int16 => push_prim::<aa::types::Int16Type, _>(a, dest, |c, v| c.push_int(i64::from(v))),
            DataType::Int8 => push_prim::<aa::types::Int8Type, _>(a, dest, |c, v| c.push_int(i64::from(v))),
            DataType::UInt64 => push_prim::<aa::types::UInt64Type, _>(a, dest, |c, v| c.push_int(v as i64)),
            DataType::UInt32 => push_prim::<aa::types::UInt32Type, _>(a, dest, |c, v| c.push_int(i64::from(v))),
            DataType::UInt16 => push_prim::<aa::types::UInt16Type, _>(a, dest, |c, v| c.push_int(i64::from(v))),
            DataType::UInt8 => push_prim::<aa::types::UInt8Type, _>(a, dest, |c, v| c.push_int(i64::from(v))),
            DataType::Float64 => push_prim::<aa::types::Float64Type, _>(a, dest, |c, v| c.push_float(v)),
            DataType::Float32 => push_prim::<aa::types::Float32Type, _>(a, dest, |c, v| c.push_float(f64::from(v))),
            DataType::Boolean => {
                let b = a.as_any().downcast_ref::<aa::BooleanArray>().unwrap();
                for r in 0..n {
                    if b.is_null(r) { dest.push_null() } else { dest.push_api(if b.value(r) { "true" } else { "false" }) }
                }
            }
            DataType::Timestamp(unit, Some(_)) => {
                let to_us = |v: i64| match unit {
                    TimeUnit::Second => v * 1_000_000,
                    TimeUnit::Millisecond => v * 1_000,
                    TimeUnit::Microsecond => v,
                    TimeUnit::Nanosecond => v / 1_000,
                };
                match unit {
                    TimeUnit::Second => push_prim::<aa::types::TimestampSecondType, _>(a, dest, |c, v| c.push_int(to_us(v))),
                    TimeUnit::Millisecond => push_prim::<aa::types::TimestampMillisecondType, _>(a, dest, |c, v| c.push_int(to_us(v))),
                    TimeUnit::Microsecond => push_prim::<aa::types::TimestampMicrosecondType, _>(a, dest, |c, v| c.push_int(to_us(v))),
                    TimeUnit::Nanosecond => push_prim::<aa::types::TimestampNanosecondType, _>(a, dest, |c, v| c.push_int(to_us(v))),
                }
            }
            DataType::Timestamp(unit, None) => {
                let push_dt = |c: &mut crate::grid::frame::Col, us: i64| {
                    match chrono::DateTime::from_timestamp_micros(us) {
                        Some(t) if us % 1_000_000 == 0 => c.push_str(&t.format("%Y-%m-%dT%H:%M:%S").to_string()),
                        Some(t) => c.push_str(&t.format("%Y-%m-%dT%H:%M:%S%.f").to_string()),
                        None => c.push_str(&us.to_string()),
                    }
                };
                match unit {
                    TimeUnit::Second => push_prim::<aa::types::TimestampSecondType, _>(a, dest, |c, v| push_dt(c, v * 1_000_000)),
                    TimeUnit::Millisecond => push_prim::<aa::types::TimestampMillisecondType, _>(a, dest, |c, v| push_dt(c, v * 1_000)),
                    TimeUnit::Microsecond => push_prim::<aa::types::TimestampMicrosecondType, _>(a, dest, push_dt),
                    TimeUnit::Nanosecond => push_prim::<aa::types::TimestampNanosecondType, _>(a, dest, |c, v| push_dt(c, v / 1_000)),
                }
            }
            DataType::Date32 => {
                let epoch = chrono::NaiveDate::default();
                push_prim::<aa::types::Date32Type, _>(a, dest, |c, v| c.push_str(&(epoch + chrono::Duration::days(i64::from(v))).to_string()));
            }
            DataType::Date64 => {
                let epoch = chrono::NaiveDate::default();
                push_prim::<aa::types::Date64Type, _>(a, dest, |c, v| c.push_str(&(epoch + chrono::Duration::milliseconds(v)).to_string()));
            }
            DataType::Time64(TimeUnit::Microsecond) => {
                push_prim::<aa::types::Time64MicrosecondType, _>(a, dest, |c, v| {
                    let secs = (v / 1_000_000) as u32;
                    let us = (v % 1_000_000) as u32;
                    let s = chrono::NaiveTime::from_num_seconds_from_midnight_opt(secs, us * 1000)
                        .map_or_else(|| v.to_string(), |t| if us == 0 { t.format("%H:%M:%S").to_string() } else { t.format("%H:%M:%S%.f").to_string() });
                    c.push_str(&s);
                });
            }
            DataType::Decimal128(_, scale) => {
                let scale = *scale;
                push_prim::<aa::types::Decimal128Type, _>(a, dest, |c, v| c.push_str(&fmt_decimal(v, scale)));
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
                for r in 0..n {
                    if s.is_null(r) { dest.push_null() } else { dest.push_str(s.value(r)) }
                }
            }
            DataType::LargeUtf8 => {
                let s = a.as_any().downcast_ref::<aa::LargeStringArray>().unwrap();
                for r in 0..n {
                    if s.is_null(r) { dest.push_null() } else { dest.push_str(s.value(r)) }
                }
            }
            _ => {
                for r in 0..n {
                    if a.is_null(r) {
                        dest.push_null();
                    } else {
                        dest.push_str(&arrow_cell_json(a, r));
                    }
                }
            }
        }
    }
    f.len += n;
}

fn push_prim<T, F>(a: &dyn aa::Array, dest: &mut crate::grid::frame::Col, f: F)
where
    T: aa::ArrowPrimitiveType,
    F: Fn(&mut crate::grid::frame::Col, T::Native),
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

fn fmt_decimal(v: i128, scale: i8) -> String {
    if scale <= 0 {
        return v.to_string();
    }
    let neg = v < 0;
    let abs = v.unsigned_abs();
    let pow = 10u128.pow(scale as u32);
    let (whole, frac) = (abs / pow, abs % pow);
    let f = format!("{frac:0>width$}", width = scale as usize);
    let f = f.trim_end_matches('0');
    let sign = if neg { "-" } else { "" };
    if f.is_empty() { format!("{sign}{whole}") } else { format!("{sign}{whole}.{f}") }
}

/// Fallback JSON formatter for nested Arrow types (List, Struct, Map, etc.).
fn arrow_cell_json(a: &dyn aa::Array, r: usize) -> String {
    if a.is_null(r) {
        return "null".into();
    }
    match a.data_type() {
        DataType::List(_) => {
            let l = a.as_any().downcast_ref::<aa::ListArray>().unwrap().value(r);
            let items: Vec<String> = (0..l.len()).map(|i| arrow_cell_json(l.as_ref(), i)).collect();
            format!("[{}]", items.join(","))
        }
        DataType::LargeList(_) => {
            let l = a.as_any().downcast_ref::<aa::LargeListArray>().unwrap().value(r);
            let items: Vec<String> = (0..l.len()).map(|i| arrow_cell_json(l.as_ref(), i)).collect();
            format!("[{}]", items.join(","))
        }
        DataType::Struct(fields) => {
            let s = a.as_any().downcast_ref::<aa::StructArray>().unwrap();
            let parts: Vec<String> = fields
                .iter()
                .enumerate()
                .map(|(i, f)| format!("{}:{}", serde_json::to_string(f.name()).unwrap_or_default(), arrow_cell_json(s.column(i).as_ref(), r)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        DataType::Int64 => a.as_any().downcast_ref::<aa::Int64Array>().unwrap().value(r).to_string(),
        DataType::Int32 => a.as_any().downcast_ref::<aa::Int32Array>().unwrap().value(r).to_string(),
        DataType::Float64 => {
            let v = a.as_any().downcast_ref::<aa::Float64Array>().unwrap().value(r);
            if v.is_finite() { v.to_string() } else { serde_json::to_string(&v.to_string()).unwrap_or_default() }
        }
        DataType::Boolean => a.as_any().downcast_ref::<aa::BooleanArray>().unwrap().value(r).to_string(),
        DataType::Utf8 => serde_json::to_string(a.as_any().downcast_ref::<aa::StringArray>().unwrap().value(r)).unwrap_or_default(),
        DataType::LargeUtf8 => serde_json::to_string(a.as_any().downcast_ref::<aa::LargeStringArray>().unwrap().value(r)).unwrap_or_default(),
        _ => format!("{:?}", a.slice(r, 1)),
    }
}

/// Selection as text for the clipboard.
pub fn to_text(f: &Frame, style: &str) -> String {
    let cell = |c: usize, r: usize| if f.cols[c].is_null(r) { String::new() } else { f.text(c, r) };
    let names: Vec<_> = f.fields.iter().map(|x| x.name.clone()).collect();
    let nc = names.len();
    match style {
        "json" => format!("[\n  {}\n]", (0..f.len).map(|r| json_row(f, r)).collect::<Vec<_>>().join(",\n  ")),
        "markdown" => {
            let esc = |s: String| s.replace('|', "\\|").replace('\n', " ");
            let mut s = format!("| {} |\n|{}\n", names.join(" | "), " --- |".repeat(nc));
            for r in 0..f.len {
                s += &format!("| {} |\n", (0..nc).map(|c| esc(cell(c, r))).collect::<Vec<_>>().join(" | "));
            }
            s
        }
        // Ready to paste after WHERE x IN.
        "in" => {
            let q = f.fields[0].ty.numeric();
            let mut v: Vec<String> = vec![];
            for r in (0..f.len).filter(|&r| !f.cols[0].is_null(r)) {
                let s = f.text(0, r);
                let s = if q { s } else { format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'").replace('\n', "\\n")) };
                if !v.contains(&s) {
                    v.push(s);
                }
            }
            format!("({})", v.join(", "))
        }
        _ => {
            let clean = |s: String| s.replace(['\t', '\n'], " ");
            let mut s = names.join("\t") + "\n";
            for r in 0..f.len {
                s += &((0..nc).map(|c| clean(cell(c, r))).collect::<Vec<_>>().join("\t") + "\n");
            }
            s
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn json_and_text() {
        let f = frame();
        assert!(json_row(&f, 0).contains("9007199254740993"));
        let mut s = Frame::new(vec![Field::new("n", Ty::String)]);
        ["a", "o'k", "a"].iter().for_each(|v| s.cols[0].push_str(v));
        s.len = 3;
        assert_eq!(to_text(&s, "in"), r"('a', 'o\'k')");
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
}
