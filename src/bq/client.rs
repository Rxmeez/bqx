use super::auth::Auth;
use super::decode::{RowsPage, into_frame};
use super::types::*;
use crate::grid::frame::Frame;
use anyhow::{Context, Result, anyhow};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const BASE: &str = "https://bigquery.googleapis.com/bigquery/v2";
const UPLOAD_BASE: &str = "https://bigquery.googleapis.com/upload/bigquery/v2";

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    auth: Arc<Auth>,
}

/// Anything whose rows can be paged for free.
#[derive(Clone, Debug)]
pub enum Source {
    Job(JobId),
    Table(TableRef),
}

pub struct Started {
    pub job: JobId,
    pub first: Option<FirstPage>,
}

pub struct FirstPage {
    pub frame: Frame,
    pub total: u64,
    pub affected: Option<i64>,
}

/// How materializing query results into a destination table handles existing data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WriteDisposition {
    #[default]
    Empty,
    Truncate,
    Append,
}

impl WriteDisposition {
    pub const ALL: [Self; 3] = [Self::Empty, Self::Truncate, Self::Append];
    pub fn api(self) -> &'static str {
        match self {
            Self::Empty => "WRITE_EMPTY",
            Self::Truncate => "WRITE_TRUNCATE",
            Self::Append => "WRITE_APPEND",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Empty => "Create new",
            Self::Truncate => "Overwrite",
            Self::Append => "Append",
        }
    }
    pub fn next(self, step: isize) -> Self {
        let i = Self::ALL.iter().position(|x| *x == self).unwrap_or(0) as isize;
        Self::ALL[(i + step).rem_euclid(Self::ALL.len() as isize) as usize]
    }
}

#[derive(Clone, Default)]
pub struct RunOpts {
    pub params: Vec<Param>,
    pub location: Option<String>,
    pub max_bytes: Option<u64>,
    /// Marks the job as a step of the grid rather than a query of the user.
    pub slice: bool,
    /// Disables BigQuery's 24h query result cache (`useQueryCache: false`).
    pub no_cache: bool,
}

/// Percent-encodes a path segment. Legacy project ids look like `domain.com:id`.
fn seg(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b':' | b'$' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn params_json(ps: &[Param]) -> Value {
    ps.iter()
        .map(|p| {
            json!({"name": p.name, "parameterType": {"type": p.ty.sql()}, "parameterValue": {"value": p.value}})
        })
        .collect()
}

impl Client {
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("bqx/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(90))
            .pool_idle_timeout(Duration::from_secs(120))
            .http2_adaptive_window(true)
            .build()?;
        Ok(Self { auth: Arc::new(Auth::new(http.clone())), http })
    }

    async fn call(&self, method: Method, path: &str, query: &[(&str, String)], body: Option<&Value>) -> Result<bytes::Bytes> {
        let mut attempt = 0;
        loop {
            let token = self.auth.token().await?;
            let mut rq = self.http.request(method.clone(), format!("{BASE}/{path}")).bearer_auth(token).query(query);
            if let Some(b) = body {
                rq = rq.json(b);
            }
            attempt += 1;
            let (status, bytes) = match rq.send().await {
                Ok(r) => (r.status(), r.bytes().await?),
                Err(e) if attempt < 4 && (e.is_connect() || e.is_request()) => {
                    tokio::time::sleep(Duration::from_millis(200 << attempt)).await;
                    continue;
                }
                Err(e) => return Err(anyhow!("Network error: {}", e.without_url())),
            };
            if status.is_success() {
                return Ok(bytes);
            }
            let v: Value = serde_json::from_slice(&bytes).unwrap_or_default();
            let reason = v["error"]["errors"][0]["reason"].as_str().unwrap_or("");
            if status == StatusCode::UNAUTHORIZED && attempt == 1 {
                self.auth.invalidate().await;
                continue;
            }
            let retry = status.is_server_error() || matches!(reason, "rateLimitExceeded" | "backendError" | "jobRateLimitExceeded");
            if retry && attempt < 5 {
                tokio::time::sleep(Duration::from_millis(250 << attempt)).await;
                continue;
            }
            let msg = v["error"]["message"].as_str().map_or_else(|| format!("BigQuery returned {status}"), Into::into);
            return Err(anyhow!(msg));
        }
    }

    async fn json(&self, method: Method, path: &str, query: &[(&str, String)], body: Option<&Value>) -> Result<Value> {
        Ok(serde_json::from_slice(&self.call(method, path, query, body).await?)?)
    }

    /// Follows `nextPageToken`/`pageToken` until the list ends.
    async fn list(&self, path: &str, key: &str, query: &[(&str, String)]) -> Result<Vec<Value>> {
        let mut out = vec![];
        let mut token: Option<String> = None;
        loop {
            let mut q = query.to_vec();
            q.extend(token.take().map(|t| ("pageToken", t)));
            let mut v = self.json(Method::GET, path, &q, None).await?;
            if let Value::Array(a) = v[key].take() {
                out.extend(a);
            }
            match v["nextPageToken"].as_str() {
                Some(t) if !t.is_empty() => token = Some(t.into()),
                _ => return Ok(out),
            }
        }
    }

    pub async fn projects(&self) -> Result<Vec<String>> {
        let v = self.list("projects", "projects", &[("maxResults", "1000".into())]).await?;
        Ok(v.iter().map(|p| str_of(&p["id"])).collect())
    }

    pub async fn datasets(&self, project: &str) -> Result<Vec<Dataset>> {
        let path = format!("projects/{}/datasets", seg(project));
        let v = self.list(&path, "datasets", &[("maxResults", "1000".into())]).await?;
        Ok(v.iter()
            .map(|d| Dataset { id: str_of(&d["datasetReference"]["datasetId"]), location: str_of(&d["location"]) })
            .collect())
    }

    pub async fn dataset(&self, project: &str, dataset: &str) -> Result<Value> {
        self.json(Method::GET, &format!("projects/{}/datasets/{}", seg(project), seg(dataset)), &[], None).await
    }

    pub async fn tables(&self, project: &str, dataset: &str) -> Result<Vec<TableItem>> {
        let path = format!("projects/{}/datasets/{}/tables", seg(project), seg(dataset));
        let q = [
            ("maxResults", "1000".into()),
            ("fields", "nextPageToken,tables(tableReference/tableId,type,timePartitioning/field,timePartitioning/type)".into()),
        ];
        let v = self.list(&path, "tables", &q).await?;
        Ok(v.iter()
            .map(|t| TableItem {
                id: str_of(&t["tableReference"]["tableId"]),
                kind: str_of(&t["type"]),
                partition: t["timePartitioning"]["type"].as_str().map(Into::into),
                ..Default::default()
            })
            .collect())
    }

    /// Rows, bytes and last change of every table in some datasets of one
    /// location. `__TABLES__` is free, and the cap makes sure of it.
    pub async fn sizes(&self, billing: &str, project: &str, location: &str, datasets: &[String]) -> Result<Vec<(String, TableItem)>> {
        let one = |d: &String| format!("select dataset_id, table_id, type, row_count, size_bytes, last_modified_time from `{project}.{d}.__TABLES__`");
        let sql = datasets.iter().map(one).collect::<Vec<_>>().join("\nunion all\n");
        let o = RunOpts { params: vec![], location: Some(location.into()), max_bytes: Some(1), slice: true, no_cache: false };
        let s = self.start(billing, &sql, &o, 5000).await?;
        let mut p = match s.first {
            Some(p) => p,
            None => self.wait(&s.job, 5000).await?,
        };
        let have = p.frame.len as u64;
        if have < p.total {
            let fields = Arc::new(p.frame.fields.clone());
            p.frame.append(self.rows(&Source::Job(s.job), &fields, have, p.total - have).await?.0);
        }
        let f = p.frame;
        let n = |c: usize, r: usize| f.cols[c].num(r).unwrap_or(0.0) as i64;
        let kind = |k| match k {
            2 => "VIEW",
            3 => "EXTERNAL",
            4 => "MATERIALIZED_VIEW",
            _ => "TABLE",
        };
        Ok((0..f.len)
            .map(|r| {
                let i = TableItem { id: f.text(1, r), kind: kind(n(2, r)).into(), partition: None, rows: n(3, r), bytes: n(4, r), modified: n(5, r) };
                (f.text(0, r), i)
            })
            .collect())
    }

    pub async fn table(&self, r: &TableRef) -> Result<TableInfo> {
        let path = format!("projects/{}/datasets/{}/tables/{}", seg(&r.project), seg(&r.dataset), seg(&r.table));
        Ok(TableInfo::from_api(&self.json(Method::GET, &path, &[], None).await?))
    }

    pub async fn dry_run(&self, project: &str, sql: &str, o: &RunOpts) -> Result<DryRun> {
        let mut query = json!({"query": sql, "useLegacySql": false});
        if !o.params.is_empty() {
            query["parameterMode"] = "NAMED".into();
            query["queryParameters"] = params_json(&o.params);
        }
        let mut body = json!({"configuration": {"dryRun": true, "query": query}});
        if let Some(l) = &o.location {
            body["jobReference"] = json!({"projectId": project, "location": l});
        }
        let v = self.json(Method::POST, &format!("projects/{}/jobs", seg(project)), &[], Some(&body)).await?;
        let q = &v["statistics"]["query"];
        let accuracy = q["totalBytesProcessedAccuracy"].as_str().unwrap_or("PRECISE");
        let statement = str_of(&q["statementType"]);
        Ok(DryRun {
            unknown: matches!(accuracy, "LOWER_BOUND" | "UNKNOWN") || (matches!(statement.as_str(), "SCRIPT" | "CALL") && crate::sql::dynamic(sql)),
            bytes: num(&q["totalBytesProcessed"]).max(num(&v["statistics"]["totalBytesProcessed"])) as u64,
            precise: accuracy == "PRECISE",
            statement,
            fields: Field::from_api(&q["schema"]),
            tables: q["referencedTables"].as_array().map_or(vec![], |a| a.iter().map(TableRef::from_api).collect()),
            params: q["undeclaredQueryParameters"].as_array().map_or(vec![], |a| {
                a.iter()
                    .map(|p| (str_of(&p["name"]), Ty::parse(p["parameterType"]["type"].as_str().unwrap_or("STRING"))))
                    .collect()
            }),
        })
    }

    /// Starts a query through `jobs.query`, the lowest-latency path. Returns
    /// quickly either with the first page or with a job id to poll and cancel.
    pub async fn start(&self, project: &str, sql: &str, o: &RunOpts, page: u64) -> Result<Started> {
        let mut body = json!({
            "query": sql, "useLegacySql": false, "maxResults": page, "timeoutMs": 800,
            "requestId": request_id(), "formatOptions": {"useInt64Timestamp": true}, "labels": {"client": "bqx"},
        });
        if o.slice {
            body["labels"]["bqx"] = "slice".into();
        }
        if !o.params.is_empty() {
            body["parameterMode"] = "NAMED".into();
            body["queryParameters"] = params_json(&o.params);
        }
        if let Some(l) = &o.location {
            body["location"] = l.as_str().into();
        }
        if let Some(m) = o.max_bytes {
            body["maximumBytesBilled"] = m.to_string().into();
        }
        if o.no_cache {
            body["useQueryCache"] = false.into();
        }
        let b = self.call(Method::POST, &format!("projects/{}/queries", seg(project)), &[], Some(&body)).await?;
        parse_first(b, project).await
    }

    /// Long-polls until the job finishes, then returns the first page.
    pub async fn wait(&self, job: &JobId, page: u64) -> Result<FirstPage> {
        loop {
            let q = [
                ("location", job.location.clone()),
                ("maxResults", page.to_string()),
                ("timeoutMs", "20000".into()),
                ("formatOptions.useInt64Timestamp", "true".into()),
            ];
            let b = self.call(Method::GET, &format!("projects/{}/queries/{}", seg(&job.project), seg(&job.id)), &q, None).await?;
            if let Some(f) = parse_first(b, &job.project).await?.first {
                return Ok(f);
            }
        }
    }

    /// Fetches rows `[start, start+want)`. A response may hold fewer rows than
    /// asked for (10 MB cap), so this keeps going until the range is complete.
    pub async fn rows(&self, src: &Source, fields: &Arc<Vec<Field>>, start: u64, want: u64) -> Result<(Frame, u64)> {
        let mut out: Option<Frame> = None;
        let mut total = 0;
        loop {
            let have = out.as_ref().map_or(0, |f| f.len as u64);
            let mut q = vec![
                ("startIndex", (start + have).to_string()),
                ("maxResults", (want - have).to_string()),
                ("formatOptions.useInt64Timestamp", "true".into()),
            ];
            let path = match src {
                Source::Job(j) => {
                    q.push(("location", j.location.clone()));
                    q.push(("fields", "rows,totalRows,jobComplete".into()));
                    format!("projects/{}/queries/{}", seg(&j.project), seg(&j.id))
                }
                Source::Table(t) => format!("projects/{}/datasets/{}/tables/{}/data", seg(&t.project), seg(&t.dataset), seg(&t.table)),
            };
            let b = self.call(Method::GET, &path, &q, None).await?;
            let fields = fields.clone();
            let (frame, t) = tokio::task::spawn_blocking(move || -> Result<_> {
                let p: RowsPage = serde_json::from_slice(&b).context("Unexpected row format")?;
                Ok((into_frame(&fields, &p.rows), p.total_rows.and_then(|t| t.parse().ok()).unwrap_or(0)))
            })
            .await??;
            total = total.max(t);
            let got = frame.len as u64;
            match &mut out {
                Some(o) => o.append(frame),
                None => out = Some(frame),
            }
            let have = have + got;
            if got == 0 || have >= want || start + have >= total {
                return Ok((out.unwrap(), total));
            }
        }
    }

    pub async fn job(&self, j: &JobId) -> Result<Job> {
        let q = [("location", j.location.clone())];
        Ok(Job::from_api(&self.json(Method::GET, &format!("projects/{}/jobs/{}", seg(&j.project), seg(&j.id)), &q, None).await?))
    }

    pub async fn cancel(&self, j: &JobId) -> Result<()> {
        let q = [("location", j.location.clone())];
        self.call(Method::POST, &format!("projects/{}/jobs/{}/cancel", seg(&j.project), seg(&j.id)), &q, Some(&json!({}))).await?;
        Ok(())
    }

    /// Job history through `jobs.list`, which is free (unlike INFORMATION_SCHEMA.JOBS).
    pub async fn jobs(&self, project: &str, all: bool, page: Option<String>, max: u32) -> Result<(Vec<Job>, Option<String>)> {
        self.jobs_since(project, all, page, max, 0).await
    }

    /// `since` is a creation time in epoch milliseconds; 0 means no limit.
    pub async fn jobs_since(&self, project: &str, all: bool, page: Option<String>, max: u32, since: i64) -> Result<(Vec<Job>, Option<String>)> {
        let mut q = vec![
            ("minCreationTime", since.to_string()),
            ("projection", "full".to_string()),
            ("maxResults", max.to_string()),
            ("allUsers", all.to_string()),
            // Query plans dominate the payload; they are loaded per job on demand.
            (
                "fields",
                "nextPageToken,jobs(jobReference,state,errorResult,user_email,configuration(jobType,labels,query(query,maximumBytesBilled)),\
                 statistics(creationTime,startTime,endTime,totalBytesProcessed,totalSlotMs,\
                 query(statementType,totalBytesBilled,totalSlotMs,cacheHit,referencedTables)))"
                    .into(),
            ),
        ];
        q.extend(page.map(|p| ("pageToken", p)));
        let v = self.json(Method::GET, &format!("projects/{}/jobs", seg(project)), &q, None).await?;
        let jobs = v["jobs"].as_array().map_or(vec![], |a| a.iter().map(Job::from_api).collect());
        Ok((jobs, v["nextPageToken"].as_str().filter(|s| !s.is_empty()).map(Into::into)))
    }

    /// Lists child jobs of a multi-statement SCRIPT job (free API), in execution order.
    pub async fn child_jobs(&self, project: &str, parent_job_id: &str) -> Result<Vec<Job>> {
        let q = [
            ("parentJobId", parent_job_id.to_string()),
            ("projection", "full".to_string()),
            ("maxResults", "200".to_string()),
        ];
        let v = self.json(Method::GET, &format!("projects/{}/jobs", seg(project)), &q, None).await?;
        let mut jobs: Vec<Job> = v["jobs"].as_array().map_or(vec![], |a| a.iter().map(Job::from_api).collect());
        jobs.sort_by_key(|j| (j.created, j.started));
        Ok(jobs)
    }

    /// Materializes `sql` into `dest` with the chosen write disposition and waits for completion.
    pub async fn materialize(&self, billing: &str, sql: &str, dest: &TableRef, disp: WriteDisposition, o: &RunOpts) -> Result<Job> {
        let mut query = json!({
            "query": sql,
            "useLegacySql": false,
            "destinationTable": {
                "projectId": dest.project,
                "datasetId": dest.dataset,
                "tableId": dest.table,
            },
            "writeDisposition": disp.api(),
            "createDisposition": "CREATE_IF_NEEDED",
        });
        if !o.params.is_empty() {
            query["parameterMode"] = "NAMED".into();
            query["queryParameters"] = params_json(&o.params);
        }
        if let Some(m) = o.max_bytes {
            query["maximumBytesBilled"] = m.to_string().into();
        }
        if o.no_cache {
            query["useQueryCache"] = false.into();
        }
        let mut body = json!({
            "configuration": {
                "query": query,
                "labels": {"client": "bqx"},
            }
        });
        if let Some(l) = &o.location {
            body["jobReference"] = json!({"projectId": billing, "location": l});
        }
        let v = self.json(Method::POST, &format!("projects/{}/jobs", seg(billing)), &[], Some(&body)).await?;
        let mut job = Job::from_api(&v);
        if let Some(e) = &job.error {
            return Err(anyhow!("{e}"));
        }
        while job.running() {
            tokio::time::sleep(Duration::from_millis(600)).await;
            job = self.job(&job.id).await?;
        }
        if let Some(e) = &job.error {
            return Err(anyhow!("{e}"));
        }
        Ok(job)
    }

    /// Loads a local Parquet, CSV, TSV, or JSONL file into `dest` via BigQuery
    /// multipart upload (`uploadType=multipart`) and waits for completion.
    pub async fn load_file(
        &self,
        billing: &str,
        dest: &TableRef,
        path: &std::path::Path,
        disp: WriteDisposition,
        skip_leading_rows: Option<u32>,
        location: Option<&str>,
    ) -> Result<Job> {
        let (source_format, field_delim) = load_format_for(path)?;
        let file_bytes = tokio::fs::read(path).await.with_context(|| format!("Could not read {}", path.display()))?;
        let mut load_cfg = json!({
            "destinationTable": {
                "projectId": dest.project,
                "datasetId": dest.dataset,
                "tableId": dest.table,
            },
            "sourceFormat": source_format,
            "writeDisposition": disp.api(),
            "createDisposition": "CREATE_IF_NEEDED",
        });
        if source_format != "PARQUET" {
            load_cfg["autodetect"] = true.into();
        }
        if let Some(delim) = field_delim {
            load_cfg["fieldDelimiter"] = delim.into();
        }
        if let Some(skip) = skip_leading_rows
            && source_format == "CSV"
        {
            load_cfg["skipLeadingRows"] = skip.into();
        }
        let mut meta = json!({
            "configuration": {
                "load": load_cfg,
                "labels": {"client": "bqx"},
            }
        });
        if let Some(l) = location {
            meta["jobReference"] = json!({"projectId": billing, "location": l});
        }
        let boundary = format!("bqx_load_{}", request_id());
        let body = build_multipart(&boundary, &meta, &file_bytes);
        let url = format!("{UPLOAD_BASE}/projects/{}/jobs?uploadType=multipart", seg(billing));

        let mut attempt = 0;
        let v: Value = loop {
            let token = self.auth.token().await?;
            attempt += 1;
            let resp = self
                .http
                .post(&url)
                .bearer_auth(token)
                .header(reqwest::header::CONTENT_TYPE, format!("multipart/related; boundary={boundary}"))
                .body(body.clone())
                .send()
                .await
                .map_err(|e| anyhow!("Upload error: {}", e.without_url()))?;
            let status = resp.status();
            let raw = resp.bytes().await?;
            if status.is_success() {
                break serde_json::from_slice(&raw)?;
            }
            if status == StatusCode::UNAUTHORIZED && attempt == 1 {
                self.auth.invalidate().await;
                continue;
            }
            let err_v: Value = serde_json::from_slice(&raw).unwrap_or_default();
            let msg = err_v["error"]["message"].as_str().map_or_else(|| format!("BigQuery load returned {status}"), Into::into);
            return Err(anyhow!(msg));
        };

        let mut job = Job::from_api(&v);
        if let Some(e) = &job.error {
            return Err(anyhow!("{e}"));
        }
        while job.running() {
            tokio::time::sleep(Duration::from_millis(600)).await;
            job = self.job(&job.id).await?;
        }
        if let Some(e) = &job.error {
            return Err(anyhow!("{e}"));
        }
        Ok(job)
    }

    /// Streams rows of `table` via the BigQuery Storage Read API (Arrow IPC over gRPC).
    pub async fn read_table_storage(
        &self,
        billing: &str,
        table: &TableRef,
        selected_fields: &[String],
        limit: Option<u64>,
        on_batch: impl FnMut(Frame) -> Result<()>,
    ) -> Result<u64> {
        super::storage::read_table(&self.http, &self.auth, billing, table, selected_fields, limit, on_batch).await
    }

    /// Streams raw Arrow `RecordBatch`es of `table` via the BigQuery Storage Read API
    /// (zero-copy fast path for Parquet exports).
    pub async fn read_table_storage_batches(
        &self,
        billing: &str,
        table: &TableRef,
        selected_fields: &[String],
        limit: Option<u64>,
        on_batch: impl FnMut(Arc<arrow_schema::Schema>, arrow_array::RecordBatch) -> Result<()>,
    ) -> Result<u64> {
        super::storage::read_table_batches(&self.http, &self.auth, billing, table, selected_fields, limit, on_batch).await
    }
}

async fn parse_first(b: bytes::Bytes, project: &str) -> Result<Started> {
    let project = project.to_string();
    tokio::task::spawn_blocking(move || {
        let p: RowsPage = serde_json::from_slice(&b).context("Unexpected query response")?;
        let r = p.job_reference.unwrap_or_default();
        let job = JobId { project, id: str_of(&r["jobId"]), location: str_of(&r["location"]) };
        let first = (p.job_complete == Some(true)).then(|| {
            let fields = Field::from_api(&p.schema.unwrap_or_default());
            FirstPage {
                frame: into_frame(&fields, &p.rows),
                total: p.total_rows.and_then(|t| t.parse().ok()).unwrap_or(0),
                affected: p.num_dml_affected_rows.and_then(|t| t.parse().ok()),
            }
        });
        Ok(Started { job, first })
    })
    .await?
}

/// Makes retries of `jobs.query` idempotent: a repeated id never runs twice.
fn request_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let r = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    format!("bqx-{:016x}{:016x}", r(), r())
}

pub fn load_format_for(path: &std::path::Path) -> Result<(&'static str, Option<&'static str>)> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "parquet" | "pq" => Ok(("PARQUET", None)),
        "jsonl" | "ndjson" | "json" => Ok(("NEWLINE_DELIMITED_JSON", None)),
        "csv" => Ok(("CSV", None)),
        "tsv" => Ok(("CSV", Some("\t"))),
        other => anyhow::bail!("Unsupported load file format '.{other}'. Use .parquet, .csv, .tsv, or .jsonl"),
    }
}

pub fn build_multipart(boundary: &str, meta: &Value, payload: &[u8]) -> Vec<u8> {
    let meta_bytes = serde_json::to_vec(meta).unwrap_or_default();
    let mut out = Vec::with_capacity(meta_bytes.len() + payload.len() + 180);
    out.extend_from_slice(format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n").as_bytes());
    out.extend_from_slice(&meta_bytes);
    out.extend_from_slice(format!("\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_load_formats_and_builds_multipart() {
        assert_eq!(load_format_for(std::path::Path::new("a.parquet")).unwrap(), ("PARQUET", None));
        assert_eq!(load_format_for(std::path::Path::new("a.jsonl")).unwrap(), ("NEWLINE_DELIMITED_JSON", None));
        assert_eq!(load_format_for(std::path::Path::new("a.csv")).unwrap(), ("CSV", None));
        assert_eq!(load_format_for(std::path::Path::new("a.tsv")).unwrap(), ("CSV", Some("\t")));
        assert!(load_format_for(std::path::Path::new("a.xlsx")).is_err());

        let body = build_multipart("bnd", &json!({"a": 1}), b"hello");
        let s = String::from_utf8(body).unwrap();
        assert!(s.starts_with("--bnd\r\nContent-Type: application/json") && s.contains("hello\r\n--bnd--\r\n"));
    }
}
