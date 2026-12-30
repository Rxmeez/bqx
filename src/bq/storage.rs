//! Optional BigQuery Storage Read API fast path (Arrow IPC over gRPC/HTTP2).
//!
//! Uses `reqwest`'s existing HTTP/2 + rustls stack and a minimal wire-format
//! codec for `BigQueryRead/CreateReadSession` and `BigQueryRead/ReadRows`,
//! avoiding heavy protobuf/tonic build dependencies while decoding Arrow
//! `RecordBatch`es directly into columnar `Frame` storage.
use super::auth::Auth;
use super::types::TableRef;
use crate::grid::frame::Frame;
use anyhow::{Context, Result, anyhow, bail};
use arrow_array as aa;
use arrow_schema::Schema;
use bytes::BytesMut;
use futures::StreamExt;
use http_body_util::BodyExt;
#[cfg(test)]
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

pub const ENDPOINT: &str = "https://bigquerystorage.googleapis.com";
const CREATE_SESSION: &str = "/google.cloud.bigquery.storage.v1.BigQueryRead/CreateReadSession";
const READ_ROWS: &str = "/google.cloud.bigquery.storage.v1.BigQueryRead/ReadRows";

/// Gives up on a stream that sends nothing for a minute.
async fn alive<T>(f: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(Duration::from_secs(60), f).await.map_err(|_| anyhow!("Storage Read API: nothing arrived for a minute"))
}

/// Reads all rows (or up to `limit`) from a BigQuery table using the Storage Read API,
/// streaming raw Arrow `RecordBatch`es concurrently across up to 4 gRPC streams.
/// The answer of a query comes in one when `ordered` is true, because several lose `order by`.
#[allow(clippy::too_many_arguments)]
pub async fn read_table_batches_opts(
    http: &reqwest::Client,
    auth: &Arc<Auth>,
    endpoint: &str,
    billing_project: &str,
    table: &TableRef,
    selected_fields: &[String],
    limit: Option<u64>,
    start_offset: u64,
    ordered: bool,
    mut on_batch: impl FnMut(Arc<Schema>, aa::RecordBatch) -> Result<()>,
) -> Result<u64> {
    let mut attempt = 0;
    let (token, resp) = loop {
        attempt += 1;
        let token = auth.token().await?;
        // Single stream preserves `ORDER BY` and supports resuming from `start_offset`.
        let max_streams = if ordered || start_offset > 0 || limit.is_some_and(|l| l <= 50_000) { 1 } else { 4 };
        let req_bytes = encode_create_session(billing_project, table, selected_fields, max_streams);
        let rq = http
            .post(format!("{endpoint}{CREATE_SESSION}"))
            .bearer_auth(&token)
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(grpc_frame(&req_bytes));
        let resp = alive(rq.send())
            .await?
            .context("Storage Read API: CreateReadSession failed")?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED && attempt == 1 {
            auth.invalidate(&token).await;
            continue;
        }
        break (token, resp);
    };
    check_grpc_http(&resp)?;
    let http_resp: http::Response<reqwest::Body> = resp.into();
    let mut create_body = http_resp.into_body();
    let mut body = BytesMut::new();
    while let Some(frame) = alive(create_body.frame()).await? {
        let frame = frame.context("Storage Read API: CreateReadSession stream error")?;
        if let Some(data) = frame.data_ref() {
            body.extend_from_slice(data);
        }
        if let Some(trailers) = frame.trailers_ref() {
            check_grpc_headers(trailers)?;
        }
    }
    let payload = unwrap_grpc_frame(&body).context("Storage Read API: invalid CreateReadSession frame")?;
    let session = decode_read_session(payload)?;
    if session.streams.is_empty() || session.arrow_schema.is_empty() {
        return Ok(0);
    }

    let arrow_schema = Arc::new(session.arrow_schema);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<(Arc<Schema>, aa::RecordBatch)>>(8);
    let stop = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(AtomicU64::new(0));
    let (http, endpoint) = (http.clone(), endpoint.to_string());
    let auth_token = token;
    let streams = session.streams;
    let concurrency = streams.len().min(4);

    let stop_prod = stop.clone();
    if start_offset > 0 && streams.len() != 1 {
        bail!("Storage Read API returned {} streams for offset read", streams.len());
    }
    let stream_offset = start_offset;
    let prod = tokio::spawn(async move {
        let mut tasks = futures::stream::iter(streams.into_iter().map(|stream_name| {
            let (http, endpoint, token, schema_bytes, tx, stop, seen) = (
                http.clone(),
                endpoint.clone(),
                auth_token.clone(),
                arrow_schema.clone(),
                tx.clone(),
                stop_prod.clone(),
                seen.clone(),
            );
            async move {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let res = read_one_stream(&http, &endpoint, &token, &stream_name, stream_offset, &schema_bytes, &tx, &stop, &seen, limit).await;
                if let Err(e) = res {
                    stop.store(true, Ordering::Relaxed);
                    let _ = tx.send(Err(e)).await;
                }
            }
        }))
        .buffer_unordered(concurrency);
        while tasks.next().await.is_some() {}
    });

    let mut total_rows = 0u64;
    let mut err: Option<anyhow::Error> = None;
    while let Some(item) = rx.recv().await {
        match item {
            Ok((schema, batch)) => {
                let got = batch.num_rows() as u64;
                if got > 0 {
                    if let Err(e) = on_batch(schema, batch) {
                        stop.store(true, Ordering::Relaxed);
                        err = Some(e);
                        break;
                    }
                    total_rows += got;
                    if limit.is_some_and(|m| total_rows >= m) {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            }
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    drop(rx);
    let _ = prod.await;
    if let Some(e) = err {
        return Err(e);
    }
    Ok(total_rows)
}

#[allow(clippy::too_many_arguments)]
async fn read_one_stream(
    http: &reqwest::Client,
    endpoint: &str,
    token: &str,
    stream_name: &str,
    start_offset: u64,
    schema_bytes: &[u8],
    tx: &tokio::sync::mpsc::Sender<Result<(Arc<Schema>, aa::RecordBatch)>>,
    stop: &AtomicBool,
    seen: &AtomicU64,
    limit: Option<u64>,
) -> Result<()> {
    let req = encode_read_rows(stream_name, start_offset);
    let rq = http
        .post(format!("{endpoint}{READ_ROWS}"))
        .bearer_auth(token)
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .body(grpc_frame(&req));
    let resp = alive(rq.send())
        .await?
        .context("Storage Read API: ReadRows failed")?;
    check_grpc_http(&resp)?;

    // Seed an incremental Arrow IPC StreamDecoder once with the session schema
    // so every subsequent record batch decodes with zero schema re-parsing.
    let mut decoder = arrow_ipc::reader::StreamDecoder::new();
    let mut sb = aa::builder::BufferBuilder::<u8>::new(schema_bytes.len());
    sb.append_slice(schema_bytes);
    let mut sbuf = sb.finish();
    while !sbuf.is_empty() {
        let _ = decoder.decode(&mut sbuf).context("Storage Read API: invalid Arrow schema")?;
    }

    let mut buf = BytesMut::with_capacity(256 * 1024);
    let http_resp: http::Response<reqwest::Body> = resp.into();
    let mut body = http_resp.into_body();
    while let Some(frame) = alive(body.frame()).await? {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let frame = frame.context("Storage Read API: ReadRows stream error")?;
        if let Some(trailers) = frame.trailers_ref() {
            check_grpc_headers(trailers)?;
        }
        let Some(chunk) = frame.data_ref() else { continue };
        buf.extend_from_slice(chunk);
        while buf.len() >= 5 {
            let compressed = buf[0];
            let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
            if buf.len() < 5 + len {
                break;
            }
            let frame_bytes = buf.split_to(5 + len).freeze();
            if compressed != 0 {
                bail!("Storage Read API: compressed gRPC frames are not supported");
            }
            let batch_slice = decode_read_rows_batch_slice(&frame_bytes[5..])?;
            if batch_slice.is_empty() {
                continue;
            }
            // Zero-copy slice into `frame_bytes` avoids copying every Arrow IPC batch.
            let off = batch_slice.as_ptr() as usize - frame_bytes.as_ptr() as usize;
            let mut bbuf = arrow_buffer::Buffer::from(frame_bytes.slice(off..off + batch_slice.len()));
            while !bbuf.is_empty() {
                if let Some(batch) = decoder.decode(&mut bbuf).context("Storage Read API: failed to decode Arrow batch")? {
                    let rows = batch.num_rows() as u64;
                    if rows > 0 {
                        let schema = batch.schema();
                        if tx.send(Ok((schema, batch))).await.is_err() {
                            return Ok(());
                        }
                        if limit.is_some_and(|m| seen.fetch_add(rows, Ordering::Relaxed) + rows >= m) {
                            stop.store(true, Ordering::Relaxed);
                            return Ok(());
                        }
                    }
                }
            }
        }
    }
    if !buf.is_empty() && !stop.load(Ordering::Relaxed) {
        bail!("Storage Read API: stream ended mid-frame ({} trailing bytes)", buf.len());
    }
    Ok(())
}

/// Reads all rows (or up to `limit`) from a BigQuery table using the Storage Read API.
/// Streams Arrow IPC record batches straight into `on_batch` as columnar `Frame`s.
#[allow(clippy::too_many_arguments)]
pub async fn read_table(
    http: &reqwest::Client,
    auth: &Arc<Auth>,
    endpoint: &str,
    billing_project: &str,
    table: &TableRef,
    selected_fields: &[String],
    limit: Option<u64>,
    on_batch: impl FnMut(Frame) -> Result<()>,
) -> Result<u64> {
    let ordered = table.dataset.starts_with('_');
    read_table_opts(http, auth, endpoint, billing_project, table, selected_fields, limit, 0, ordered, on_batch).await
}

#[allow(clippy::too_many_arguments)]
pub async fn read_table_opts(
    http: &reqwest::Client,
    auth: &Arc<Auth>,
    endpoint: &str,
    billing_project: &str,
    table: &TableRef,
    selected_fields: &[String],
    limit: Option<u64>,
    start_offset: u64,
    ordered: bool,
    mut on_batch: impl FnMut(Frame) -> Result<()>,
) -> Result<u64> {
    read_table_batches_opts(http, auth, endpoint, billing_project, table, selected_fields, limit, start_offset, ordered, |schema, batch| {
        let mut frame = crate::export::frame_from_arrow_schema(&schema);
        crate::export::append_arrow_batch(&mut frame, &batch);
        on_batch(frame)
    })
    .await
}

fn check_grpc_http(resp: &reqwest::Response) -> Result<()> {
    if !resp.status().is_success() {
        bail!("Storage Read API returned HTTP {}", resp.status());
    }
    check_grpc_headers(resp.headers())
}

fn check_grpc_headers(headers: &http::HeaderMap) -> Result<()> {
    if let Some(st) = headers.get("grpc-status").and_then(|v| v.to_str().ok())
        && st != "0"
    {
        let msg = headers.get("grpc-message").and_then(|v| v.to_str().ok()).unwrap_or("gRPC error");
        bail!("Storage Read API error ({st}): {msg}");
    }
    Ok(())
}

/// Decodes a BigQuery Storage Arrow schema message + record batch message into a `Frame`.
#[cfg(test)]
pub fn decode_arrow_ipc_batch(schema_bytes: &[u8], batch_bytes: &[u8]) -> Result<Frame> {
    // Arrow IPC StreamReader expects: [schema message] [record batch message] [EOS 0xFFFFFFFF 0x00000000]
    let mut ipc = Vec::with_capacity(schema_bytes.len() + batch_bytes.len() + 8);
    ipc.extend_from_slice(schema_bytes);
    ipc.extend_from_slice(batch_bytes);
    ipc.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]);
    let reader = arrow_ipc::reader::StreamReader::try_new(Cursor::new(ipc), None)
        .context("Storage Read API: could not parse Arrow IPC stream")?;
    let mut frame = crate::export::frame_from_arrow_schema(&reader.schema());
    for batch in reader {
        crate::export::append_arrow_batch(&mut frame, &batch?);
    }
    Ok(frame)
}

// ---- gRPC 5-byte length-prefixed framing ---------------------------------

fn grpc_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(0); // uncompressed
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn unwrap_grpc_frame(buf: &[u8]) -> Option<&[u8]> {
    if buf.len() < 5 || buf[0] != 0 {
        return None;
    }
    let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
    buf.get(5..5 + len)
}

// ---- Minimal Protobuf wire encoder / decoder -----------------------------

fn pb_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn pb_tag(out: &mut Vec<u8>, field: u32, wire: u32) {
    pb_varint(out, u64::from((field << 3) | wire));
}

fn pb_bytes(out: &mut Vec<u8>, field: u32, data: &[u8]) {
    pb_tag(out, field, 2);
    pb_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn pb_string(out: &mut Vec<u8>, field: u32, s: &str) {
    pb_bytes(out, field, s.as_bytes());
}

fn pb_int(out: &mut Vec<u8>, field: u32, v: u64) {
    pb_tag(out, field, 0);
    pb_varint(out, v);
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64> {
    let mut res = 0u64;
    let mut shift = 0u32;
    loop {
        let b = *buf.get(*pos).ok_or_else(|| anyhow!("truncated protobuf varint"))?;
        *pos += 1;
        res |= u64::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            return Ok(res);
        }
        shift += 7;
        if shift >= 64 {
            bail!("protobuf varint overflow");
        }
    }
}

fn skip_field(buf: &[u8], pos: &mut usize, wire: u32) -> Result<()> {
    match wire {
        0 => _ = read_varint(buf, pos)?,
        1 => *pos = (*pos + 8).min(buf.len()),
        2 => {
            let len = read_varint(buf, pos)? as usize;
            *pos = (*pos + len).min(buf.len());
        }
        5 => *pos = (*pos + 4).min(buf.len()),
        _ => bail!("unsupported protobuf wire type {wire}"),
    }
    Ok(())
}

/// Encodes `CreateReadSessionRequest`.
/// - parent (1): `projects/{billing}`
/// - read_session (2):
///   - data_format (3): `2` (ARROW)
///   - table (6): `projects/{p}/datasets/{d}/tables/{t}`
///   - read_options (7):
///     - repeated `selected_fields` (1)
///     - `arrow_serialization_options` (3): `buffer_compression` (2) = `1` (LZ4_FRAME)
/// - max_stream_count (3): `streams`
fn encode_create_session(billing: &str, table: &TableRef, selected_fields: &[String], max_streams: u32) -> Vec<u8> {
    let mut session = Vec::new();
    pb_int(&mut session, 3, 2); // DataFormat::ARROW = 2
    pb_string(&mut session, 6, &format!("projects/{}/datasets/{}/tables/{}", table.project, table.dataset, table.table));
    let mut opts = Vec::new();
    for f in selected_fields {
        pb_string(&mut opts, 1, f);
    }
    // Request LZ4_FRAME Arrow IPC buffer compression (3-6x smaller WAN transfers).
    let mut arrow_opts = Vec::new();
    pb_int(&mut arrow_opts, 2, 1); // ArrowSerializationOptions.buffer_compression = LZ4_FRAME (1)
    pb_bytes(&mut opts, 3, &arrow_opts);
    pb_bytes(&mut session, 7, &opts);
    let mut req = Vec::new();
    pb_string(&mut req, 1, &format!("projects/{billing}"));
    pb_bytes(&mut req, 2, &session);
    pb_int(&mut req, 3, u64::from(max_streams));
    req
}

fn encode_read_rows(stream: &str, offset: u64) -> Vec<u8> {
    let mut req = Vec::new();
    pb_string(&mut req, 1, stream);
    if offset > 0 {
        pb_int(&mut req, 2, offset);
    }
    req
}

struct ReadSession {
    arrow_schema: Vec<u8>,
    streams: Vec<String>,
}

/// Decodes `ReadSession`:
/// - arrow_schema (5): message { serialized_schema (1): bytes }
/// - streams (10): repeated message { name (1): string }
fn decode_read_session(buf: &[u8]) -> Result<ReadSession> {
    let mut out = ReadSession { arrow_schema: vec![], streams: vec![] };
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wire) = ((tag >> 3) as u32, (tag & 7) as u32);
        match (field, wire) {
            (5, 2) => {
                let len = read_varint(buf, &mut pos)? as usize;
                let sub = buf.get(pos..pos + len).ok_or_else(|| anyhow!("truncated arrow_schema"))?;
                pos += len;
                let mut sp = 0;
                while sp < sub.len() {
                    let st = read_varint(sub, &mut sp)?;
                    match ((st >> 3) as u32, (st & 7) as u32) {
                        (1, 2) => {
                            let sl = read_varint(sub, &mut sp)? as usize;
                            out.arrow_schema = sub.get(sp..sp + sl).ok_or_else(|| anyhow!("truncated schema bytes"))?.to_vec();
                            sp += sl;
                        }
                        (_, w) => skip_field(sub, &mut sp, w)?,
                    }
                }
            }
            (10, 2) => {
                let len = read_varint(buf, &mut pos)? as usize;
                let sub = buf.get(pos..pos + len).ok_or_else(|| anyhow!("truncated read_stream"))?;
                pos += len;
                let mut sp = 0;
                while sp < sub.len() {
                    let st = read_varint(sub, &mut sp)?;
                    match ((st >> 3) as u32, (st & 7) as u32) {
                        (1, 2) => {
                            let sl = read_varint(sub, &mut sp)? as usize;
                            let name = std::str::from_utf8(sub.get(sp..sp + sl).ok_or_else(|| anyhow!("truncated stream name"))?)?.to_string();
                            out.streams.push(name);
                            sp += sl;
                        }
                        (_, w) => skip_field(sub, &mut sp, w)?,
                    }
                }
            }
            (_, w) => skip_field(buf, &mut pos, w)?,
        }
    }
    Ok(out)
}

/// Zero-copy protobuf slice extractor for `ReadRowsResponse.arrow_record_batch.serialized_record_batch`.
fn decode_read_rows_batch_slice(buf: &[u8]) -> Result<&[u8]> {
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let (field, wire) = ((tag >> 3) as u32, (tag & 7) as u32);
        match (field, wire) {
            (4, 2) => {
                let len = read_varint(buf, &mut pos)? as usize;
                let sub = buf.get(pos..pos + len).ok_or_else(|| anyhow!("truncated arrow_record_batch"))?;
                pos += len;
                let mut sp = 0;
                while sp < sub.len() {
                    let st = read_varint(sub, &mut sp)?;
                    match ((st >> 3) as u32, (st & 7) as u32) {
                        (1, 2) => {
                            let sl = read_varint(sub, &mut sp)? as usize;
                            return sub.get(sp..sp + sl).ok_or_else(|| anyhow!("truncated batch bytes"));
                        }
                        (_, w) => skip_field(sub, &mut sp, w)?,
                    }
                }
            }
            (_, w) => skip_field(buf, &mut pos, w)?,
        }
    }
    Ok(&[])
}

#[cfg(test)]
struct ReadRowsMsg {
    arrow_batch: Vec<u8>,
}

/// Decodes `ReadRowsResponse`:
/// - arrow_record_batch (4): message { serialized_record_batch (1): bytes }
#[cfg(test)]
fn decode_read_rows_resp(buf: &[u8]) -> Result<ReadRowsMsg> {
    Ok(ReadRowsMsg { arrow_batch: decode_read_rows_batch_slice(buf)?.to_vec() })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use arrow_array as aa;
    use arrow_schema::{DataType, Field as AField, Schema};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A Storage Read API whose table counts from 0 in batches of `rows`. Each
    /// answer takes `delay`, and later parts of the table come sooner.
    pub async fn mock(batches: usize, rows: usize, delay: Duration) -> String {
        let schema = Arc::new(Schema::new(vec![AField::new("id", DataType::Int64, true), AField::new("note", DataType::Utf8, true)]));
        let mut w = arrow_ipc::writer::StreamWriter::try_new(Vec::new(), &schema).unwrap();
        w.flush().unwrap();
        let mut parts = vec![w.get_ref().clone()];
        let mut at = parts[0].len();
        for b in 0..batches {
            let ids = (b * rows..(b + 1) * rows).map(|i| i as i64);
            let notes = ids.clone().map(|i| format!("a note about {i}"));
            let cols: Vec<aa::ArrayRef> = vec![Arc::new(aa::Int64Array::from_iter_values(ids)), Arc::new(aa::StringArray::from_iter_values(notes))];
            w.write(&aa::RecordBatch::try_new(schema.clone(), cols).unwrap()).unwrap();
            w.flush().unwrap();
            parts.push(w.get_ref()[at..].to_vec());
            at = w.get_ref().len();
        }
        let answer = move |asked: &[u8]| {
            let mut out = vec![];
            let nested = |field: u32, bytes: &[u8]| {
                let (mut inner, mut msg) = (vec![], vec![]);
                pb_bytes(&mut inner, 1, bytes);
                pb_bytes(&mut msg, field, &inner);
                msg
            };
            // A stream is called `s<number>/<count>`; a session ends with how many are wanted.
            let name = String::from_utf8_lossy(asked).split_once('s').and_then(|(_, n)| n.split_once('/').and_then(|(i, n)| Some((i.parse::<usize>().ok()?, n.parse::<usize>().ok()?))));
            let Some((i, n)) = name.filter(|_| asked.len() < 20) else {
                let n = *asked.last().unwrap();
                let mut session = nested(5, &parts[0]);
                (0..n).for_each(|i| session.extend(nested(10, format!("s{i}/{n}").as_bytes())));
                return (0, grpc_frame(&session));
            };
            let each = batches.div_ceil(n);
            parts[1..].iter().skip(i * each).take(each).for_each(|b| out.extend(grpc_frame(&nested(4, b))));
            (n - 1 - i, out)
        };
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let answer = Arc::new(answer);
        tokio::spawn(async move {
            while let Ok((mut c, _)) = l.accept().await {
                let answer = answer.clone();
                tokio::spawn(async move {
                    let mut b = vec![];
                    while c.read_buf(&mut b).await.is_ok_and(|n| n > 0) {
                        let Some(p) = b.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4) else { continue };
                        let head = String::from_utf8_lossy(&b[..p]).to_lowercase();
                        let n: usize = head.split("content-length: ").nth(1).and_then(|s| s.lines().next()?.parse().ok()).unwrap();
                        if b.len() < p + n { continue }
                        let (late, body) = answer(&b[p + 5..p + n]);
                        b.clear();
                        tokio::time::sleep(delay + Duration::from_millis(late as u64 * 20)).await;
                        _ = c.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", body.len()).as_bytes()).await;
                        _ = c.write_all(&body).await;
                    }
                });
            }
        });
        base
    }

    #[tokio::test]
    async fn the_answer_of_a_query_keeps_its_order() {
        let base = mock(40, 10, Duration::ZERO).await;
        let http = reqwest::Client::new();
        let auth = Arc::new(Auth::mock(http.clone(), vec![]));
        for (dataset, ordered) in [("_anon", true), ("shop", false)] {
            let mut ids = vec![];
            let table = TableRef::new("p", dataset, "t");
            let n = read_table(&http, &auth, &base, "p", &table, &[], None, |f| {
                ids.extend((0..f.len).map(|r| f.cols[0].num(r).unwrap() as i64));
                Ok(())
            });
            assert_eq!(n.await.unwrap(), 400);
            assert_eq!(ids.is_sorted(), ordered, "{dataset}");
            ids.sort_unstable();
            assert!(ids.into_iter().eq(0..400), "every row once");
        }
    }

    #[test]
    fn grpc_and_protobuf_wire_round_trips() {
        let req = encode_create_session("bill", &TableRef::new("p", "d", "t"), &["id".into()], 2);
        let framed = grpc_frame(&req);
        assert_eq!(unwrap_grpc_frame(&framed), Some(req.as_slice()));
        // Verify LZ4_FRAME (arrow_serialization_options field 3 -> buffer_compression field 2 = 1)
        // is encoded and max_stream_count (field 3 = 2) stays at the tail.
        assert_eq!(req[req.len() - 2..], [(3 << 3), 2]);
        assert!(req.windows(4).any(|w| w == [(3 << 3) | 2, 2, (2 << 3), 1]), "missing LZ4_FRAME compression option");

        let rr = encode_read_rows("s0", 1234);
        assert!(rr.windows(2).any(|w| w[0] == (2 << 3)), "offset field must be encoded when > 0");
        assert_eq!(encode_read_rows("s0", 0).len(), 4);

        // Synthesize a ReadSession protobuf with arrow_schema + 1 stream.
        let mut schema_msg = vec![];
        pb_bytes(&mut schema_msg, 1, b"SCHEMA_BYTES");
        let mut stream_msg = vec![];
        pb_string(&mut stream_msg, 1, "projects/p/locations/US/sessions/s/streams/0");
        let mut sess_pb = vec![];
        pb_bytes(&mut sess_pb, 5, &schema_msg);
        pb_bytes(&mut sess_pb, 10, &stream_msg);
        let sess = decode_read_session(&sess_pb).unwrap();
        assert_eq!(sess.arrow_schema, b"SCHEMA_BYTES");
        assert_eq!(sess.streams, ["projects/p/locations/US/sessions/s/streams/0"]);
    }

    #[test]
    fn decodes_arrow_ipc_stream_into_frame() {
        let schema = Arc::new(Schema::new(vec![
            AField::new("id", DataType::Int64, false),
            AField::new("city", DataType::Utf8, true),
        ]));
        let batch = aa::RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(aa::Int64Array::from(vec![10, 20])),
                Arc::new(aa::StringArray::from(vec![Some("Oslo"), None])),
            ],
        )
        .unwrap();

        let mut buf = Vec::new();
        {
            let mut w = arrow_ipc::writer::StreamWriter::try_new(&mut buf, &schema).unwrap();
            w.write(&batch).unwrap();
            w.finish().unwrap();
        }
        // Strip the trailing 8-byte EOS marker so decode_arrow_ipc_batch sees schema+batch.
        let trimmed = &buf[..buf.len() - 8];
        let mut row_msg = vec![];
        let mut batch_pb = vec![];
        pb_bytes(&mut batch_pb, 1, trimmed);
        pb_bytes(&mut row_msg, 4, &batch_pb);
        let parsed = decode_read_rows_resp(&row_msg).unwrap();
        let frame = decode_arrow_ipc_batch(&[], &parsed.arrow_batch).unwrap();
        assert_eq!(frame.len, 2);
        assert_eq!(frame.text(0, 0), "10");
        assert_eq!(frame.text(1, 0), "Oslo");
        assert!(frame.cols[1].is_null(1));
    }
}
