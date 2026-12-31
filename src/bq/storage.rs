//! Optional BigQuery Storage Read API fast path (Arrow IPC over gRPC/HTTP2).
//!
//! Uses `reqwest`'s existing HTTP/2 + rustls stack and a minimal wire-format
//! codec for `BigQueryRead/CreateReadSession` and `BigQueryRead/ReadRows`,
//! avoiding heavy protobuf/tonic build dependencies while decoding Arrow
//! `RecordBatch`es directly into columnar `Frame` storage.
use super::auth::Auth;
use super::types::{Field, TableRef};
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
/// They lose the order of the rows, so `ordered` asks for a single one.
#[allow(clippy::too_many_arguments)]
pub async fn read_table_batches(
    http: &reqwest::Client,
    auth: &Arc<Auth>,
    endpoint: &str,
    billing_project: &str,
    table: &TableRef,
    limit: Option<u64>,
    ordered: bool,
    mut on_batch: impl FnMut(Arc<Schema>, aa::RecordBatch) -> Result<()>,
) -> Result<u64> {
    let mut attempt = 0;
    let (token, resp) = loop {
        attempt += 1;
        let token = auth.token().await?;
        let max_streams = if ordered || limit.is_some_and(|l| l <= 50_000) { 1 } else { 4 };
        let req_bytes = encode_create_session(billing_project, table, max_streams);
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
                let res = read_one_stream(&http, &endpoint, &token, &stream_name, &schema_bytes, &tx, &stop, &seen, limit).await;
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
            Ok((schema, mut batch)) => {
                // Batches come whole, and the last one can go past the limit.
                let room = limit.map_or(u64::MAX, |m| m - total_rows);
                if batch.num_rows() as u64 > room {
                    batch = batch.slice(0, room as usize);
                }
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
    schema_bytes: &[u8],
    tx: &tokio::sync::mpsc::Sender<Result<(Arc<Schema>, aa::RecordBatch)>>,
    stop: &AtomicBool,
    seen: &AtomicU64,
    limit: Option<u64>,
) -> Result<()> {
    let req = encode_read_rows(stream_name, 0);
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
/// Streams Arrow IPC record batches straight into `on_batch` as columnar `Frame`s
/// with these `fields`: Arrow does not tell JSON from text, or a range from a struct.
#[allow(clippy::too_many_arguments)]
pub async fn read_table(
    http: &reqwest::Client,
    auth: &Arc<Auth>,
    endpoint: &str,
    billing_project: &str,
    table: &TableRef,
    fields: &[Field],
    limit: Option<u64>,
    ordered: bool,
    mut on_batch: impl FnMut(Frame) -> Result<()>,
) -> Result<u64> {
    let mut known = false;
    read_table_batches(http, auth, endpoint, billing_project, table, limit, ordered, |schema, batch| {
        let mut frame = Frame::new(fields.to_vec());
        if !known {
            let arrow = crate::export::frame_from_arrow_schema(&schema);
            let kinds = |f: &Frame| f.cols.iter().map(|c| std::mem::discriminant(&c.data)).collect::<Vec<_>>();
            anyhow::ensure!(kinds(&arrow) == kinds(&frame), "Storage Read API: other columns than expected");
            known = true;
        }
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
///     - `arrow_serialization_options` (3): `buffer_compression` (2) = `1` (LZ4_FRAME)
/// - max_stream_count (3): `streams`
fn encode_create_session(billing: &str, table: &TableRef, max_streams: u32) -> Vec<u8> {
    let mut session = Vec::new();
    pb_int(&mut session, 3, 2); // DataFormat::ARROW = 2
    pb_string(&mut session, 6, &format!("projects/{}/datasets/{}/tables/{}", table.project, table.dataset, table.table));
    let mut opts = Vec::new();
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
    use crate::bq::types::Ty;
    use arrow_array as aa;
    use arrow_schema::{DataType, Field as AField, Schema};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A Storage Read API whose tables count from 0 in batches of `rows`. Each
    /// answer takes `delay`, and later parts of the table come sooner. The
    /// streams of a table called `broken` end halfway, `closed` has none. The
    /// same rows also come as pages of JSON, as the answer of any job too.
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
            let text = String::from_utf8_lossy(asked);
            let name = text.split_once(['s', 'b']).and_then(|(_, n)| n.split_once('/').and_then(|(i, n)| Some((i.parse::<usize>().ok()?, n.parse::<usize>().ok()?))));
            let Some((i, n)) = name.filter(|_| asked.len() < 20) else {
                let n = *asked.last().unwrap();
                let mut session = nested(5, &parts[0]);
                let kind = if text.contains("tables/broken") { 'b' } else { 's' };
                (0..n).for_each(|i| session.extend(nested(10, format!("{kind}{i}/{n}").as_bytes())));
                return (0, grpc_frame(&session), text.contains("tables/closed"));
            };
            let each = batches.div_ceil(n);
            parts[1..].iter().skip(i * each).take(each).for_each(|b| out.extend(grpc_frame(&nested(4, b))));
            (n - 1 - i, out, text.contains('b'))
        };
        let page = move |line: &str| {
            let arg = |k: &str| line.split(['?', '&', ' ']).find_map(|x| x.strip_prefix(k)).and_then(|n| n.parse::<usize>().ok());
            let (Some(from), Some(want)) = (arg("startindex="), arg("maxresults=")) else {
                return r#"{"configuration":{"query":{"destinationTable":{"projectId":"p","datasetId":"_anon","tableId":"t"}}}}"#.to_string();
            };
            let all = batches * rows;
            let rows: Vec<_> = (from..all.min(from + want.min(20_000))).map(|i| format!(r#"{{"f":[{{"v":"{i}"}},{{"v":"a note about {i}"}}]}}"#)).collect();
            format!(r#"{{"totalRows":"{all}","rows":[{}]}}"#, rows.join(","))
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
                        if head.starts_with("get ") {
                            let body = page(head.lines().next().unwrap());
                            b.clear();
                            _ = c.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}", body.len()).as_bytes()).await;
                            continue;
                        }
                        let n: usize = head.split("content-length: ").nth(1).and_then(|s| s.lines().next()?.parse().ok()).unwrap();
                        if b.len() < p + n { continue }
                        let (late, body, broken) = answer(&b[p + 5..p + n]);
                        b.clear();
                        if broken {
                            // A session is refused, rows stop in the middle of a batch.
                            let half = if body.len() < 5000 { 0 } else { body.len() / 2 + 7 };
                            _ = c.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", body.len()).as_bytes()).await;
                            _ = c.write_all(&body[..half]).await;
                            return;
                        }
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
    async fn one_stream_keeps_the_order_and_several_lose_no_row() {
        let base = mock(40, 10, Duration::ZERO).await;
        let http = reqwest::Client::new();
        let auth = Arc::new(Auth::mock(http.clone(), vec![]));
        let fields = [Field::new("id", Ty::Int), Field::new("note", Ty::Json)];
        let table = TableRef::new("p", "shop", "t");
        // Batches have ten rows, and a limit may end within one.
        for (ordered, limit) in [(true, None), (false, None), (true, Some(123)), (true, Some(130))] {
            let mut ids = vec![];
            let n = read_table(&http, &auth, &base, "p", &table, &fields, limit, ordered, |f| {
                assert_eq!(f.fields, fields);
                ids.extend((0..f.len).map(|r| f.cols[0].num(r).unwrap() as i64));
                Ok(())
            });
            let want = limit.unwrap_or(400);
            assert_eq!(n.await.unwrap(), want);
            assert_eq!(ids.is_sorted(), ordered);
            ids.sort_unstable();
            assert!(ids.into_iter().eq(0..want as i64), "every row once");
        }
        // Whoever expects other columns reads pages instead.
        for other in [vec![], vec![Field::new("id", Ty::String), Field::new("note", Ty::String)]] {
            assert!(read_table(&http, &auth, &base, "p", &table, &other, None, true, |_| panic!("no rows")).await.is_err());
        }
    }

    #[test]
    fn grpc_and_protobuf_wire_round_trips() {
        let req = encode_create_session("bill", &TableRef::new("p", "d", "t"), 2);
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

    /// Rows of every type, read from BigQuery in one stream, in several and in
    /// pages: all must hold the same. The rows are made up, so nothing is billed.
    /// BQX_PROJECT=.. [ROWS=60000] cargo test --release live_rows -- --ignored --nocapture
    #[test]
    #[ignore = "needs BigQuery"]
    fn live_rows() {
        use crate::bq::client::{Client, RunOpts, Source};
        use crate::grid::frame::Frame;
        use futures::StreamExt;
        let project = std::env::var("BQX_PROJECT").unwrap();
        let rows: u64 = std::env::var("ROWS").map_or(60_000, |r| r.parse().unwrap());
        let sql = include_str!("live_rows.sql").replace("@thousands", &(rows / 1000).to_string());
        let lines = |f: &Frame, name: &str| {
            let path = std::env::temp_dir().join(format!("bqx-live-{}-{name}.jsonl", std::process::id()));
            let mut w = crate::export::Writer::create(&path, crate::export::Format::Jsonl, &f.fields).unwrap();
            w.write(f).unwrap();
            w.finish().unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            text.lines().map(str::to_string).collect::<Vec<_>>()
        };
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            // More than nothing may never be billed, whatever the query says.
            let (bq, o) = (Client::new().unwrap(), RunOpts { max_bytes: Some(1), ..Default::default() });
            let dry = bq.dry_run(&project, &sql, &o).await.unwrap();
            assert!(dry.bytes == 0 && !dry.unknown && dry.statement == "SELECT", "not free");
            let (job, first) = bq.start_wait(&project, &sql, &o, 0).await.unwrap();
            assert_eq!(first.total, rows);
            // Steps of the AI open with a result that is read again like this.
            let again = bq.wait(&job, 5).await.unwrap();
            assert!(again.total == rows && again.frame.len == 5 && !again.frame.fields.is_empty());
            let (src, fields) = (Source::Job(job), Arc::new(first.frame.fields.clone()));
            let table = bq.stored(&src).await.unwrap().unwrap();

            let at = std::time::Instant::now();
            let mut pages = Frame::new((*fields).clone());
            let mut s = bq.rows_stream(src, fields.clone(), 0, rows);
            while let Some((start, res, _)) = s.next().await {
                assert_eq!(start, pages.len as u64);
                pages.append(res.unwrap().0);
            }
            println!("pages: {} rows in {:?}", pages.len, at.elapsed());
            let want = lines(&pages, "pages");
            assert_eq!(want.len() as u64, rows);

            for (name, ordered, limit) in [("one", true, None), ("several", false, None), ("part", true, Some(rows / 3))] {
                let at = std::time::Instant::now();
                let (mut all, mut batches) = (Frame::new((*fields).clone()), 0);
                let n = bq
                    .read_table_storage(&project, &table, &fields, limit, ordered, |f| {
                        assert_eq!(f.fields, all.fields);
                        batches += 1;
                        all.append(f);
                        Ok(())
                    })
                    .await
                    .unwrap();
                println!("{name}: {n} rows in {batches} batches, {:?}", at.elapsed());
                let (mut got, mut want) = (lines(&all, name), want[..limit.unwrap_or(rows) as usize].to_vec());
                println!("{name}: in the order of the pages: {}", got == want);
                if !ordered {
                    got.sort_unstable();
                    want.sort_unstable();
                }
                assert_eq!(got.len(), want.len());
                if let Some((g, w)) = got.iter().zip(&want).find(|(g, w)| g != w) {
                    panic!("{name} differs\nstream {g}\npages  {w}");
                }
            }
        });
    }
}
