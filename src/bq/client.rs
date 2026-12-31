use super::auth::Auth;
use super::decode::{decode_first_page, decode_rows_page};
use super::types::*;
use crate::grid::frame::Frame;
use anyhow::{Context, Result, anyhow};
use futures::{StreamExt, stream::FuturesUnordered};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const BASE: &str = "https://bigquery.googleapis.com/bigquery/v2";
const UPLOAD_BASE: &str = "https://bigquery.googleapis.com/upload/bigquery/v2";
/// BigQuery multipart uploads cap at 5 MB; stream via resumable upload above 4 MB.
const RESUMABLE_THRESHOLD: u64 = 4 << 20;

/// Sanitizes a string for BigQuery job labels (lowercase ASCII letters, digits, `-`, `_`, max 63 chars).
pub fn label_value(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(63)
        .collect()
}

/// Standard BigQuery job labels attached to every `bqx` job for cost & job discovery.
pub fn job_labels(slice: bool) -> Value {
    let mut m = json!({
        "client": "bqx",
        "app": "bqx",
        "app_version": label_value(env!("CARGO_PKG_VERSION")),
    });
    if slice {
        m["bqx"] = "slice".into();
    }
    m
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct LineageView {
    pub table: String,
    pub snippet: String,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct LineageQuery {
    pub runs: usize,
    pub bytes_billed: u64,
    pub sample_sql: String,
    pub users: Vec<String>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct TableLineage {
    pub table: String,
    pub kind: String,
    pub upstream_tables: Vec<String>,
    pub downstream_views: Vec<LineageView>,
    pub frequent_queries: Vec<LineageQuery>,
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    /// Lazily built for Storage Read API streams and uploads, which may take any time.
    stream_http: Arc<OnceLock<reqwest::Client>>,
    auth: Arc<Auth>,
    base: String,
    upload_base: String,
    storage_base: String,
    resumable_threshold: u64,
    /// Where jobs put their answers, by job id.
    stored: Arc<Mutex<HashMap<String, TableRef>>>,
}

/// Where a page starts, its rows with the number of all rows, and whether it is the last.
pub type Page = (u64, Result<(Frame, u64)>, bool);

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
            // Support typed NULL when non-STRING parameter has empty value (e.g. dashboard "All" filter),
            // and comma-separated ARRAY<T> parameters when value starts with `[` or ends with `]`.
            if p.value.is_empty() && p.ty != Ty::String {
                json!({
                    "name": p.name,
                    "parameterType": {"type": p.ty.sql()},
                    "parameterValue": {"value": Value::Null}
                })
            } else if let Some(inner) = p.value.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                let items: Vec<Value> = inner
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| json!({"value": s.trim_matches('"').trim_matches('\'')}))
                    .collect();
                json!({
                    "name": p.name,
                    "parameterType": {"type": "ARRAY", "arrayType": {"type": p.ty.sql()}},
                    "parameterValue": {"arrayValues": items}
                })
            } else {
                json!({"name": p.name, "parameterType": {"type": p.ty.sql()}, "parameterValue": {"value": p.value}})
            }
        })
        .collect()
}

/// The clients for API calls and for streams and uploads. The windows are fixed
/// because hyper's adaptive ones start at 64 KB on every connection, and large
/// answers then wait several round trips for them to open. A connection that is
/// silent under a request has to answer a ping: after a laptop slept or changed
/// its network, requests would otherwise keep going into the dead connection
/// until each has timed out. BigQuery holds a long poll for 20 seconds, so a
/// healthy one is never pinged; servers may refuse clients that ping a lot.
/// `second` is shorter in tests.
fn http_common(second: Duration, pong: u32, tweak: fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    // Google's BigQuery REST frontend requires both `Accept-Encoding: gzip`
    // (sent by reqwest's `gzip` feature) and `gzip` in `User-Agent` to compress responses.
    tweak(reqwest::Client::builder())
        .user_agent(concat!("bqx/", env!("CARGO_PKG_VERSION"), " (gzip)"))
        .pool_idle_timeout(second * 120)
        .http2_initial_stream_window_size(8 << 20)
        .http2_initial_connection_window_size(16 << 20)
        .http2_keep_alive_interval(second * 25)
        .http2_keep_alive_timeout(second * pong)
}

fn call_http_client(second: Duration, tweak: fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder) -> Result<reqwest::Client> {
    Ok(http_common(second, 10, tweak).connect_timeout(second * 10).timeout(second * 90).build()?)
}

fn stream_http_client(second: Duration, tweak: fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder) -> Result<reqwest::Client> {
    // These may take any time. A read timeout would limit uploads too, because
    // reqwest counts it from their start. On a slow line a ping waits behind
    // the megabytes on their way.
    Ok(http_common(second, 60, tweak).connect_timeout(second * 15).build()?)
}

#[cfg(test)]
fn http_clients(second: Duration, tweak: fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder) -> Result<(reqwest::Client, reqwest::Client)> {
    Ok((call_http_client(second, tweak)?, stream_http_client(second, tweak)?))
}

impl Client {
    /// Shares its access token with other runs of bqx (see `Auth::sharing`).
    pub fn new() -> Result<Self> {
        Self::open(true)
    }

    /// Asks for a token of its own, which tells whether the login still works.
    pub fn live_check() -> Result<Self> {
        Self::open(false)
    }

    fn stream_client(&self) -> &reqwest::Client {
        self.stream_http
            .get_or_init(|| stream_http_client(Duration::from_secs(1), |b| b).unwrap_or_else(|_| self.http.clone()))
    }

    fn open(share_token: bool) -> Result<Self> {
        // No test reaches Google with the login of whoever runs it: nothing
        // listens there. Only checks that name a project are meant to.
        #[cfg(test)]
        if std::env::var_os("BQX_PROJECT").is_none() {
            return Ok(Self::with_mock("http://127.0.0.1:9", vec![], 0));
        }
        let http = call_http_client(Duration::from_secs(1), |b| b)?;
        let auth = Auth::new(http.clone());
        Ok(Self {
            auth: Arc::new(if share_token { auth.sharing() } else { auth }),
            http,
            stream_http: Arc::new(OnceLock::new()),
            base: BASE.into(),
            upload_base: UPLOAD_BASE.into(),
            storage_base: super::storage::ENDPOINT.into(),
            resumable_threshold: RESUMABLE_THRESHOLD,
            stored: Default::default(),
        })
    }

    #[cfg(test)]
    pub fn with_mock(base: &str, tokens: Vec<&str>, resumable_threshold: u64) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            auth: Arc::new(Auth::mock(http.clone(), tokens)),
            stream_http: Arc::new(OnceLock::from(http.clone())),
            http,
            base: format!("{base}/bigquery/v2"),
            upload_base: format!("{base}/upload/bigquery/v2"),
            storage_base: base.into(),
            resumable_threshold,
            stored: Default::default(),
        }
    }

    async fn call(&self, method: Method, path: &str, query: &[(&str, String)], body: Option<&Value>) -> Result<bytes::Bytes> {
        let mut attempt = 0u32;
        loop {
            let token = self.auth.token().await?;
            let mut rq = self.http.request(method.clone(), format!("{}/{path}", self.base)).bearer_auth(&token).query(query);
            if let Some(qp) = self.auth.quota_project() {
                rq = rq.header("X-Goog-User-Project", qp);
            }
            if let Some(b) = body {
                rq = rq.json(b);
            }
            attempt += 1;
            let (status, retry_after, bytes) = match rq.send().await {
                Ok(r) => {
                    let st = r.status();
                    let ra = r
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .map(|s| Duration::from_secs(s.min(30)));
                    match r.bytes().await {
                        Ok(b) => (st, ra, b),
                        Err(_) if attempt < 4 && method == Method::GET => {
                            tokio::time::sleep(backoff_delay(attempt, None)).await;
                            continue;
                        }
                        Err(e) => return Err(anyhow!("Network read error: {}", e.without_url())),
                    }
                }
                Err(e) if attempt < 4 && (e.is_connect() || e.is_request() || (method == Method::GET && e.is_timeout())) => {
                    tokio::time::sleep(backoff_delay(attempt, None)).await;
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
                self.auth.invalidate(&token).await;
                continue;
            }
            let retry = status.is_server_error()
                || status == StatusCode::TOO_MANY_REQUESTS
                || matches!(reason, "rateLimitExceeded" | "userRateLimitExceeded" | "quotaExceeded" | "backendError" | "jobRateLimitExceeded");
            if retry && attempt < 5 {
                tokio::time::sleep(backoff_delay(attempt, retry_after)).await;
                continue;
            }
            let msg = v["error"]["message"].as_str().map_or_else(|| format!("BigQuery returned {status}"), Into::into);
            return Err(anyhow!(msg));
        }
    }

    async fn json(&self, method: Method, path: &str, query: &[(&str, String)], body: Option<&Value>) -> Result<Value> {
        Ok(serde_json::from_slice(&self.call(method, path, query, body).await?)?)
    }

    /// Follows `nextPageToken`/`pageToken` until the list ends or `limit` items are collected.
    async fn list(&self, path: &str, key: &str, query: &[(&str, String)], limit: Option<usize>) -> Result<Vec<Value>> {
        let mut out = vec![];
        let mut token: Option<String> = None;
        loop {
            let mut q = query.to_vec();
            q.extend(token.take().map(|t| ("pageToken", t)));
            let mut v = self.json(Method::GET, path, &q, None).await?;
            if let Value::Array(a) = v[key].take() {
                out.extend(a);
            }
            if let Some(lim) = limit
                && out.len() >= lim
            {
                out.truncate(lim);
                return Ok(out);
            }
            match v["nextPageToken"].as_str() {
                Some(t) if !t.is_empty() => token = Some(t.into()),
                _ => return Ok(out),
            }
        }
    }

    pub async fn auth_token(&self) -> Result<String> {
        self.auth.token().await
    }

    pub async fn projects(&self) -> Result<Vec<String>> {
        let v = self.list("projects", "projects", &[("maxResults", "1000".into()), ("fields", "nextPageToken,projects(id)".into())], None).await?;
        Ok(v.iter().map(|p| str_of(&p["id"])).collect())
    }

    pub async fn datasets(&self, project: &str) -> Result<Vec<Dataset>> {
        self.datasets_limit(project, None).await
    }

    pub async fn datasets_limit(&self, project: &str, limit: Option<usize>) -> Result<Vec<Dataset>> {
        let path = format!("projects/{}/datasets", seg(project));
        let max_res = limit.map_or(1000, |l| l.clamp(1, 1000));
        let q = [
            ("maxResults", max_res.to_string()),
            ("fields", "nextPageToken,datasets(datasetReference/datasetId,location)".into()),
        ];
        let v = self.list(&path, "datasets", &q, limit).await?;
        Ok(v.iter()
            .map(|d| Dataset { id: str_of(&d["datasetReference"]["datasetId"]), location: str_of(&d["location"]) })
            .collect())
    }

    pub async fn dataset(&self, project: &str, dataset: &str) -> Result<Value> {
        self.json(Method::GET, &format!("projects/{}/datasets/{}", seg(project), seg(dataset)), &[], None).await
    }

    pub async fn tables(&self, project: &str, dataset: &str) -> Result<Vec<TableItem>> {
        self.tables_limit(project, dataset, None).await
    }

    pub async fn tables_limit(&self, project: &str, dataset: &str, limit: Option<usize>) -> Result<Vec<TableItem>> {
        let path = format!("projects/{}/datasets/{}/tables", seg(project), seg(dataset));
        let max_res = limit.map_or(1000, |l| l.clamp(1, 1000));
        let q = [
            ("maxResults", max_res.to_string()),
            ("fields", "nextPageToken,tables(tableReference/tableId,type,timePartitioning/field,timePartitioning/type)".into()),
        ];
        let v = self.list(&path, "tables", &q, limit).await?;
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
        let (job, mut p) = self.start_wait(billing, &sql, &o, 5000).await?;
        let have = p.frame.len as u64;
        if have < p.total {
            let fields = Arc::new(p.frame.fields.clone());
            p.frame.append(self.rows(&Source::Job(job), &fields, have, p.total - have).await?.0);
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

    async fn table_fields(&self, r: &TableRef, fields: &str) -> Result<TableInfo> {
        let path = format!("projects/{}/datasets/{}/tables/{}", seg(&r.project), seg(&r.dataset), seg(&r.table));
        Ok(TableInfo::from_api(&self.json(Method::GET, &path, &[("fields", fields.into())], None).await?))
    }

    pub async fn dry_run(&self, project: &str, sql: &str, o: &RunOpts) -> Result<DryRun> {
        let mut query = json!({"query": sql, "useLegacySql": false});
        if !o.params.is_empty() {
            query["parameterMode"] = "NAMED".into();
            query["queryParameters"] = params_json(&o.params);
        }
        let mut body = json!({"configuration": {"dryRun": true, "query": query, "labels": job_labels(o.slice)}});
        if let Some(l) = &o.location {
            body["jobReference"] = json!({"projectId": project, "location": l});
        }
        // Project only statistics so BigQuery doesn't echo huge SQL texts back over the wire.
        let q_fields = [(
            "fields",
            "statistics(totalBytesProcessed,query(totalBytesProcessed,totalBytesProcessedAccuracy,statementType,schema,referencedTables,undeclaredQueryParameters))"
                .into(),
        )];
        let v = self.json(Method::POST, &format!("projects/{}/jobs", seg(project)), &q_fields, Some(&body)).await?;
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

    /// Starts a query through `jobs.query` with a short 800ms timeout (for interactive
    /// TUI runs that need a `JobId` quickly to support cancellation and live stage progress).
    pub async fn start(&self, project: &str, sql: &str, o: &RunOpts, page: u64) -> Result<Started> {
        self.start_timeout(project, sql, o, page, 800).await
    }

    /// Starts a query through `jobs.query` with a 20s timeout and long-polls until
    /// done, avoiding an extra round trip on non-interactive queries lasting 0.8s–20s.
    pub async fn start_wait(&self, project: &str, sql: &str, o: &RunOpts, page: u64) -> Result<(JobId, FirstPage)> {
        let s = self.start_timeout(project, sql, o, page, 20_000).await?;
        let first = match s.first {
            Some(p) => p,
            None => self.wait(&s.job, page).await?,
        };
        Ok((s.job, first))
    }

    /// The same, with up to `most` rows of the answer instead of one page.
    pub async fn start_rows(&self, project: &str, sql: &str, o: &RunOpts, most: u64) -> Result<(JobId, FirstPage)> {
        let (job, mut p) = self.start_wait(project, sql, o, most.min(2000)).await?;
        let (have, want) = (p.frame.len as u64, most.min(p.total));
        if have > 0 && have < want {
            let fields = Arc::new(p.frame.fields.clone());
            p.frame.append(self.rows(&Source::Job(job.clone()), &fields, have, want - have).await?.0);
        }
        Ok((job, p))
    }

    async fn start_timeout(&self, project: &str, sql: &str, o: &RunOpts, page: u64, timeout_ms: u64) -> Result<Started> {
        let mut body = json!({
            "query": sql, "useLegacySql": false, "maxResults": page, "timeoutMs": timeout_ms,
            "requestId": request_id(), "formatOptions": {"useInt64Timestamp": true}, "labels": job_labels(o.slice),
        });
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

    /// Long-polls until a query job finishes, without fetching any rows.
    pub async fn wait_done(&self, job: &JobId) -> Result<()> {
        loop {
            let q = [
                ("location", job.location.clone()),
                ("maxResults", "0".into()),
                ("timeoutMs", "20000".into()),
                ("fields", "jobComplete".into()),
            ];
            let v = self.json(Method::GET, &format!("projects/{}/queries/{}", seg(&job.project), seg(&job.id)), &q, None).await?;
            if v["jobComplete"].as_bool() == Some(true) {
                return Ok(());
            }
        }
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

    async fn page_json(&self, src: &Source, start: u64, want: u64) -> Result<bytes::Bytes> {
        self.page_json_of(src, "", start, want).await
    }

    /// `only` names columns, separated by commas; none means all.
    async fn page_json_of(&self, src: &Source, only: &str, start: u64, want: u64) -> Result<bytes::Bytes> {
        let mut q = vec![
            ("startIndex", start.to_string()),
            ("maxResults", want.to_string()),
            ("formatOptions.useInt64Timestamp", "true".into()),
        ];
        if !only.is_empty() {
            q.push(("selectedFields", only.to_string()));
        }
        let path = match src {
            Source::Job(j) => {
                q.push(("location", j.location.clone()));
                q.push(("fields", "rows,totalRows,jobComplete".into()));
                format!("projects/{}/queries/{}", seg(&j.project), seg(&j.id))
            }
            Source::Table(t) => format!("projects/{}/datasets/{}/tables/{}/data", seg(&t.project), seg(&t.dataset), seg(&t.table)),
        };
        self.call(Method::GET, &path, &q, None).await
    }

    /// Rows of a table with some of its columns only, which leaves the big ones
    /// out. All columns come when the names of `some` do not fit into an address.
    pub async fn page_of(&self, t: &TableRef, all: &[Field], some: &[Field], start: u64, want: u64) -> Result<Frame> {
        let only = some.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(",");
        let (only, fields) = if only.len() > 4_000 { ("", all) } else { (only.as_str(), some) };
        let b = self.page_json_of(&Source::Table(t.clone()), only, start, want).await?;
        Ok(decode(b, Arc::new(fields.to_vec())).await?.0)
    }

    /// Asks once for rows `[start, start+want)`. BigQuery ends a response at
    /// 10 MB, so it may hold fewer. The second value is the number of all rows.
    pub async fn page(&self, src: &Source, fields: &Arc<Vec<Field>>, start: u64, want: u64) -> Result<(Frame, u64)> {
        decode(self.page_json(src, start, want).await?, fields.clone()).await
    }

    /// Ordered stream of row pages, six requests in flight. BigQuery ends a
    /// response at 10 MB. What a page of wide rows did bring is passed on at once,
    /// and the rest is asked for in pieces of that size, side by side.
    pub fn rows_stream(&self, src: Source, fields: Arc<Vec<Field>>, from: u64, to: u64) -> futures::stream::BoxStream<'static, Page> {
        const FLIGHTS: usize = 6;
        const PAGE: u64 = 20_000;
        struct State<F> {
            /// Rows nobody asked for yet, as start and end.
            todo: BTreeMap<u64, u64>,
            flying: FuturesUnordered<F>,
            /// Answers that wait for an earlier one.
            done: BTreeMap<u64, Result<(Frame, u64)>>,
            /// The next row to pass on, and how many to ask for at once.
            at: u64,
            step: u64,
        }
        let bq = self.clone();
        let ask = move |start: u64, n: u64| {
            let (bq, src, fields) = (bq.clone(), src.clone(), fields.clone());
            async move { (start, n, bq.page(&src, &fields, start, n).await) }
        };
        let state = State { todo: BTreeMap::from([(from, to)]), flying: FuturesUnordered::new(), done: BTreeMap::new(), at: from, step: PAGE };
        futures::stream::unfold(state, move |mut s| {
            let ask = ask.clone();
            async move {
                while s.at < to {
                    if let Some(res) = s.done.remove(&s.at) {
                        let start = s.at;
                        let (got, total) = res.as_ref().map_or((0, 0), |(f, total)| (f.len as u64, *total));
                        s.at = if got == 0 || start + got >= total { to } else { start + got };
                        let last = s.at >= to;
                        return Some(((start, res, last), s));
                    }
                    // Always launch the next needed rows; limit lookahead while answers wait.
                    while s.flying.len() < FLIGHTS
                        && let Some((start, end)) = s.todo.pop_first()
                    {
                        if start != s.at && s.done.len() >= FLIGHTS {
                            s.todo.insert(start, end);
                            break;
                        }
                        let n = s.step.min(end - start);
                        s.flying.push(ask(start, n));
                        if start + n < end {
                            s.todo.insert(start + n, end);
                        }
                    }
                    let (start, n, res) = s.flying.next().await?;
                    if let Ok((f, total)) = &res {
                        let got = f.len as u64;
                        let until = to.min(*total);
                        if until < to {
                            s.todo.split_off(&until);
                            s.todo.values_mut().for_each(|z| *z = (*z).min(until));
                        }
                        if got > 0 && got < n && start + got < until {
                            s.todo.insert(start + got, (start + n).min(until));
                            s.step = got;
                        } else if n >= s.step {
                            s.step = (s.step + s.step.div_ceil(4)).min(PAGE);
                        }
                    }
                    s.done.insert(start, res);
                }
                None
            }
        })
        .boxed()
    }

    /// Fetches rows `[start, start+want)`, overlapping up to 6 concurrent pages in order
    /// when a single response doesn't return all requested rows.
    pub async fn rows(&self, src: &Source, fields: &Arc<Vec<Field>>, start: u64, want: u64) -> Result<(Frame, u64)> {
        let (mut out, mut total) = self.page(src, fields, start, want).await?;
        let got = out.len as u64;
        if got == 0 || got >= want || start + got >= total {
            return Ok((out, total));
        }
        let target_end = (start + want).min(total);
        let mut s = self.rows_stream(src.clone(), fields.clone(), start + got, target_end);
        while let Some((_, res, _)) = s.next().await {
            let (f, t) = res?;
            total = total.max(t);
            if f.len == 0 {
                break;
            }
            out.append(f);
        }
        Ok((out, total))
    }

    /// What is known about a table and `want` of its rows, both asked for at the
    /// same time. Views have no rows that could be read for free.
    pub async fn table_with_rows(&self, r: &TableRef, start: u64, want: u64) -> Result<(TableInfo, Result<(Frame, u64)>)> {
        let src = Source::Table(r.clone());
        let (info_res, page_res) = tokio::join!(self.table(r), self.page_json(&src, start, want));
        let info = info_res?;
        let rows = async {
            anyhow::ensure!(info.previewable(), "{} is a {} and cannot be previewed for free; use `bqx query`", r.full(), info.kind);
            let fields = Arc::new(info.fields.clone());
            let (mut frame, mut total) = decode(page_res?, fields.clone()).await?;
            let got = frame.len as u64;
            if got > 0 && got < want && start + got < total {
                let (more, t) = self.rows(&src, &fields, start + got, want - got).await?;
                total = total.max(t);
                frame.append(more);
            }
            Ok((frame, total))
        };
        let rows = rows.await;
        Ok((info, rows))
    }

    /// The first rows of a table. When its columns are not known yet, they are
    /// asked for at the same time.
    pub async fn preview(&self, r: &TableRef, known: Option<Arc<TableInfo>>, want: u64) -> Result<(Frame, u64)> {
        let rows = |i: &TableInfo| {
            anyhow::ensure!(i.previewable(), "{} cannot be previewed for free. Press s to query it instead", i.kind.to_lowercase().replace('_', " "));
            Ok(Arc::new(i.fields.clone()))
        };
        let src = Source::Table(r.clone());
        if let Some(i) = known {
            return self.page(&src, &rows(&i)?, 0, want).await;
        }
        let (info, page) = tokio::join!(self.table(r), self.page_json(&src, 0, want));
        let fields = rows(&info?)?;
        decode(page?, fields).await
    }

    pub async fn job(&self, j: &JobId) -> Result<Job> {
        let q = [
            ("location", j.location.clone()),
            // Omit unbounded `statistics.query.timeline` while keeping queryPlan/stages.
            (
                "fields",
                "jobReference,status,user_email,configuration,statistics(creationTime,startTime,endTime,totalBytesProcessed,totalSlotMs,numChildJobs,\
                 query(statementType,totalBytesBilled,totalSlotMs,cacheHit,referencedTables,queryPlan))"
                    .into(),
            ),
        ];
        let job = Job::from_api(&self.json(Method::GET, &format!("projects/{}/jobs/{}", seg(&j.project), seg(&j.id)), &q, None).await?);
        if let Some(t) = &job.dest {
            self.stored.lock().unwrap().insert(j.id.clone(), t.clone());
        }
        Ok(job)
    }

    /// The table that holds these rows. A job never moves its answer, so
    /// BigQuery is only asked about jobs that were not looked at before.
    pub async fn stored(&self, src: &Source) -> Result<Option<TableRef>> {
        let j = match src {
            Source::Table(t) => return Ok(Some(t.clone())),
            Source::Job(j) => j,
        };
        let known = self.stored.lock().unwrap().get(&j.id).cloned();
        if known.is_some() {
            return Ok(known);
        }
        let q = [
            ("location", j.location.clone()),
            ("fields", "configuration/query/destinationTable".into()),
        ];
        let v = self.json(Method::GET, &format!("projects/{}/jobs/{}", seg(&j.project), seg(&j.id)), &q, None).await?;
        let d = &v["configuration"]["query"]["destinationTable"];
        let dest = d["tableId"].as_str().map(|_| TableRef::from_api(d));
        if let Some(t) = &dest {
            self.stored.lock().unwrap().insert(j.id.clone(), t.clone());
        }
        Ok(dest)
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
        let mut jobs = vec![];
        let mut page: Option<String> = None;
        loop {
            let mut q = vec![
                ("parentJobId", parent_job_id.to_string()),
                ("projection", "full".to_string()),
                ("maxResults", "200".to_string()),
                (
                    "fields",
                    "nextPageToken,jobs(jobReference,state,status,errorResult,user_email,configuration(jobType,labels,query(query,destinationTable,maximumBytesBilled)),\
                     statistics(creationTime,startTime,endTime,totalBytesProcessed,totalSlotMs,\
                     query(statementType,totalBytesBilled,totalSlotMs,cacheHit,referencedTables)))"
                        .into(),
                ),
            ];
            if let Some(pt) = page.take() {
                q.push(("pageToken", pt));
            }
            let v = self.json(Method::GET, &format!("projects/{}/jobs", seg(project)), &q, None).await?;
            if let Some(a) = v["jobs"].as_array() {
                jobs.extend(a.iter().map(Job::from_api));
            }
            match v["nextPageToken"].as_str() {
                Some(t) if !t.is_empty() => page = Some(t.into()),
                _ => break,
            }
        }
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
        let mut job_ref = json!({
            "projectId": billing,
            "jobId": format!("bqx_mat_{}", request_id()),
        });
        if let Some(l) = &o.location {
            job_ref["location"] = l.clone().into();
        }
        let body = json!({
            "jobReference": job_ref,
            "configuration": {
                "query": query,
                "labels": job_labels(o.slice),
            }
        });
        let v = self.json(Method::POST, &format!("projects/{}/jobs", seg(billing)), &[], Some(&body)).await?;
        let mut job = Job::from_api(&v);
        if let Some(e) = &job.error {
            return Err(anyhow!("{e}"));
        }
        if job.running() {
            // Long-poll `getQueryResults?maxResults=0` so completion returns immediately instead of sleeping 600ms.
            let _ = self.wait_done(&job.id).await;
            job = self.job(&job.id).await?;
            let mut wait_ms = 200u64;
            while job.running() {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                wait_ms = (wait_ms * 2).min(1200);
                job = self.job(&job.id).await?;
            }
        }
        if let Some(e) = &job.error {
            return Err(anyhow!("{e}"));
        }
        Ok(job)
    }

    /// Loads a local Parquet, CSV, TSV, or JSONL file into `dest`.
    /// Uses `uploadType=multipart` for files <= 4 MB and streaming `uploadType=resumable`
    /// for larger files so big Parquet/CSV uploads never buffer completely in RAM.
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
        let file_len = tokio::fs::metadata(path)
            .await
            .with_context(|| format!("Could not stat {}", path.display()))?
            .len();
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
                "labels": job_labels(false),
            }
        });
        if let Some(l) = location {
            meta["jobReference"] = json!({"projectId": billing, "location": l});
        }

        let v: Value = if file_len > self.resumable_threshold {
            self.load_resumable(billing, &meta, path, file_len).await?
        } else {
            let file_bytes = tokio::fs::read(path).await.with_context(|| format!("Could not read {}", path.display()))?;
            let boundary = format!("bqx_load_{}", request_id());
            let body = build_multipart(&boundary, &meta, &file_bytes);
            let url = format!("{}/projects/{}/jobs?uploadType=multipart", self.upload_base, seg(billing));

            let mut attempt = 0;
            loop {
                let token = self.auth.token().await?;
                attempt += 1;
                let resp = self
                    .stream_client()
                    .post(&url)
                    .bearer_auth(&token)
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
                    self.auth.invalidate(&token).await;
                    continue;
                }
                let err_v: Value = serde_json::from_slice(&raw).unwrap_or_default();
                let msg = err_v["error"]["message"].as_str().map_or_else(|| format!("BigQuery load returned {status}"), Into::into);
                return Err(anyhow!(msg));
            }
        };

        let mut job = Job::from_api(&v);
        if let Some(e) = &job.error {
            return Err(anyhow!("{e}"));
        }
        let mut wait_ms = 200u64;
        while job.running() {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            wait_ms = (wait_ms * 2).min(1200);
            job = self.job(&job.id).await?;
        }
        if let Some(e) = &job.error {
            return Err(anyhow!("{e}"));
        }
        Ok(job)
    }

    async fn load_resumable(&self, billing: &str, meta: &Value, path: &std::path::Path, file_len: u64) -> Result<Value> {
        let init_url = format!("{}/projects/{}/jobs?uploadType=resumable", self.upload_base, seg(billing));
        let stream_http = self.stream_client();
        let mut attempt = 0;
        let session_uri = loop {
            let token = self.auth.token().await?;
            attempt += 1;
            // Use `stream_http` for both init POST and PUT so they reuse one TCP+TLS connection.
            let resp = stream_http
                .post(&init_url)
                .timeout(Duration::from_secs(90))
                .bearer_auth(&token)
                .header("X-Upload-Content-Type", "application/octet-stream")
                .header("X-Upload-Content-Length", file_len.to_string())
                .json(meta)
                .send()
                .await
                .map_err(|e| anyhow!("Resumable upload init failed: {}", e.without_url()))?;
            let status = resp.status();
            if status.is_success() {
                let loc = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .map(String::from)
                    .ok_or_else(|| anyhow!("BigQuery resumable upload did not return a Location header"))?;
                break loc;
            }
            if status == StatusCode::UNAUTHORIZED && attempt == 1 {
                self.auth.invalidate(&token).await;
                continue;
            }
            let raw = resp.bytes().await?;
            let err_v: Value = serde_json::from_slice(&raw).unwrap_or_default();
            let msg = err_v["error"]["message"].as_str().map_or_else(|| format!("BigQuery resumable init returned {status}"), Into::into);
            return Err(anyhow!(msg));
        };

        let file = tokio::fs::File::open(path).await.with_context(|| format!("Could not open {}", path.display()))?;
        let resp = stream_http
            .put(&session_uri)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .header(reqwest::header::CONTENT_LENGTH, file_len.to_string())
            .body(reqwest::Body::from(file))
            .send()
            .await
            .map_err(|e| anyhow!("Resumable upload stream failed: {}", e.without_url()))?;
        let status = resp.status();
        let raw = resp.bytes().await?;
        if !status.is_success() {
            let err_v: Value = serde_json::from_slice(&raw).unwrap_or_default();
            let msg = err_v["error"]["message"].as_str().map_or_else(|| format!("BigQuery resumable PUT returned {status}"), Into::into);
            return Err(anyhow!(msg));
        }
        Ok(serde_json::from_slice(&raw)?)
    }

    /// Computes upstream tables (for views), downstream views in the same dataset,
    /// and frequent recent queries reading `tr` (using free `jobs_since` metadata).
    pub async fn table_lineage(&self, billing: &str, tr: &TableRef, days: u64) -> Result<TableLineage> {
        // Three answers that do not need each other. Only the table must be there.
        let (info, downstream_views, frequent_queries) =
            tokio::try_join!(self.table(tr), async { Ok(self.views_of(tr).await) }, async { Ok(self.queries_of(billing, tr, days).await) })?;
        let mut upstream_tables = vec![];
        if let Some(vsql) = &info.view_sql {
            let toks = crate::sql::lex(vsql);
            let refs = crate::sql::scope::Ctx::new(vsql, &toks, (0, vsql.len()), &tr.project).tables();
            for r in refs {
                let full = r.full();
                if full != tr.full() && !upstream_tables.contains(&full) {
                    upstream_tables.push(full);
                }
            }
        }

        Ok(TableLineage {
            table: tr.full(),
            kind: info.kind,
            upstream_tables,
            downstream_views,
            frequent_queries,
        })
    }

    /// Downstream views in the same dataset referencing this table (fetched concurrently).
    async fn views_of(&self, tr: &TableRef) -> Vec<LineageView> {
        let mut downstream_views = vec![];
        if let Ok(items) = self.tables(&tr.project, &tr.dataset).await {
            use futures::stream::{self, StreamExt};
            let needle_full = tr.full().to_ascii_lowercase();
            let views: Vec<TableRef> = items
                .into_iter()
                .filter(|t| matches!(t.kind.as_str(), "VIEW" | "MATERIALIZED_VIEW") && !t.id.eq_ignore_ascii_case(&tr.table))
                .take(40)
                .map(|t| TableRef::new(&tr.project, &tr.dataset, &t.id))
                .collect();
            let fetched: Vec<_> = stream::iter(views.into_iter().map(|vr| async move {
                let vi = self.table_fields(&vr, "type,view/query,materializedView/query").await.ok()?;
                let vsql = vi.view_sql?;
                Some((vr, vsql))
            }))
            .buffer_unordered(8)
            .collect()
            .await;
            for (vr, vsql) in fetched.into_iter().flatten() {
                let toks = crate::sql::lex(&vsql);
                let refs = crate::sql::scope::Ctx::new(&vsql, &toks, (0, vsql.len()), &tr.project).tables();
                let matches_ref = refs.iter().any(|r| {
                    r.full().eq_ignore_ascii_case(&needle_full)
                        || (r.dataset.eq_ignore_ascii_case(&tr.dataset) && r.table.eq_ignore_ascii_case(&tr.table))
                });
                if matches_ref {
                    downstream_views.push(LineageView {
                        table: vr.full(),
                        snippet: crate::util::one_line(&vsql, 120),
                    });
                }
            }
            downstream_views.sort_by(|a, b| a.table.cmp(&b.table));
        }
        downstream_views
    }

    /// Frequent queries reading this table from free recent `jobs_since` history.
    async fn queries_of(&self, billing: &str, tr: &TableRef, days: u64) -> Vec<LineageQuery> {
        let since = crate::util::now_ms().saturating_sub((days.max(1) as i64) * 86_400_000);
        let mut by_shape: std::collections::HashMap<u64, LineageQuery> = std::collections::HashMap::new();
        let mut page = None;
        for _ in 0..4 {
            let Ok((jobs, next)) = self.jobs_since(billing, true, page, 500, since).await else { break };
            for j in jobs {
                if j.slice || j.sql.trim().is_empty() {
                    continue;
                }
                let matches = j.tables.iter().any(|t| t.full().eq_ignore_ascii_case(&tr.full()));
                if !matches {
                    continue;
                }
                let shape = crate::sql::shape(&j.sql);
                let e = by_shape.entry(shape).or_insert_with(|| LineageQuery {
                    runs: 0,
                    bytes_billed: 0,
                    sample_sql: crate::util::one_line(crate::sql::skip_comments(&j.sql), 120),
                    users: vec![],
                });
                e.runs += 1;
                e.bytes_billed += j.billed.max(0) as u64;
                if !j.user.is_empty() && !e.users.contains(&j.user) {
                    e.users.push(j.user);
                }
            }
            page = next;
            if page.is_none() {
                break;
            }
        }
        let mut frequent_queries: Vec<LineageQuery> = by_shape.into_values().collect();
        frequent_queries.sort_by(|a, b| b.runs.cmp(&a.runs).then_with(|| b.bytes_billed.cmp(&a.bytes_billed)));
        frequent_queries.truncate(15);
        frequent_queries
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn read_table_storage(
        &self,
        billing: &str,
        table: &TableRef,
        fields: &[Field],
        limit: Option<u64>,
        ordered: bool,
        on_batch: impl FnMut(Frame) -> Result<()>,
    ) -> Result<u64> {
        super::storage::read_table(
            self.stream_client(),
            &self.auth,
            &self.storage_base,
            billing,
            table,
            fields,
            limit,
            ordered,
            on_batch,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn read_table_storage_batches(
        &self,
        billing: &str,
        table: &TableRef,
        limit: Option<u64>,
        ordered: bool,
        on_batch: impl FnMut(Arc<arrow_schema::Schema>, arrow_array::RecordBatch) -> Result<()>,
    ) -> Result<u64> {
        super::storage::read_table_batches(
            self.stream_client(),
            &self.auth,
            &self.storage_base,
            billing,
            table,
            limit,
            ordered,
            on_batch,
        )
        .await
    }
}

async fn decode(b: bytes::Bytes, fields: Arc<Vec<Field>>) -> Result<(Frame, u64)> {
    tokio::task::spawn_blocking(move || decode_rows_page(&b, &fields).context("Unexpected row format")).await?
}

async fn parse_first(b: bytes::Bytes, project: &str) -> Result<Started> {
    let project = project.to_string();
    tokio::task::spawn_blocking(move || decode_first_page(&b, &project).context("Unexpected query response")).await?
}

/// Makes retries of `jobs.query` idempotent: a repeated id never runs twice.
fn request_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let r = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    format!("bqx-{:016x}{:016x}", r(), r())
}

/// Exponential backoff with jitter, honoring `Retry-After` when present.
fn backoff_delay(attempt: u32, retry_after: Option<Duration>) -> Duration {
    if let Some(ra) = retry_after {
        return ra;
    }
    use std::hash::{BuildHasher, Hasher};
    let base_ms = 250u64.saturating_mul(1u64 << attempt.min(6));
    let jitter_ms = std::collections::hash_map::RandomState::new().build_hasher().finish() % (base_ms / 2).max(1);
    Duration::from_millis((base_ms + jitter_ms).min(15_000))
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
pub mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Minimal HTTP/1.1 mock server capturing `(method_path, headers, body)` per request.
    pub async fn spawn_mock(
        handler: impl Fn(usize, &str, &str, &str) -> (u16, Vec<(&'static str, String)>, String) + Send + Sync + 'static,
    ) -> (String, Arc<std::sync::Mutex<Vec<(String, String, String)>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(vec![]));
        let seen_bg = seen.clone();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            let mut n = 0usize;
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let k = sock.read(&mut tmp).await.unwrap_or(0);
                    if k == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..k]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_s = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr_s.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(he) = header_end
                        && buf.len() >= he + content_len
                    {
                        break;
                    }
                }
                let Some(he) = header_end else { continue };
                let head = String::from_utf8_lossy(&buf[..he]).to_string();
                let req_line = head.lines().next().unwrap_or("").to_string();
                let body = String::from_utf8_lossy(&buf[he..he + content_len]).to_string();
                seen_bg.lock().unwrap().push((req_line.clone(), head.clone(), body.clone()));
                let (code, extra_hdrs, resp_body) = handler(n, &req_line, &head, &body);
                n += 1;
                let mut resp = format!(
                    "HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                    resp_body.len()
                );
                for (k, v) in extra_hdrs {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str("\r\n");
                resp.push_str(&resp_body);
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        (format!("http://{addr}"), seen)
    }

    #[test]
    fn detects_load_formats_builds_multipart_and_sanitizes_labels() {
        assert_eq!(load_format_for(std::path::Path::new("a.parquet")).unwrap(), ("PARQUET", None));
        assert_eq!(load_format_for(std::path::Path::new("a.jsonl")).unwrap(), ("NEWLINE_DELIMITED_JSON", None));
        assert_eq!(load_format_for(std::path::Path::new("a.csv")).unwrap(), ("CSV", None));
        assert_eq!(load_format_for(std::path::Path::new("a.tsv")).unwrap(), ("CSV", Some("\t")));
        assert!(load_format_for(std::path::Path::new("a.xlsx")).is_err());

        let body = build_multipart("bnd", &json!({"a": 1}), b"hello");
        let s = String::from_utf8(body).unwrap();
        assert!(s.starts_with("--bnd\r\nContent-Type: application/json") && s.contains("hello\r\n--bnd--\r\n"));

        let labels = job_labels(false);
        assert_eq!(labels["client"], "bqx");
        assert_eq!(labels["app"], "bqx");
        assert_eq!(labels["app_version"], label_value(env!("CARGO_PKG_VERSION")));
        assert!(labels["app_version"].as_str().unwrap().chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'));
    }

    /// A server that never answers stands for a connection that died.
    #[tokio::test]
    async fn opens_wide_windows_and_replaces_a_dead_connection() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut bq = Client::with_mock(&format!("http://{}", l.local_addr().unwrap()), vec!["tok"], RESUMABLE_THRESHOLD);
        bq.http = http_clients(Duration::from_millis(20), reqwest::ClientBuilder::http2_prior_knowledge).unwrap().0;
        let asking = tokio::spawn(async move { bq.projects().await.is_ok() });

        let (mut dead, _) = l.accept().await.unwrap();
        // The preface, then frames of: length (3 bytes), kind, flags, stream (4), content.
        let mut preface = [0u8; 24];
        dead.read_exact(&mut preface).await.unwrap();
        let (mut stream, mut connection) = (0, 65_535);
        while stream == 0 || connection == 65_535 {
            let mut head = [0u8; 9];
            dead.read_exact(&mut head).await.unwrap();
            let mut body = vec![0u8; u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize];
            dead.read_exact(&mut body).await.unwrap();
            let n = |b: &[u8]| u32::from_be_bytes(b.try_into().unwrap());
            match head[3] {
                4 => stream = body.chunks(6).find(|c| c[..2] == [0, 4]).map_or(65_535, |c| n(&c[2..])),
                8 if head[5..] == [0; 4] => connection += n(&body),
                _ => {}
            }
        }
        assert!(stream >= 8 << 20 && connection >= 16 << 20, "stream {stream}, connection {connection}");
        tokio::time::timeout(Duration::from_secs(5), l.accept()).await.expect("asks again on a new connection").unwrap();
        asking.abort();
    }

    #[tokio::test]
    async fn mock_http_start_sends_labels_and_retries_401_and_503() {
        let (base, seen) = spawn_mock(|n, _req, _hdr, _body| match n {
            0 => (401, vec![], r#"{"error":{"message":"expired"}}"#.into()),
            1 => (503, vec![], r#"{"error":{"message":"backendError","errors":[{"reason":"backendError"}]}}"#.into()),
            _ => (
                200,
                vec![],
                r#"{"jobComplete":true,"jobReference":{"projectId":"p","jobId":"j1","location":"US"},"schema":{"fields":[{"name":"x","type":"INT64"}]},"rows":[{"f":[{"v":"42"}]}],"totalRows":"1"}"#.into(),
            ),
        })
        .await;

        let bq = Client::with_mock(&base, vec!["tok1", "tok2"], RESUMABLE_THRESHOLD);
        let started = bq
            .start("p", "SELECT 42 AS x", &RunOpts { no_cache: true, ..Default::default() }, 10)
            .await
            .unwrap();
        assert_eq!(started.job.id, "j1");
        assert_eq!(started.first.unwrap().frame.text(0, 0), "42");

        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 3, "expected 401 -> 503 -> 200");
        assert!(reqs[0].1.contains("Bearer tok1"));
        assert!(reqs[1].1.contains("Bearer tok2"));
        let sent: Value = serde_json::from_str(&reqs[2].2).unwrap();
        assert_eq!(sent["labels"]["client"], "bqx");
        assert_eq!(sent["labels"]["app"], "bqx");
        assert_eq!(sent["labels"]["app_version"], label_value(env!("CARGO_PKG_VERSION")));
        assert_eq!(sent["useQueryCache"], false);
    }

    #[tokio::test]
    async fn mock_http_load_exercises_both_multipart_and_resumable_streaming() {
        let base_holder: Arc<std::sync::Mutex<String>> = Arc::new(std::sync::Mutex::new(String::new()));
        let base_in = base_holder.clone();
        let (base, seen) = spawn_mock(move |_n, req, _hdr, _body| {
            if req.contains("uploadType=resumable") {
                let b = base_in.lock().unwrap().clone();
                (200, vec![("Location", format!("{b}/resumable/session-1"))], "{}".into())
            } else if req.starts_with("PUT /resumable/session-1") {
                (200, vec![], r#"{"jobReference":{"projectId":"p","jobId":"j_res","location":"US"},"status":{"state":"DONE"}}"#.into())
            } else {
                (200, vec![], r#"{"jobReference":{"projectId":"p","jobId":"j_mp","location":"US"},"status":{"state":"DONE"}}"#.into())
            }
        })
        .await;
        *base_holder.lock().unwrap() = base.clone();

        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.csv");
        std::fs::write(&small, "a,b\n1,2\n").unwrap();
        let big = dir.path().join("big.csv");
        std::fs::write(&big, "a,b\n1,2\n3,4\n5,6\n7,8\n9,10\n").unwrap();

        // Threshold = 16 bytes -> `small.csv` (8B) uses multipart, `big.csv` (26B) uses resumable!
        let bq = Client::with_mock(&base, vec!["tok"], 16);
        let dest = TableRef::new("p", "ds", "tbl");

        let j1 = bq.load_file("p", &dest, &small, WriteDisposition::Truncate, Some(1), Some("US")).await.unwrap();
        assert_eq!(j1.id.id, "j_mp");

        let j2 = bq.load_file("p", &dest, &big, WriteDisposition::Append, Some(1), Some("US")).await.unwrap();
        assert_eq!(j2.id.id, "j_res");

        let reqs = seen.lock().unwrap();
        assert!(reqs.iter().any(|(r, _, b)| r.contains("uploadType=multipart") && b.contains("app_version")));
        assert!(reqs.iter().any(|(r, h, b)| r.contains("uploadType=resumable") && h.contains("x-upload-content-length") && b.contains("app_version")));
        assert!(reqs.iter().any(|(r, _, b)| r.starts_with("PUT /resumable/session-1") && b == "a,b\n1,2\n3,4\n5,6\n7,8\n9,10\n"));
    }

    /// 75 "seconds" for a file: more than the minute a silent stream gets.
    #[tokio::test(flavor = "multi_thread")]
    async fn slow_uploads_are_not_cut_off() {
        let (base, _) = spawn_mock(|_, req, _, _| {
            std::thread::sleep(Duration::from_millis(1500));
            (200, vec![], format!(r#"{{"jobReference":{{"projectId":"p","jobId":"{}"}},"status":{{"state":"DONE"}}}}"#, &req[..3]))
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.csv");
        std::fs::write(&file, "a\n1\n").unwrap();
        let mut bq = Client::with_mock(&base, vec!["tok"], RESUMABLE_THRESHOLD);
        bq.stream_http = Arc::new(OnceLock::from(http_clients(Duration::from_millis(20), |b| b).unwrap().1));
        assert_eq!(bq.load_file("p", &TableRef::new("p", "d", "t"), &file, WriteDisposition::Append, None, None).await.unwrap().id.id, "POS");
        let put = bq.stream_client().put(&base).body(reqwest::Body::from(tokio::fs::File::open(&file).await.unwrap())).send().await;
        assert!(put.unwrap().text().await.unwrap().contains("PUT"));
    }

    /// Both questions are on their way before either is answered.
    #[tokio::test]
    async fn previews_a_new_table_in_one_round_trip() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bq = Client::with_mock(&format!("http://{}", l.local_addr().unwrap()), vec![], RESUMABLE_THRESHOLD);
        for kind in ["TABLE", "VIEW"] {
            let b = bq.clone();
            let ask = tokio::spawn(async move { b.preview(&TableRef::new("p", "d", "t"), None, 200).await });
            let mut open = vec![];
            for _ in 0..2 {
                let (mut c, _) = tokio::time::timeout(Duration::from_secs(5), l.accept()).await.expect("asks at once").unwrap();
                let mut b = [0u8; 4096];
                let n = c.read(&mut b).await.unwrap();
                open.push((c, String::from_utf8_lossy(&b[..n]).contains("/data?")));
            }
            for (mut c, rows) in open {
                let body = match (rows, kind) {
                    (true, "VIEW") => r#"{"error":{"message":"Cannot list a table of type VIEW."}}"#.into(),
                    (true, _) => r#"{"totalRows":"7","rows":[{"f":[{"v":"42"}]}]}"#.into(),
                    _ => format!(r#"{{"type":"{kind}","schema":{{"fields":[{{"name":"x","type":"INT64"}}]}}}}"#),
                };
                let code = if body.contains("error") { 400 } else { 200 };
                c.write_all(format!("HTTP/1.1 {code} OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            }
            match ask.await.unwrap() {
                Ok((f, total)) => assert_eq!((kind, f.text(0, 0).as_str(), total), ("TABLE", "42", 7)),
                Err(e) => assert_eq!((kind, e.to_string().as_str()), ("VIEW", "view cannot be previewed for free. Press s to query it instead")),
            }
        }
    }

    #[tokio::test]
    async fn asks_only_once_where_a_job_put_its_answer() {
        let (base, seen) = spawn_mock(|_, _, _, _| (200, vec![], r#"{"configuration":{"query":{"destinationTable":{"projectId":"p","datasetId":"_a","tableId":"r"}}}}"#.into())).await;
        let bq = Client::with_mock(&base, vec![], RESUMABLE_THRESHOLD);
        let j = JobId { project: "p".into(), id: "j1".into(), location: "EU".into() };
        bq.job(&j).await.unwrap();
        // `Job::from_api` needs it to know a script, and the answer has only what was named.
        assert!(seen.lock().unwrap()[0].0.contains("numChildJobs"));
        for _ in 0..2 {
            assert_eq!(bq.clone().stored(&Source::Job(j.clone())).await.unwrap(), Some(TableRef::new("p", "_a", "r")));
        }
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// After a night every widget of a dashboard is refused at the same time.
    #[tokio::test]
    async fn one_new_token_is_enough_for_all_refused_requests() {
        let (base, seen) = spawn_mock(|_, _, head, _| if head.contains("Bearer old") { (401, vec![], "{}".into()) } else { (200, vec![], "{}".into()) }).await;
        let bq = Client::with_mock(&base, vec!["old", "new", "third", "fourth"], RESUMABLE_THRESHOLD);
        let all = futures::future::join_all((0..8).map(|_| bq.projects())).await;
        assert!(all.iter().all(Result::is_ok));
        assert!(seen.lock().unwrap().iter().all(|(_, head, _)| head.contains("Bearer old") || head.contains("Bearer new")));
    }

    #[tokio::test]
    async fn mock_http_datasets_dry_run_and_table_schema_diff() {
        let (base, seen) = spawn_mock(|_n, req, _hdr, _body| {
            if req.contains("/datasets?") {
                (200, vec![], r#"{"datasets":[{"datasetReference":{"datasetId":"analytics"},"location":"US"}]}"#.into())
            } else if req.contains("/tables/orders_a") {
                (
                    200,
                    vec![],
                    r#"{"type":"TABLE","numRows":"100","numBytes":"4096","timePartitioning":{"field":"created_at","type":"DAY"},"clustering":{"fields":["status"]},"schema":{"fields":[{"name":"id","type":"INT64"},{"name":"meta","type":"RECORD","fields":[{"name":"src","type":"STRING"}]}]}}"#.into(),
                )
            } else if req.contains("/tables/orders_b") {
                (
                    200,
                    vec![],
                    r#"{"type":"TABLE","numRows":"120","numBytes":"8192","timePartitioning":{"field":"created_at","type":"DAY"},"clustering":{"fields":["status","country"]},"schema":{"fields":[{"name":"id","type":"INT64"},{"name":"meta","type":"RECORD","fields":[{"name":"src","type":"STRING"},{"name":"ver","type":"INT64"}]}]}}"#.into(),
                )
            } else if req.contains("/jobs") {
                (
                    200,
                    vec![],
                    r#"{"statistics":{"query":{"totalBytesProcessed":"1048576","statementType":"SELECT","schema":{"fields":[{"name":"id","type":"INT64"}]},"referencedTables":[{"projectId":"p","datasetId":"analytics","tableId":"orders_a"}]}}}"#.into(),
                )
            } else {
                (404, vec![], r#"{"error":{"message":"not found"}}"#.into())
            }
        })
        .await;

        let bq = Client::with_mock(&base, vec!["tok"], RESUMABLE_THRESHOLD);
        let ds = bq.datasets("p").await.unwrap();
        assert_eq!(ds.len(), 1);
        assert_eq!((ds[0].id.as_str(), ds[0].location.as_str()), ("analytics", "US"));

        let dry = bq.dry_run("p", "SELECT id FROM p.analytics.orders_a", &RunOpts::default()).await.unwrap();
        assert_eq!(dry.bytes, 1_048_576);
        assert_eq!(dry.tables.len(), 1);

        let ra = TableRef::new("p", "analytics", "orders_a");
        let rb = TableRef::new("p", "analytics", "orders_b");
        let (ta, tb) = tokio::try_join!(bq.table(&ra), bq.table(&rb)).unwrap();
        let diff = crate::bq::schema_diff::diff_tables(&ta, &tb);
        assert!(!diff.is_schema_equal());
        assert!(diff.field_changes.iter().any(|c| matches!(c, crate::bq::schema_diff::FieldChange::Added { path, .. } if path == "meta.ver")));
        assert_ne!(diff.clustering_a, diff.clustering_b);
        assert!(seen.lock().unwrap().len() >= 4);
    }
}
