use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ty {
    String,
    Int,
    Float,
    Bool,
    Timestamp,
    Date,
    Datetime,
    Time,
    Numeric,
    BigNumeric,
    Bytes,
    Json,
    Geography,
    Interval,
    Range,
    Record,
}

impl Ty {
    /// Whether typed text can be a value of this type; doubts are BigQuery's to settle.
    pub fn accepts(self, v: &str) -> bool {
        let v = v.trim();
        match self {
            Self::Int => v.parse::<i64>().is_ok(),
            Self::Float | Self::Numeric | Self::BigNumeric => v.parse::<f64>().is_ok(),
            Self::Bool => ["true", "false"].iter().any(|b| v.eq_ignore_ascii_case(b)),
            Self::Date => chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok(),
            _ => true,
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "INTEGER" | "INT64" => Self::Int,
            "FLOAT" | "FLOAT64" => Self::Float,
            "BOOLEAN" | "BOOL" => Self::Bool,
            "TIMESTAMP" => Self::Timestamp,
            "DATE" => Self::Date,
            "DATETIME" => Self::Datetime,
            "TIME" => Self::Time,
            "NUMERIC" => Self::Numeric,
            "BIGNUMERIC" => Self::BigNumeric,
            "BYTES" => Self::Bytes,
            "JSON" => Self::Json,
            "GEOGRAPHY" => Self::Geography,
            "INTERVAL" => Self::Interval,
            "RANGE" => Self::Range,
            "RECORD" | "STRUCT" => Self::Record,
            _ => Self::String,
        }
    }

    /// GoogleSQL name, as used in casts and query parameters.
    pub fn sql(self) -> &'static str {
        match self {
            Self::String => "STRING",
            Self::Int => "INT64",
            Self::Float => "FLOAT64",
            Self::Bool => "BOOL",
            Self::Timestamp => "TIMESTAMP",
            Self::Date => "DATE",
            Self::Datetime => "DATETIME",
            Self::Time => "TIME",
            Self::Numeric => "NUMERIC",
            Self::BigNumeric => "BIGNUMERIC",
            Self::Bytes => "BYTES",
            Self::Json => "JSON",
            Self::Geography => "GEOGRAPHY",
            Self::Interval => "INTERVAL",
            Self::Range => "RANGE",
            Self::Record => "STRUCT",
        }
    }

    pub fn numeric(self) -> bool {
        matches!(self, Self::Int | Self::Float | Self::Numeric | Self::BigNumeric)
    }

    pub fn temporal(self) -> bool {
        matches!(self, Self::Timestamp | Self::Date | Self::Datetime | Self::Time)
    }
}

/// How a number of bqx's own sheets is written. Query columns have none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unit {
    #[default]
    Plain,
    Bytes,
    Count,
    Ago,
    /// What happened to a row: added, removed, changed or same.
    Change,
}

impl Unit {
    pub fn write(self, n: f64) -> Option<String> {
        Some(match self {
            Self::Plain | Self::Change => return None,
            Self::Bytes | Self::Count if n == 0.0 => "–".into(),
            Self::Bytes => crate::util::bytes(n as u64),
            Self::Count => crate::util::count(n as u64),
            Self::Ago => crate::util::ago(n as i64 / 1000),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub ty: Ty,
    pub repeated: bool,
    pub required: bool,
    pub description: String,
    pub fields: Vec<Field>,
    #[serde(skip)]
    pub unit: Unit,
}

impl Field {
    pub fn new(name: &str, ty: Ty) -> Self {
        Self { name: name.into(), ty, repeated: false, required: false, description: String::new(), fields: vec![], unit: Unit::Plain }
    }

    pub fn from_api(v: &Value) -> Vec<Self> {
        v["fields"].as_array().map_or(vec![], |a| {
            a.iter()
                .map(|f| Self {
                    name: str_of(&f["name"]),
                    ty: Ty::parse(f["type"].as_str().unwrap_or("STRING")),
                    repeated: f["mode"] == "REPEATED",
                    required: f["mode"] == "REQUIRED",
                    description: str_of(&f["description"]),
                    fields: Self::from_api(f),
                    unit: Unit::Plain,
                })
                .collect()
        })
    }

    pub fn type_label(&self) -> String {
        if self.repeated { format!("ARRAY<{}>", self.ty.sql()) } else { self.ty.sql().into() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TableRef {
    pub project: String,
    pub dataset: String,
    pub table: String,
}

impl TableRef {
    pub fn new(p: &str, d: &str, t: &str) -> Self {
        Self { project: p.into(), dataset: d.into(), table: t.into() }
    }
    pub fn from_api(v: &Value) -> Self {
        Self { project: str_of(&v["projectId"]), dataset: str_of(&v["datasetId"]), table: str_of(&v["tableId"]) }
    }
    pub fn full(&self) -> String {
        format!("{}.{}.{}", self.project, self.dataset, self.table)
    }
    /// Shortest unambiguous quoted name when `current` is the billing project.
    pub fn sql(&self, current: &str) -> String {
        if self.project == current {
            format!("`{}.{}`", self.dataset, self.table)
        } else {
            format!("`{}`", self.full())
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Dataset {
    pub id: String,
    pub location: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TableItem {
    pub id: String,
    pub kind: String,
    pub partition: Option<String>,
    /// From `__TABLES__`; zero while unknown.
    #[serde(default)]
    pub rows: i64,
    #[serde(default)]
    pub bytes: i64,
    /// Epoch milliseconds.
    #[serde(default)]
    pub modified: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TableInfo {
    pub r: TableRef,
    pub kind: String,
    pub fields: Vec<Field>,
    pub description: String,
    pub location: String,
    pub rows: u64,
    pub bytes: u64,
    pub long_term_bytes: u64,
    pub physical_bytes: u64,
    pub created: i64,
    pub modified: i64,
    pub expires: i64,
    /// `(column, granularity)`; column is `_PARTITIONTIME` for ingestion time.
    pub partition: Option<(String, String)>,
    pub require_filter: bool,
    pub partitions: u64,
    pub clustering: Vec<String>,
    pub labels: Vec<(String, String)>,
    pub view_sql: Option<String>,
    pub primary_key: Vec<String>,
    pub streaming_rows: u64,
}

impl TableInfo {
    pub fn from_api(v: &Value) -> Self {
        let tp = &v["timePartitioning"];
        let rp = &v["rangePartitioning"];
        let partition = if tp.is_object() {
            Some((tp["field"].as_str().unwrap_or("_PARTITIONTIME").into(), tp["type"].as_str().unwrap_or("DAY").into()))
        } else {
            rp["field"].as_str().map(|f| (f.to_string(), "RANGE".to_string()))
        };
        let strs = |v: &Value| v.as_array().map_or(vec![], |a| a.iter().map(str_of).collect::<Vec<_>>());
        Self {
            r: TableRef::from_api(&v["tableReference"]),
            kind: str_of(&v["type"]),
            fields: Field::from_api(&v["schema"]),
            description: str_of(&v["description"]),
            location: str_of(&v["location"]),
            rows: num(&v["numRows"]) as u64,
            bytes: num(&v["numBytes"]) as u64,
            long_term_bytes: num(&v["numLongTermBytes"]) as u64,
            physical_bytes: num(&v["numTotalPhysicalBytes"]) as u64,
            created: num(&v["creationTime"]),
            modified: num(&v["lastModifiedTime"]),
            expires: num(&v["expirationTime"]),
            partition,
            require_filter: v["requirePartitionFilter"] == true || tp["requirePartitionFilter"] == true,
            partitions: num(&v["numPartitions"]) as u64,
            clustering: strs(&v["clustering"]["fields"]),
            labels: v["labels"].as_object().map_or(vec![], |m| m.iter().map(|(k, v)| (k.clone(), str_of(v))).collect()),
            view_sql: v["view"]["query"].as_str().or(v["materializedView"]["query"].as_str()).map(Into::into),
            primary_key: strs(&v["tableConstraints"]["primaryKey"]["columns"]),
            streaming_rows: num(&v["streamingBuffer"]["estimatedRows"]) as u64,
        }
    }

    /// Views, external tables and models have no storage to read directly.
    pub fn previewable(&self) -> bool {
        matches!(self.kind.as_str(), "TABLE" | "SNAPSHOT" | "CLONE" | "MATERIALIZED_VIEW")
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct JobId {
    pub project: String,
    pub id: String,
    pub location: String,
}

#[derive(Clone, Debug, Default)]
pub struct Stage {
    pub name: String,
    pub status: String,
    pub start: i64,
    pub end: i64,
    pub slot_ms: i64,
    pub read: i64,
    pub written: i64,
    pub spilled: i64,
    pub shuffle_bytes: i64,
    pub compute_ms_avg: i64,
    pub compute_ms_max: i64,
    pub done: i64,
    pub total: i64,
    pub steps: Vec<String>,
}

/// Automated performance bottleneck diagnosed from a BigQuery query plan stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanIssue {
    pub stage: String,
    pub severity: &'static str,
    pub summary: String,
}

#[derive(Clone, Debug, Default)]
pub struct Job {
    pub id: JobId,
    pub kind: String,
    pub statement: String,
    pub state: String,
    pub user: String,
    pub sql: String,
    pub error: Option<String>,
    pub created: i64,
    pub started: i64,
    pub ended: i64,
    pub bytes: i64,
    pub billed: i64,
    pub slot_ms: i64,
    pub cache_hit: bool,
    pub tables: Vec<TableRef>,
    /// Where the answer is stored.
    pub dest: Option<TableRef>,
    /// Run by bqx to filter or summarise a grid, so not worth remembering.
    pub slice: bool,
    /// True when BigQuery job labels show it was executed by `bqx` (`client=bqx` or `app=bqx`).
    pub from_bqx: bool,
    /// Number of child jobs spawned by a multi-statement SCRIPT.
    pub num_child_jobs: i64,
    pub stages: Vec<Stage>,
}

impl Job {
    /// Not worth searching for: dbt and similar tools tag their queries with a
    /// JSON comment, and would drown the ones a person wrote.
    pub fn generated(&self) -> bool {
        self.slice || self.kind != "QUERY" || self.sql.trim().is_empty() || self.sql.len() > 60_000 || self.sql.trim_start().starts_with("/* {")
    }

    pub fn from_api(v: &Value) -> Self {
        let s = &v["statistics"];
        let q = &s["query"];
        let c = &v["configuration"];
        let r = &v["jobReference"];
        // jobs.list puts the error at the top level, jobs.get inside `status`.
        let err = v["errorResult"]["message"].as_str().or(v["status"]["errorResult"]["message"].as_str());
        Self {
            id: JobId { project: str_of(&r["projectId"]), id: str_of(&r["jobId"]), location: str_of(&r["location"]) },
            kind: str_of(&c["jobType"]),
            statement: str_of(&q["statementType"]),
            state: v["status"]["state"].as_str().or(v["state"].as_str()).unwrap_or("").into(),
            user: str_of(&v["user_email"]),
            sql: str_of(&c["query"]["query"]),
            error: err.map(Into::into),
            created: num(&s["creationTime"]),
            started: num(&s["startTime"]),
            ended: num(&s["endTime"]),
            bytes: num(&s["totalBytesProcessed"]),
            billed: num(&q["totalBytesBilled"]),
            slot_ms: num(&q["totalSlotMs"]).max(num(&s["totalSlotMs"])),
            cache_hit: q["cacheHit"] == true,
            tables: q["referencedTables"].as_array().map_or(vec![], |a| a.iter().map(TableRef::from_api).collect()),
            dest: c["query"]["destinationTable"].is_object().then(|| TableRef::from_api(&c["query"]["destinationTable"])),
            // `model_check` allows its queries one byte, which nobody else does.
            slice: c["labels"]["bqx"] == "slice" || c["query"]["maximumBytesBilled"] == "1",
            from_bqx: c["labels"]["client"] == "bqx" || c["labels"]["app"] == "bqx" || c["labels"]["bqx"] == "slice",
            num_child_jobs: num(&s["numChildJobs"]),
            stages: q["queryPlan"].as_array().map_or(vec![], |a| a.iter().map(Stage::from_api).collect()),
        }
    }

    pub fn elapsed(&self) -> i64 {
        let start = if self.started > 0 { self.started } else { self.created };
        if self.ended > 0 { self.ended - start } else { crate::util::now_ms() - start }
    }

    pub fn running(&self) -> bool {
        self.state != "DONE"
    }

    /// Diagnoses common BigQuery execution bottlenecks (skew, shuffle spill,
    /// row explosion, heavy shuffle) from the job's `queryPlan` stages.
    pub fn diagnose(&self) -> Vec<PlanIssue> {
        let mut issues = vec![];
        for s in &self.stages {
            if s.spilled > 0 {
                issues.push(PlanIssue {
                    stage: s.name.clone(),
                    severity: "spill",
                    summary: format!(
                        "{}: spilled {} to disk — filter earlier or project fewer columns before JOIN/GROUP BY",
                        s.name,
                        crate::util::bytes(s.spilled as u64)
                    ),
                });
            }
            if s.compute_ms_max >= 1_000 && s.compute_ms_avg > 0 && s.compute_ms_max >= s.compute_ms_avg * 5 {
                let ratio = s.compute_ms_max as f64 / s.compute_ms_avg as f64;
                issues.push(PlanIssue {
                    stage: s.name.clone(),
                    severity: "skew",
                    summary: format!(
                        "{}: compute skew ({ratio:.1}x max/avg: {} vs {}) — likely hot JOIN or GROUP BY key",
                        s.name,
                        crate::util::duration(s.compute_ms_max),
                        crate::util::duration(s.compute_ms_avg)
                    ),
                });
            }
            if s.read > 0 && s.written > s.read.saturating_mul(10) && s.written > 100_000 {
                issues.push(PlanIssue {
                    stage: s.name.clone(),
                    severity: "explosion",
                    summary: format!(
                        "{}: row explosion ({} → {} rows) — check for CROSS JOIN or many-to-many JOIN",
                        s.name,
                        crate::util::short_count(s.read as u64),
                        crate::util::short_count(s.written as u64)
                    ),
                });
            }
            if s.shuffle_bytes >= (512 << 20) && s.spilled == 0 {
                issues.push(PlanIssue {
                    stage: s.name.clone(),
                    severity: "shuffle",
                    summary: format!(
                        "{}: shuffled {} across slots — prune unused columns before joining",
                        s.name,
                        crate::util::bytes(s.shuffle_bytes as u64)
                    ),
                });
            }
        }
        issues
    }
}

impl Stage {
    pub fn complete(&self) -> bool {
        self.status == "COMPLETE"
    }

    pub fn has_issue(&self) -> bool {
        self.spilled > 0
            || (self.compute_ms_max >= 1_000 && self.compute_ms_avg > 0 && self.compute_ms_max >= self.compute_ms_avg * 5)
            || (self.read > 0 && self.written > self.read.saturating_mul(10) && self.written > 100_000)
            || self.shuffle_bytes >= (512 << 20)
    }

    fn from_api(v: &Value) -> Self {
        let steps = v["steps"].as_array().map_or(vec![], |a| {
            a.iter()
                .map(|s| {
                    let sub: Vec<_> = s["substeps"].as_array().into_iter().flatten().map(str_of).collect();
                    format!("{} {}", str_of(&s["kind"]), sub.join("; "))
                })
                .collect()
        });
        Self {
            name: str_of(&v["name"]),
            status: str_of(&v["status"]),
            start: num(&v["startMs"]),
            end: num(&v["endMs"]),
            slot_ms: num(&v["slotMs"]),
            read: num(&v["recordsRead"]),
            written: num(&v["recordsWritten"]),
            spilled: num(&v["shuffleOutputBytesSpilled"]),
            shuffle_bytes: num(&v["shuffleOutputBytes"]),
            compute_ms_avg: num(&v["computeMsAvg"]),
            compute_ms_max: num(&v["computeMsMax"]),
            done: num(&v["completedParallelInputs"]),
            total: num(&v["parallelInputs"]),
            steps,
        }
    }
}

/// What a dry run tells us before a cent is spent.
#[derive(Clone, Debug, Default)]
pub struct DryRun {
    pub bytes: u64,
    /// False when BigQuery only knows a lower or upper bound (scripts, ML, external).
    pub precise: bool,
    /// `bytes` may leave part of the work out, so it is no price at all.
    pub unknown: bool,
    pub statement: String,
    pub fields: Vec<Field>,
    pub tables: Vec<TableRef>,
    /// `@name` parameters used but not supplied, with inferred types.
    pub params: Vec<(String, Ty)>,
}

/// A value for a named query parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub name: String,
    pub ty: Ty,
    pub value: String,
}

pub fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// int64 fields arrive as JSON strings; tolerate plain numbers too.
pub fn num(v: &Value) -> i64 {
    v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0)
}
