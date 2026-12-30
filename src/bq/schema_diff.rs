//! Zero-cost BigQuery table & nested STRUCT schema diffing (`bqx schema-diff`
//! and TUI `Action::SchemaDiff`). Compares fields recursively plus partitioning,
//! clustering, and table size deltas using only free `tables.get` metadata.
use super::types::{Field, TableInfo};
use crate::util;
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum FieldChange {
    Added { path: String, ty: String, mode: String },
    Removed { path: String, ty: String, mode: String },
    TypeChanged { path: String, from: String, to: String },
    ModeChanged { path: String, from: String, to: String },
    DescriptionChanged { path: String, from: String, to: String },
}

#[derive(Clone, Debug, Serialize)]
pub struct SchemaDiff {
    pub table_a: String,
    pub table_b: String,
    pub kind_a: String,
    pub kind_b: String,
    pub rows_a: u64,
    pub rows_b: u64,
    pub bytes_a: u64,
    pub bytes_b: u64,
    pub partition_a: Option<(String, String)>,
    pub partition_b: Option<(String, String)>,
    pub clustering_a: Vec<String>,
    pub clustering_b: Vec<String>,
    pub require_filter_a: bool,
    pub require_filter_b: bool,
    pub view_sql_changed: bool,
    pub field_changes: Vec<FieldChange>,
}

impl SchemaDiff {
    /// True when schemas, partitioning, clustering, and view SQL are completely identical
    /// (row counts & byte sizes may differ).
    pub fn is_schema_equal(&self) -> bool {
        self.field_changes.is_empty()
            && self.kind_a == self.kind_b
            && self.partition_a == self.partition_b
            && self.clustering_a == self.clustering_b
            && self.require_filter_a == self.require_filter_b
            && !self.view_sql_changed
    }

    /// Human-readable color-free report suitable for both CLI and TUI viewer.
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("Schema Diff: {}  →  {}\n", self.table_a, self.table_b));
        out.push_str(&format!(
            "Size:        {} rows ({})  →  {} rows ({})\n",
            util::count(self.rows_a),
            util::bytes(self.bytes_a),
            util::count(self.rows_b),
            util::bytes(self.bytes_b),
        ));
        if self.kind_a != self.kind_b {
            out.push_str(&format!("Kind:        {}  →  {}\n", self.kind_a, self.kind_b));
        }
        let fmt_part = |p: &Option<(String, String)>| match p {
            Some((c, g)) => format!("{c} ({g})"),
            None => "none".into(),
        };
        if self.partition_a != self.partition_b {
            out.push_str(&format!("Partition:   {}  →  {}\n", fmt_part(&self.partition_a), fmt_part(&self.partition_b)));
        }
        if self.clustering_a != self.clustering_b {
            let fmt_cl = |c: &[String]| if c.is_empty() { "none".into() } else { c.join(", ") };
            out.push_str(&format!("Clustering:  {}  →  {}\n", fmt_cl(&self.clustering_a), fmt_cl(&self.clustering_b)));
        }
        if self.require_filter_a != self.require_filter_b {
            out.push_str(&format!(
                "Req filter:  {}  →  {}\n",
                self.require_filter_a, self.require_filter_b
            ));
        }
        if self.view_sql_changed {
            out.push_str("View SQL:    definition changed\n");
        }

        if self.is_schema_equal() {
            out.push_str("\n✓ Schemas, partitioning, and clustering are identical.\n");
            return out;
        }

        let added = self.field_changes.iter().filter(|c| matches!(c, FieldChange::Added { .. })).count();
        let removed = self.field_changes.iter().filter(|c| matches!(c, FieldChange::Removed { .. })).count();
        let modified = self.field_changes.len() - added - removed;
        out.push_str(&format!("\nColumns: +{added} added  -{removed} removed  ~{modified} modified\n"));
        for ch in &self.field_changes {
            match ch {
                FieldChange::Added { path, ty, mode } => out.push_str(&format!("  + {path:<36} {ty} ({mode})\n")),
                FieldChange::Removed { path, ty, mode } => out.push_str(&format!("  - {path:<36} {ty} ({mode})\n")),
                FieldChange::TypeChanged { path, from, to } => out.push_str(&format!("  ~ {path:<36} type {from} → {to}\n")),
                FieldChange::ModeChanged { path, from, to } => out.push_str(&format!("  ~ {path:<36} mode {from} → {to}\n")),
                FieldChange::DescriptionChanged { path, from, to } => {
                    out.push_str(&format!("  ~ {path:<36} note '{}' → '{}'\n", util::one_line(from, 32), util::one_line(to, 32)))
                }
            }
        }
        out
    }
}

fn field_mode(f: &Field) -> &'static str {
    if f.repeated {
        "REPEATED"
    } else if f.required {
        "REQUIRED"
    } else {
        "NULLABLE"
    }
}

/// Computes a recursive column & metadata diff between two `TableInfo` snapshots.
pub fn diff_tables(a: &TableInfo, b: &TableInfo) -> SchemaDiff {
    let mut field_changes = vec![];
    diff_fields("", &a.fields, &b.fields, &mut field_changes);
    SchemaDiff {
        table_a: a.r.full(),
        table_b: b.r.full(),
        kind_a: a.kind.clone(),
        kind_b: b.kind.clone(),
        rows_a: a.rows,
        rows_b: b.rows,
        bytes_a: a.bytes,
        bytes_b: b.bytes,
        partition_a: a.partition.clone(),
        partition_b: b.partition.clone(),
        clustering_a: a.clustering.clone(),
        clustering_b: b.clustering.clone(),
        require_filter_a: a.require_filter,
        require_filter_b: b.require_filter,
        view_sql_changed: a.view_sql.as_deref().map(str::trim) != b.view_sql.as_deref().map(str::trim),
        field_changes,
    }
}

fn diff_fields(prefix: &str, a: &[Field], b: &[Field], out: &mut Vec<FieldChange>) {
    let join = |name: &str| if prefix.is_empty() { name.to_string() } else { format!("{prefix}.{name}") };
    // Removed or modified fields from A.
    for fa in a {
        let p = join(&fa.name);
        match b.iter().find(|fb| fb.name.eq_ignore_ascii_case(&fa.name)) {
            None => out.push(FieldChange::Removed {
                path: p,
                ty: fa.type_label(),
                mode: field_mode(fa).into(),
            }),
            Some(fb) => {
                if fa.ty != fb.ty {
                    out.push(FieldChange::TypeChanged {
                        path: p.clone(),
                        from: fa.ty.sql().into(),
                        to: fb.ty.sql().into(),
                    });
                }
                if field_mode(fa) != field_mode(fb) {
                    out.push(FieldChange::ModeChanged {
                        path: p.clone(),
                        from: field_mode(fa).into(),
                        to: field_mode(fb).into(),
                    });
                }
                if fa.description.trim() != fb.description.trim() {
                    out.push(FieldChange::DescriptionChanged {
                        path: p.clone(),
                        from: fa.description.clone(),
                        to: fb.description.clone(),
                    });
                }
                if !fa.fields.is_empty() || !fb.fields.is_empty() {
                    diff_fields(&p, &fa.fields, &fb.fields, out);
                }
            }
        }
    }
    // Newly added fields in B.
    for fb in b {
        if !a.iter().any(|fa| fa.name.eq_ignore_ascii_case(&fb.name)) {
            out.push(FieldChange::Added {
                path: join(&fb.name),
                ty: fb.type_label(),
                mode: field_mode(fb).into(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bq::types::{TableRef, Ty};

    #[test]
    fn diffs_nested_structs_types_modes_and_partitioning() {
        let mut addr_a = Field::new("address", Ty::Record);
        addr_a.fields = vec![Field::new("city", Ty::String), Field::new("zip", Ty::Int)];
        let mut addr_b = Field::new("address", Ty::Record);
        addr_b.fields = vec![Field::new("city", Ty::String), Field::new("zip", Ty::String), Field::new("country", Ty::String)];

        let mut req_id = Field::new("id", Ty::Int);
        req_id.required = true;

        let a = TableInfo {
            r: TableRef::new("p", "stg", "orders"),
            kind: "TABLE".into(),
            fields: vec![Field::new("id", Ty::Int), Field::new("legacy", Ty::String), addr_a],
            partition: Some(("created_at".into(), "DAY".into())),
            clustering: vec!["status".into()],
            rows: 1000,
            bytes: 1024,
            ..Default::default()
        };
        let b = TableInfo {
            r: TableRef::new("p", "prod", "orders"),
            kind: "TABLE".into(),
            fields: vec![req_id, addr_b, Field::new("total_usd", Ty::Numeric)],
            partition: Some(("created_at".into(), "MONTH".into())),
            clustering: vec!["status".into(), "country".into()],
            rows: 5000,
            bytes: 8192,
            ..Default::default()
        };
        let d = diff_tables(&a, &b);
        assert!(!d.is_schema_equal());
        assert!(d.field_changes.iter().any(|c| matches!(c, FieldChange::ModeChanged { path, from, to } if path == "id" && from == "NULLABLE" && to == "REQUIRED")));
        assert!(d.field_changes.iter().any(|c| matches!(c, FieldChange::Removed { path, .. } if path == "legacy")));
        assert!(d.field_changes.iter().any(|c| matches!(c, FieldChange::TypeChanged { path, from, to } if path == "address.zip" && from == "INT64" && to == "STRING")));
        assert!(d.field_changes.iter().any(|c| matches!(c, FieldChange::Added { path, .. } if path == "address.country")));
        assert!(d.field_changes.iter().any(|c| matches!(c, FieldChange::Added { path, .. } if path == "total_usd")));
        let txt = d.format_text();
        assert!(txt.contains("address.zip") && txt.contains("DAY") && txt.contains("MONTH"), "{txt}");
    }
}
