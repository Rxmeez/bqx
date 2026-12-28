//! Decodes BigQuery's `{f:[{v:…}]}` rows straight into typed columns, borrowing
//! strings from the response body so scalar cells never allocate.
use super::types::{Field, Ty};
use crate::grid::frame::{Frame, fmt_ts};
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
    }
}
