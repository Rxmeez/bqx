//! BigQuery `Relation`, `Column`, and `api` MiniJinja objects matching dbt-bigquery's
//! Jinja contract (`ref()`, `source()`, `this`, `adapter.get_columns_in_relation()`).

use crate::bq::types::{Field, TableRef, Ty};
use minijinja::value::{Enumerator, Kwargs, Object, ObjectRepr, Value};
use minijinja::{Error, ErrorKind, State};
use std::fmt;
use std::sync::Arc;

/// BigQuery dbt Relation object returned by `ref()`, `source()`, `this`,
/// `adapter.get_relation()`, and `api.Relation.create()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbtRelation {
    pub database: Option<String>,
    pub schema: Option<String>,
    pub identifier: Option<String>,
    pub rel_type: Option<String>,
    pub include_database: bool,
    pub include_schema: bool,
    pub include_identifier: bool,
    pub quote_database: bool,
    pub quote_schema: bool,
    pub quote_identifier: bool,
    pub is_ephemeral: bool,
}

impl DbtRelation {
    pub fn bigquery(database: impl Into<String>, schema: impl Into<String>, identifier: impl Into<String>) -> Self {
        let db = database.into();
        let sc = schema.into();
        let id = identifier.into();
        Self {
            include_database: !db.is_empty(),
            include_schema: !sc.is_empty(),
            include_identifier: !id.is_empty(),
            database: (!db.is_empty()).then_some(db),
            schema: (!sc.is_empty()).then_some(sc),
            identifier: (!id.is_empty()).then_some(id),
            rel_type: Some("table".into()),
            quote_database: true,
            quote_schema: true,
            quote_identifier: true,
            is_ephemeral: false,
        }
    }

    pub fn ephemeral(cte_name: impl Into<String>) -> Self {
        Self {
            database: None,
            schema: None,
            identifier: Some(cte_name.into()),
            rel_type: Some("cte".into()),
            include_database: false,
            include_schema: false,
            include_identifier: true,
            quote_database: false,
            quote_schema: false,
            quote_identifier: false,
            is_ephemeral: true,
        }
    }

    pub fn to_table_ref(&self) -> Option<TableRef> {
        if self.is_ephemeral {
            return None;
        }
        Some(TableRef::new(
            self.database.as_deref()?,
            self.schema.as_deref()?,
            self.identifier.as_deref()?,
        ))
    }

    pub fn render_sql(&self) -> String {
        if self.is_ephemeral {
            return self.identifier.clone().unwrap_or_default();
        }
        let mut parts = Vec::with_capacity(3);
        let fmt_part = |val: &str, quote: bool| -> String {
            if quote {
                format!("`{}`", val.trim_matches('`'))
            } else {
                val.to_string()
            }
        };
        if self.include_database
            && let Some(db) = &self.database
            && !db.is_empty()
        {
            parts.push(fmt_part(db, self.quote_database));
        }
        if self.include_schema
            && let Some(sc) = &self.schema
            && !sc.is_empty()
        {
            parts.push(fmt_part(sc, self.quote_schema));
        }
        if self.include_identifier
            && let Some(id) = &self.identifier
            && !id.is_empty()
        {
            parts.push(fmt_part(id, self.quote_identifier));
        }
        parts.join(".")
    }
}

impl fmt::Display for DbtRelation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render_sql())
    }
}

impl Object for DbtRelation {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render_sql())
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "database" | "project" => Some(self.database.as_deref().map(Value::from).unwrap_or(Value::from(()))),
            "schema" | "dataset" => Some(self.schema.as_deref().map(Value::from).unwrap_or(Value::from(()))),
            "identifier" | "name" | "table" => Some(self.identifier.as_deref().map(Value::from).unwrap_or(Value::from(()))),
            "type" => Some(self.rel_type.as_deref().map(Value::from).unwrap_or(Value::from(()))),
            "is_table" => Some(Value::from(self.rel_type.as_deref() == Some("table"))),
            "is_view" => Some(Value::from(self.rel_type.as_deref() == Some("view"))),
            "is_cte" => Some(Value::from(self.is_ephemeral || self.rel_type.as_deref() == Some("cte"))),
            "is_materialized_view" => Some(Value::from(self.rel_type.as_deref() == Some("materialized_view"))),
            "quote_policy" => Some(Value::from(std::collections::BTreeMap::from([
                ("database", self.quote_database),
                ("schema", self.quote_schema),
                ("identifier", self.quote_identifier),
            ]))),
            "include_policy" => Some(Value::from(std::collections::BTreeMap::from([
                ("database", self.include_database),
                ("schema", self.include_schema),
                ("identifier", self.include_identifier),
            ]))),
            _ => None,
        }
    }

    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        match name {
            "render" => Ok(Value::from(self.render_sql())),
            "include" => {
                let mut next = (**self).clone();
                if let Some(kw) = args.last().and_then(|v| Kwargs::try_from(v.clone()).ok()) {
                    if let Ok(Some(b)) = kw.get::<Option<bool>>("database") {
                        next.include_database = b;
                    }
                    if let Ok(Some(b)) = kw.get::<Option<bool>>("schema") {
                        next.include_schema = b;
                    }
                    if let Ok(Some(b)) = kw.get::<Option<bool>>("identifier") {
                        next.include_identifier = b;
                    }
                }
                Ok(Value::from_object(next))
            }
            "without_identifier" => {
                let mut next = (**self).clone();
                next.include_identifier = false;
                Ok(Value::from_object(next))
            }
            "replace_path" => {
                let mut next = (**self).clone();
                if let Some(kw) = args.last().and_then(|v| Kwargs::try_from(v.clone()).ok()) {
                    if let Ok(Some(s)) = kw.get::<Option<String>>("database") {
                        next.database = Some(s);
                        next.include_database = true;
                    }
                    if let Ok(Some(s)) = kw.get::<Option<String>>("schema") {
                        next.schema = Some(s);
                        next.include_schema = true;
                    }
                    if let Ok(Some(s)) = kw.get::<Option<String>>("identifier") {
                        next.identifier = Some(s);
                        next.include_identifier = true;
                    }
                }
                Ok(Value::from_object(next))
            }
            "incorporate" => {
                let mut next = (**self).clone();
                if let Some(kw) = args.last().and_then(|v| Kwargs::try_from(v.clone()).ok()) {
                    if let Ok(Some(path)) = kw.get::<Option<Value>>("path") {
                        if let Ok(v) = path.get_attr("database")
                            && let Some(s) = v.as_str()
                        {
                            next.database = Some(s.to_string());
                            next.include_database = true;
                        }
                        if let Ok(v) = path.get_attr("schema")
                            && let Some(s) = v.as_str()
                        {
                            next.schema = Some(s.to_string());
                            next.include_schema = true;
                        }
                        if let Ok(v) = path.get_attr("identifier")
                            && let Some(s) = v.as_str()
                        {
                            next.identifier = Some(s.to_string());
                            next.include_identifier = true;
                        }
                    }
                    if let Ok(Some(t)) = kw.get::<Option<String>>("type") {
                        next.rel_type = Some(t);
                    }
                }
                Ok(Value::from_object(next))
            }
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("Relation has no method `{name}`"))),
        }
    }
}

/// BigQuery dbt Column object returned by `adapter.get_columns_in_relation()`.
#[derive(Clone, Debug)]
pub struct DbtColumn {
    pub name: String,
    pub dtype: String,
    pub mode: String,
    pub fields: Vec<DbtColumn>,
}

impl DbtColumn {
    pub fn from_field(f: &Field) -> Self {
        Self {
            name: f.name.clone(),
            dtype: f.ty.sql().to_string(),
            mode: if f.repeated { "REPEATED".into() } else { "NULLABLE".into() },
            fields: f.fields.iter().map(Self::from_field).collect(),
        }
    }

    pub fn is_string(&self) -> bool {
        matches!(self.dtype.to_ascii_uppercase().as_str(), "STRING" | "BYTES")
    }

    pub fn is_integer(&self) -> bool {
        matches!(self.dtype.to_ascii_uppercase().as_str(), "INT64" | "INTEGER" | "INT")
    }

    pub fn is_float(&self) -> bool {
        matches!(self.dtype.to_ascii_uppercase().as_str(), "FLOAT64" | "FLOAT")
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self.dtype.to_ascii_uppercase().as_str(), "NUMERIC" | "BIGNUMERIC" | "DECIMAL" | "BIGDECIMAL")
    }

    pub fn is_number(&self) -> bool {
        self.is_integer() || self.is_float() || self.is_numeric()
    }

    /// Flattens nested BigQuery STRUCT fields into dotted leaf columns (`a.b.c`).
    pub fn flatten(&self) -> Vec<DbtColumn> {
        if self.fields.is_empty() {
            return vec![self.clone()];
        }
        let mut out = Vec::new();
        for f in &self.fields {
            for mut leaf in f.flatten() {
                leaf.name = format!("{}.{}", self.name, leaf.name);
                out.push(leaf);
            }
        }
        out
    }
}

impl fmt::Display for DbtColumn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.dtype)
    }
}

impl Object for DbtColumn {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.dtype)
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "name" | "column" => Some(Value::from(self.name.clone())),
            "data_type" | "dtype" => Some(Value::from(self.dtype.clone())),
            "mode" => Some(Value::from(self.mode.clone())),
            "quoted" => Some(Value::from(format!("`{}`", self.name))),
            "fields" => Some(Value::from(self.fields.iter().cloned().map(Value::from_object).collect::<Vec<_>>())),
            _ => None,
        }
    }

    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, _args: &[Value]) -> Result<Value, Error> {
        match name {
            "is_string" => Ok(Value::from(self.is_string())),
            "is_number" => Ok(Value::from(self.is_number())),
            "is_numeric" => Ok(Value::from(self.is_numeric())),
            "is_integer" => Ok(Value::from(self.is_integer())),
            "is_float" => Ok(Value::from(self.is_float())),
            "flatten" => Ok(Value::from(self.flatten().into_iter().map(Value::from_object).collect::<Vec<_>>())),
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("Column has no method `{name}`"))),
        }
    }
}

/// `api` namespace exposing `api.Relation.create(...)` and `api.Column.from_description(...)`.
#[derive(Debug)]
pub struct ApiNamespace;

impl Object for ApiNamespace {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "Relation" => Some(Value::from_object(ApiRelationClass)),
            "Column" => Some(Value::from_object(ApiColumnClass)),
            _ => None,
        }
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Str(&["Relation", "Column"])
    }
}

#[derive(Debug)]
struct ApiRelationClass;

impl Object for ApiRelationClass {
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        if name != "create" {
            return Err(Error::new(ErrorKind::UnknownMethod, format!("api.Relation has no method `{name}`")));
        }
        let mut db = None;
        let mut sc = None;
        let mut id = None;
        let mut ty = Some("table".to_string());
        if let Some(kw) = args.last().and_then(|v| Kwargs::try_from(v.clone()).ok()) {
            db = kw.get::<Option<String>>("database").ok().flatten();
            sc = kw.get::<Option<String>>("schema").ok().flatten();
            id = kw.get::<Option<String>>("identifier").ok().flatten();
            if let Ok(Some(t)) = kw.get::<Option<String>>("type") {
                ty = Some(t);
            }
        }
        let rel = DbtRelation {
            include_database: db.as_deref().is_some_and(|s| !s.is_empty()),
            include_schema: sc.as_deref().is_some_and(|s| !s.is_empty()),
            include_identifier: id.as_deref().is_some_and(|s| !s.is_empty()),
            database: db,
            schema: sc,
            identifier: id,
            rel_type: ty,
            quote_database: true,
            quote_schema: true,
            quote_identifier: true,
            is_ephemeral: false,
        };
        Ok(Value::from_object(rel))
    }
}

#[derive(Debug)]
struct ApiColumnClass;

impl Object for ApiColumnClass {
    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        if name != "from_description" && name != "create" {
            return Err(Error::new(ErrorKind::UnknownMethod, format!("api.Column has no method `{name}`")));
        }
        let cname = args.first().and_then(|v| v.as_str()).unwrap_or("col").to_string();
        let dtype = args.get(1).and_then(|v| v.as_str()).unwrap_or("STRING").to_string();
        let f = Field::new(&cname, Ty::parse(&dtype));
        Ok(Value::from_object(DbtColumn::from_field(&f)))
    }
}
