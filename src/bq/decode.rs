//! Decodes BigQuery's `{f:[{v:…}]}` rows straight into typed columns, borrowing
//! strings from the response body so scalar cells never allocate.
use super::client::{FirstPage, Started};
use super::types::{Field, JobId, Ty, str_of};
use crate::grid::frame::{Frame, fmt_ts, write_ts};
use serde::Deserialize;
use serde::de::{Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::borrow::Cow;

pub enum Raw<'a> {
    Null,
    Str(Cow<'a, str>),
    Nested(Value),
}

impl<'de: 'a, 'a> Deserialize<'de> for Raw<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Raw<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a BigQuery cell")
            }
            fn visit_unit<E: Error>(self) -> Result<Raw<'de>, E> {
                Ok(Raw::Null)
            }
            fn visit_borrowed_str<E: Error>(self, s: &'de str) -> Result<Raw<'de>, E> {
                Ok(Raw::Str(Cow::Borrowed(s)))
            }
            fn visit_str<E: Error>(self, s: &str) -> Result<Raw<'de>, E> {
                Ok(Raw::Str(Cow::Owned(s.into())))
            }
            fn visit_bool<E: Error>(self, b: bool) -> Result<Raw<'de>, E> {
                Ok(Raw::Str(Cow::Borrowed(if b { "true" } else { "false" })))
            }
            fn visit_i64<E: Error>(self, n: i64) -> Result<Raw<'de>, E> {
                Ok(Raw::Str(Cow::Owned(n.to_string())))
            }
            fn visit_u64<E: Error>(self, n: u64) -> Result<Raw<'de>, E> {
                Ok(Raw::Str(Cow::Owned(n.to_string())))
            }
            fn visit_f64<E: Error>(self, n: f64) -> Result<Raw<'de>, E> {
                Ok(Raw::Str(Cow::Owned(n.to_string())))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, a: A) -> Result<Raw<'de>, A::Error> {
                Value::deserialize(serde::de::value::SeqAccessDeserializer::new(a)).map(Raw::Nested)
            }
            fn visit_map<A: MapAccess<'de>>(self, a: A) -> Result<Raw<'de>, A::Error> {
                Value::deserialize(serde::de::value::MapAccessDeserializer::new(a)).map(Raw::Nested)
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Deserialize)]
pub struct RawCell<'a> {
    #[serde(borrow)]
    pub v: Raw<'a>,
}

#[derive(Deserialize)]
pub struct RawRow<'a> {
    #[serde(borrow, default = "Vec::new")]
    pub f: Vec<RawCell<'a>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsPage<'a> {
    #[serde(borrow, default = "Vec::new")]
    pub rows: Vec<RawRow<'a>>,
    pub total_rows: Option<String>,
    pub schema: Option<Value>,
    pub job_complete: Option<bool>,
    pub job_reference: Option<Value>,
    pub num_dml_affected_rows: Option<String>,
}

/// Decodes a `rows` page JSON response directly into `(Frame, total_rows)` in a
/// single streaming pass, pushing cells straight into `Frame::cols[i]` with zero
/// intermediate `RawRow` / `RawCell` `Vec` allocations.
pub fn decode_rows_page(bytes: &[u8], fields: &[Field]) -> anyhow::Result<(Frame, u64)> {
    let mut frame = Frame::new(fields.to_vec());
    let mut scratch = String::new();
    let mut total = 0u64;
    let mut de = serde_json::Deserializer::from_slice(bytes);
    serde::de::DeserializeSeed::deserialize(
        PageSeed {
            fields,
            frame: &mut frame,
            scratch: &mut scratch,
            total: &mut total,
        },
        &mut de,
    )?;
    de.end()?;
    Ok((frame, total))
}

struct PageSeed<'a> {
    fields: &'a [Field],
    frame: &'a mut Frame,
    scratch: &'a mut String,
    total: &'a mut u64,
}

impl<'de> serde::de::DeserializeSeed<'de> for PageSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(PageVisitor(self))
    }
}

struct PageVisitor<'a>(PageSeed<'a>);

impl<'de> Visitor<'de> for PageVisitor<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a BigQuery rows page object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let PageSeed { fields, frame, scratch, total } = self.0;
        let mut reserved = false;
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match key.as_ref() {
                "totalRows" => {
                    if let Some(s) = map.next_value::<Option<Cow<'de, str>>>()?
                        && let Ok(n) = s.parse::<u64>()
                    {
                        *total = n;
                        if !reserved && n > 0 {
                            frame.reserve((n as usize).min(20_000));
                            reserved = true;
                        }
                    }
                }
                "rows" => {
                    if !reserved {
                        frame.reserve(256);
                        reserved = true;
                    }
                    map.next_value_seed(RowsSeqSeed { fields, frame, scratch })?;
                }
                _ => {
                    let _ = map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

struct RowsSeqSeed<'a> {
    fields: &'a [Field],
    frame: &'a mut Frame,
    scratch: &'a mut String,
}

impl<'de> serde::de::DeserializeSeed<'de> for RowsSeqSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for RowsSeqSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("rows array or null")
    }
    fn visit_unit<E: Error>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq
            .next_element_seed(RowMapSeed {
                fields: self.fields,
                frame: self.frame,
                scratch: self.scratch,
            })?
            .is_some()
        {}
        Ok(())
    }
}

struct RowMapSeed<'a> {
    fields: &'a [Field],
    frame: &'a mut Frame,
    scratch: &'a mut String,
}

impl<'de> serde::de::DeserializeSeed<'de> for RowMapSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for RowMapSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a BigQuery row object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut saw_f = false;
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            if key.as_ref() == "f" {
                saw_f = true;
                map.next_value_seed(CellsSeqSeed {
                    fields: self.fields,
                    frame: self.frame,
                    scratch: self.scratch,
                })?;
            } else {
                let _ = map.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        if !saw_f {
            for col in &mut self.frame.cols {
                col.push_null();
            }
            self.frame.len += 1;
        }
        Ok(())
    }
}

struct CellsSeqSeed<'a> {
    fields: &'a [Field],
    frame: &'a mut Frame,
    scratch: &'a mut String,
}

impl<'de> serde::de::DeserializeSeed<'de> for CellsSeqSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for CellsSeqSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a BigQuery row cell array")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let mut col_idx = 0usize;
        let ncols = self.fields.len();
        while col_idx < ncols {
            let hit = seq.next_element_seed(CellObjSeed {
                field: &self.fields[col_idx],
                col: &mut self.frame.cols[col_idx],
                scratch: self.scratch,
            })?;
            if hit.is_none() {
                break;
            }
            col_idx += 1;
        }
        // Drain any extra cells beyond schema width, or pad missing trailing cells with NULL.
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
        while col_idx < ncols {
            self.frame.cols[col_idx].push_null();
            col_idx += 1;
        }
        self.frame.len += 1;
        Ok(())
    }
}

struct CellObjSeed<'a> {
    field: &'a Field,
    col: &'a mut crate::grid::frame::Col,
    scratch: &'a mut String,
}

impl<'de> serde::de::DeserializeSeed<'de> for CellObjSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for CellObjSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a BigQuery cell object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut saw_v = false;
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            if key.as_ref() == "v" {
                saw_v = true;
                map.next_value_seed(CellValSeed {
                    field: self.field,
                    col: self.col,
                    scratch: self.scratch,
                })?;
            } else {
                let _ = map.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        if !saw_v {
            self.col.push_null();
        }
        Ok(())
    }
}

struct CellValSeed<'a> {
    field: &'a Field,
    col: &'a mut crate::grid::frame::Col,
    scratch: &'a mut String,
}

impl<'de> serde::de::DeserializeSeed<'de> for CellValSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for CellValSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a BigQuery cell value")
    }
    #[inline]
    fn visit_unit<E: Error>(self) -> Result<(), E> {
        self.col.push_null();
        Ok(())
    }
    #[inline]
    fn visit_borrowed_str<E: Error>(self, s: &'de str) -> Result<(), E> {
        push_scalar(self.field, self.col, s);
        Ok(())
    }
    #[inline]
    fn visit_str<E: Error>(self, s: &str) -> Result<(), E> {
        push_scalar(self.field, self.col, s);
        Ok(())
    }
    #[inline]
    fn visit_bool<E: Error>(self, b: bool) -> Result<(), E> {
        push_scalar(self.field, self.col, if b { "true" } else { "false" });
        Ok(())
    }
    #[inline]
    fn visit_i64<E: Error>(self, n: i64) -> Result<(), E> {
        if self.field.repeated || self.field.ty == Ty::Record {
            self.scratch.clear();
            let _ = std::fmt::Write::write_fmt(self.scratch, format_args!("{n}"));
            self.col.push_str(self.scratch);
        } else {
            self.col.push_int(n);
        }
        Ok(())
    }
    #[inline]
    fn visit_u64<E: Error>(self, n: u64) -> Result<(), E> {
        self.scratch.clear();
        let _ = std::fmt::Write::write_fmt(self.scratch, format_args!("{n}"));
        push_scalar(self.field, self.col, self.scratch);
        Ok(())
    }
    #[inline]
    fn visit_f64<E: Error>(self, n: f64) -> Result<(), E> {
        if self.field.repeated || self.field.ty == Ty::Record {
            self.scratch.clear();
            let _ = std::fmt::Write::write_fmt(self.scratch, format_args!("{n}"));
            self.col.push_str(self.scratch);
        } else {
            self.col.push_float(n);
        }
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, a: A) -> Result<(), A::Error> {
        self.scratch.clear();
        NestedSeq { field: self.field, out: self.scratch }.visit_seq(a)?;
        self.col.push_str(self.scratch);
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(self, a: A) -> Result<(), A::Error> {
        self.scratch.clear();
        NestedMap { field: self.field, out: self.scratch }.visit_map(a)?;
        self.col.push_str(self.scratch);
        Ok(())
    }
}

/// Zero-DOM streaming serializer for BigQuery's positional nested JSON (`ARRAY` / `STRUCT`).
/// Formats directly into `out` without allocating intermediate `serde_json::Value` trees.
struct NestedSeed<'a> {
    field: &'a Field,
    repeated: bool,
    out: &'a mut String,
}

impl<'de> serde::de::DeserializeSeed<'de> for NestedSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for NestedSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a nested BigQuery cell value")
    }
    #[inline]
    fn visit_unit<E: Error>(self) -> Result<(), E> {
        if self.repeated {
            self.out.push_str("[]");
        } else {
            self.out.push_str("null");
        }
        Ok(())
    }
    #[inline]
    fn visit_borrowed_str<E: Error>(self, s: &'de str) -> Result<(), E> {
        write_nested_str(self.field, s, self.out);
        Ok(())
    }
    #[inline]
    fn visit_str<E: Error>(self, s: &str) -> Result<(), E> {
        write_nested_str(self.field, s, self.out);
        Ok(())
    }
    #[inline]
    fn visit_bool<E: Error>(self, b: bool) -> Result<(), E> {
        self.out.push_str(if b { "true" } else { "false" });
        Ok(())
    }
    #[inline]
    fn visit_i64<E: Error>(self, n: i64) -> Result<(), E> {
        use std::fmt::Write;
        let _ = write!(self.out, "{n}");
        Ok(())
    }
    #[inline]
    fn visit_u64<E: Error>(self, n: u64) -> Result<(), E> {
        use std::fmt::Write;
        let _ = write!(self.out, "{n}");
        Ok(())
    }
    #[inline]
    fn visit_f64<E: Error>(self, n: f64) -> Result<(), E> {
        use std::fmt::Write;
        if n.is_finite() {
            let _ = write!(self.out, "{n}");
        } else {
            self.out.push_str("null");
        }
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, a: A) -> Result<(), A::Error> {
        NestedSeq { field: self.field, out: self.out }.visit_seq(a)
    }
    fn visit_map<A: MapAccess<'de>>(self, a: A) -> Result<(), A::Error> {
        NestedMap { field: self.field, out: self.out }.visit_map(a)
    }
}

#[inline]
fn write_nested_str(f: &Field, s: &str, out: &mut String) {
    match f.ty {
        Ty::Int | Ty::Bool | Ty::Json => out.push_str(s),
        Ty::Float if s.parse::<f64>().is_ok_and(f64::is_finite) => out.push_str(s),
        Ty::Timestamp => match s.parse::<i64>() {
            Ok(us) => {
                out.push('"');
                write_ts(us, out);
                out.push('"');
            }
            Err(_) => quote(s, out),
        },
        _ => quote(s, out),
    }
}

struct NestedSeq<'a> {
    field: &'a Field,
    out: &'a mut String,
}

impl<'de> Visitor<'de> for NestedSeq<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a BigQuery repeated array")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        self.out.push('[');
        let mut first = true;
        while seq
            .next_element_seed(NestedElemWrapSeed {
                field: self.field,
                repeated: false,
                out: self.out,
                first: &mut first,
            })?
            .is_some()
        {}
        self.out.push(']');
        Ok(())
    }
}

struct NestedElemWrapSeed<'a> {
    field: &'a Field,
    repeated: bool,
    out: &'a mut String,
    first: &'a mut bool,
}

impl<'de> serde::de::DeserializeSeed<'de> for NestedElemWrapSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        if !*self.first {
            self.out.push(',');
        }
        *self.first = false;
        d.deserialize_map(NestedVWrapper { field: self.field, repeated: self.repeated, out: self.out })
    }
}

struct NestedVWrapper<'a> {
    field: &'a Field,
    repeated: bool,
    out: &'a mut String,
}

impl<'de> serde::de::DeserializeSeed<'de> for NestedVWrapper<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for NestedVWrapper<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a BigQuery {v:...} wrapper")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut saw_v = false;
        while let Some(k) = map.next_key::<Cow<'de, str>>()? {
            if k.as_ref() == "v" {
                saw_v = true;
                map.next_value_seed(NestedSeed { field: self.field, repeated: self.repeated, out: self.out })?;
            } else {
                let _ = map.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        if !saw_v {
            self.out.push_str(if self.repeated { "[]" } else { "null" });
        }
        Ok(())
    }
}

struct NestedMap<'a> {
    field: &'a Field,
    out: &'a mut String,
}

impl<'de> Visitor<'de> for NestedMap<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a BigQuery {f:[...]} struct")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        if self.field.ty != Ty::Record {
            // Non-record JSON object fallback.
            let v = Value::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
            self.out.push_str(&v.to_string());
            return Ok(());
        }
        self.out.push('{');
        let mut written = 0usize;
        while let Some(k) = map.next_key::<Cow<'de, str>>()? {
            if k.as_ref() == "f" {
                map.next_value_seed(NestedStructFieldsSeed {
                    fields: &self.field.fields,
                    out: self.out,
                    written: &mut written,
                })?;
            } else {
                let _ = map.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        while written < self.field.fields.len() {
            if written > 0 {
                self.out.push(',');
            }
            quote(&self.field.fields[written].name, self.out);
            self.out.push_str(":null");
            written += 1;
        }
        self.out.push('}');
        Ok(())
    }
}

struct NestedStructFieldsSeed<'a> {
    fields: &'a [Field],
    out: &'a mut String,
    written: &'a mut usize,
}

impl<'de> serde::de::DeserializeSeed<'de> for NestedStructFieldsSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for NestedStructFieldsSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("struct field array")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let mut i = 0usize;
        while i < self.fields.len() {
            let sub = &self.fields[i];
            let res = seq.next_element_seed(StructFieldEntrySeed { sub, first: i == 0, out: self.out })?;
            if res.is_none() {
                break;
            }
            i += 1;
        }
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
        *self.written = i;
        Ok(())
    }
}

struct StructFieldEntrySeed<'a> {
    sub: &'a Field,
    first: bool,
    out: &'a mut String,
}

impl<'de> serde::de::DeserializeSeed<'de> for StructFieldEntrySeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        if !self.first {
            self.out.push(',');
        }
        quote(&self.sub.name, self.out);
        self.out.push(':');
        d.deserialize_map(NestedVWrapper { field: self.sub, repeated: self.sub.repeated, out: self.out })
    }
}

/// Decodes a `jobs.query` / `jobs.getQueryResults` response in a single streaming pass
/// without intermediate `Vec<RawRow>` / `Vec<RawCell>` allocations. Falls back cleanly
/// if a mock/non-standard response emits `"rows"` before `"schema"`.
pub fn decode_first_page(bytes: &[u8], project: &str) -> anyhow::Result<Started> {
    struct FirstVisitor {
        fields: Vec<Field>,
        frame: Option<Frame>,
        scratch: String,
        total: u64,
        affected: Option<i64>,
        job_complete: Option<bool>,
        job_ref: Option<Value>,
        rows_before_schema: bool,
    }
    impl<'de> Visitor<'de> for &mut FirstVisitor {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a BigQuery query response object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                match key.as_ref() {
                    "schema" => {
                        let v: Value = map.next_value()?;
                        self.fields = Field::from_api(&v);
                        if self.frame.is_none() {
                            let mut f = Frame::new(self.fields.clone());
                            if self.total > 0 {
                                f.reserve((self.total as usize).min(20_000));
                            }
                            self.frame = Some(f);
                        }
                    }
                    "totalRows" => {
                        if let Some(s) = map.next_value::<Option<Cow<'de, str>>>()?
                            && let Ok(n) = s.parse::<u64>()
                        {
                            self.total = n;
                            if let Some(f) = &mut self.frame
                                && f.len == 0
                            {
                                f.reserve((n as usize).min(20_000));
                            }
                        }
                    }
                    "jobComplete" => {
                        self.job_complete = map.next_value()?;
                    }
                    "jobReference" => {
                        self.job_ref = map.next_value()?;
                    }
                    "numDmlAffectedRows" => {
                        if let Some(s) = map.next_value::<Option<Cow<'de, str>>>()? {
                            self.affected = s.parse().ok();
                        }
                    }
                    "rows" => {
                        if let Some(frame) = &mut self.frame {
                            if frame.len == 0 && self.total == 0 {
                                frame.reserve(256);
                            }
                            map.next_value_seed(RowsSeqSeed {
                                fields: &self.fields,
                                frame,
                                scratch: &mut self.scratch,
                            })?;
                        } else {
                            self.rows_before_schema = true;
                            let _ = map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                    _ => {
                        let _ = map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
            }
            Ok(())
        }
    }

    let mut vis = FirstVisitor {
        fields: vec![],
        frame: None,
        scratch: String::new(),
        total: 0,
        affected: None,
        job_complete: None,
        job_ref: None,
        rows_before_schema: false,
    };
    let mut de = serde_json::Deserializer::from_slice(bytes);
    de.deserialize_map(&mut vis)?;
    de.end()?;
    if vis.rows_before_schema {
        let p: RowsPage = serde_json::from_slice(bytes)?;
        let r = p.job_reference.unwrap_or_default();
        let job = JobId { project: project.into(), id: str_of(&r["jobId"]), location: str_of(&r["location"]) };
        let first = (p.job_complete == Some(true)).then(|| {
            let fields = Field::from_api(&p.schema.unwrap_or_default());
            FirstPage {
                frame: into_frame(&fields, &p.rows),
                total: p.total_rows.and_then(|t| t.parse().ok()).unwrap_or(0),
                affected: p.num_dml_affected_rows.and_then(|t| t.parse().ok()),
            }
        });
        return Ok(Started { job, first });
    }
    let r = vis.job_ref.unwrap_or_default();
    let job = JobId { project: project.into(), id: str_of(&r["jobId"]), location: str_of(&r["location"]) };
    let first = (vis.job_complete == Some(true)).then(|| FirstPage {
        frame: vis.frame.unwrap_or_else(|| Frame::new(vis.fields)),
        total: vis.total,
        affected: vis.affected,
    });
    Ok(Started { job, first })
}

#[inline]
fn push_scalar(field: &Field, col: &mut crate::grid::frame::Col, s: &str) {
    if field.repeated || field.ty == Ty::Record {
        col.push_str(s);
    } else {
        col.push_api(s);
    }
}

pub fn into_frame(fields: &[Field], rows: &[RawRow]) -> Frame {
    let mut f = Frame::new(fields.to_vec());
    f.reserve(rows.len());
    let mut scratch = String::new();
    for (i, field) in fields.iter().enumerate() {
        for r in rows {
            match r.f.get(i).map(|c| &c.v) {
                None | Some(Raw::Null) => f.cols[i].push_null(),
                Some(Raw::Str(s)) if field.repeated || field.ty == Ty::Record => f.cols[i].push_str(s),
                Some(Raw::Str(s)) => f.cols[i].push_api(s),
                Some(Raw::Nested(v)) => {
                    scratch.clear();
                    nested(field, v, field.repeated, &mut scratch);
                    f.cols[i].push_str(&scratch);
                }
            }
        }
    }
    f.len = rows.len();
    f
}

/// Turns the positional `{f:[{v}]}` encoding into ordinary named JSON.
fn nested(f: &Field, v: &Value, repeated: bool, out: &mut String) {
    if repeated {
        out.push('[');
        for (i, x) in v.as_array().into_iter().flatten().enumerate() {
            if i > 0 {
                out.push(',');
            }
            nested(f, &x["v"], false, out);
        }
        out.push(']');
        return;
    }
    match v {
        Value::Null => out.push_str("null"),
        Value::Object(_) if f.ty == Ty::Record => {
            out.push('{');
            for (i, sub) in f.fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                quote(&sub.name, out);
                out.push(':');
                nested(sub, &v["f"][i]["v"], sub.repeated, out);
            }
            out.push('}');
        }
        Value::String(s) => match f.ty {
            Ty::Int | Ty::Bool | Ty::Json => out.push_str(s),
            // NaN and infinities are not JSON numbers.
            Ty::Float if s.parse::<f64>().is_ok_and(f64::is_finite) => out.push_str(s),
            Ty::Timestamp => quote(&s.parse().map_or_else(|_| s.clone(), fmt_ts), out),
            _ => quote(s, out),
        },
        other => out.push_str(&other.to_string()),
    }
}

fn quote(s: &str, out: &mut String) {
    crate::export::push_json_str(s, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_scalars_nulls_and_nested() {
        let mut tags = Field::new("tags", Ty::String);
        tags.repeated = true;
        let mut rec = Field::new("r", Ty::Record);
        rec.fields = vec![Field::new("x", Ty::Int), Field::new("y", Ty::String)];
        let fields = [Field::new("n", Ty::Int), Field::new("s", Ty::String), tags, rec, Field::new("t", Ty::Timestamp)];
        let body = r#"{"totalRows":"2","rows":[
          {"f":[{"v":"7"},{"v":"a\"b"},{"v":[{"v":"p"},{"v":"q"}]},{"v":{"f":[{"v":"1"},{"v":null}]}},{"v":"0"}]},
          {"f":[{"v":null},{"v":null},{"v":[]},{"v":null},{"v":null}]}]}"#;
        let p: RowsPage = serde_json::from_str(body).unwrap();
        let f = into_frame(&fields, &p.rows);
        assert_eq!(f.len, 2);
        assert_eq!(f.text(0, 0), "7");
        assert_eq!(f.text(1, 0), "a\"b");
        assert_eq!(f.text(2, 0), r#"["p","q"]"#);
        assert_eq!(f.text(3, 0), r#"{"x":1,"y":null}"#);
        assert_eq!(f.text(4, 0), "1970-01-01 00:00:00");
        assert!(f.cols[0].is_null(1) && f.cols[3].is_null(1));
        assert_eq!(f.text(2, 1), "[]");

        // Verify streaming decode_rows_page matches into_frame identically,
        // including missing trailing cells and totalRows appearing after rows.
        let (f2, total) = decode_rows_page(body.as_bytes(), &fields).unwrap();
        assert_eq!(total, 2);
        assert_eq!(f2.len, 2);
        for c in 0..fields.len() {
            for r in 0..2 {
                assert_eq!(f2.cols[c].is_null(r), f.cols[c].is_null(r));
                assert_eq!(f2.text(c, r), f.text(c, r));
            }
        }
        let body_trailing = r#"{"rows":[{"f":[{"v":"9"}]}],"totalRows":"1"}"#;
        let (f3, total3) = decode_rows_page(body_trailing.as_bytes(), &fields).unwrap();
        assert_eq!(total3, 1);
        assert_eq!(f3.len, 1);
        assert_eq!(f3.text(0, 0), "9");
        assert!(f3.cols[1].is_null(0) && f3.cols[4].is_null(0));
    }

    #[test]
    fn decode_first_page_handles_in_order_out_of_order_and_incomplete() {
        let in_order = r#"{
            "jobComplete": true,
            "jobReference": {"projectId": "p", "jobId": "j1", "location": "US"},
            "schema": {"fields": [
                {"name": "id", "type": "INT64"},
                {"name": "rec", "type": "RECORD", "mode": "REPEATED", "fields": [{"name": "k", "type": "STRING"}]}
            ]},
            "totalRows": "1",
            "rows": [{"f": [{"v": "42"}, {"v": [{"v": {"f": [{"v": "ok"}]}}]}]}]
        }"#;
        let s1 = decode_first_page(in_order.as_bytes(), "p").unwrap();
        assert_eq!(s1.job.id, "j1");
        let fp1 = s1.first.unwrap();
        assert_eq!((fp1.total, fp1.frame.len), (1, 1));
        assert_eq!(fp1.frame.text(0, 0), "42");
        assert_eq!(fp1.frame.text(1, 0), r#"[{"k":"ok"}]"#);

        // Out-of-order: rows before schema falls back cleanly with identical result.
        let out_of_order = r#"{
            "rows": [{"f": [{"v": "42"}, {"v": [{"v": {"f": [{"v": "ok"}]}}]}]}],
            "totalRows": "1",
            "schema": {"fields": [
                {"name": "id", "type": "INT64"},
                {"name": "rec", "type": "RECORD", "mode": "REPEATED", "fields": [{"name": "k", "type": "STRING"}]}
            ]},
            "jobReference": {"projectId": "p", "jobId": "j2", "location": "EU"},
            "jobComplete": true
        }"#;
        let s2 = decode_first_page(out_of_order.as_bytes(), "p").unwrap();
        assert_eq!(s2.job.location, "EU");
        let fp2 = s2.first.unwrap();
        assert_eq!(fp2.frame.text(0, 0), "42");
        assert_eq!(fp2.frame.text(1, 0), r#"[{"k":"ok"}]"#);

        let pending = r#"{"jobComplete": false, "jobReference": {"projectId": "p", "jobId": "j3", "location": "US"}}"#;
        let s3 = decode_first_page(pending.as_bytes(), "p").unwrap();
        assert_eq!(s3.job.id, "j3");
        assert!(s3.first.is_none());
    }
}
