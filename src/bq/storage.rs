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
use futures::StreamExt;
use std::io::Cursor;

const ENDPOINT: &str = "https://bigquerystorage.googleapis.com";
const CREATE_SESSION: &str = "/google.cloud.bigquery.storage.v1.BigQueryRead/CreateReadSession";
const READ_ROWS: &str = "/google.cloud.bigquery.storage.v1.BigQueryRead/ReadRows";

/// Reads all rows (or up to `limit`) from a BigQuery table using the Storage Read API.
/// Streams Arrow IPC record batches straight into `on_batch`.
pub async fn read_table(
    http: &reqwest::Client,
    auth: &Auth,
    billing_project: &str,
    table: &TableRef,
    selected_fields: &[String],
    limit: Option<u64>,
    mut on_batch: impl FnMut(Frame) -> Result<()>,
) -> Result<u64> {
    let token = auth.token().await?;
    let req_bytes = encode_create_session(billing_project, table, selected_fields, 1);
    let resp = http
        .post(format!("{ENDPOINT}{CREATE_SESSION}"))
        .bearer_auth(&token)
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .body(grpc_frame(&req_bytes))
        .send()
        .await
        .context("Storage Read API: CreateReadSession failed")?;
    check_grpc_http(&resp)?;
    let body = resp.bytes().await?;
    let payload = unwrap_grpc_frame(&body).context("Storage Read API: invalid CreateReadSession frame")?;
    let session = decode_read_session(payload)?;
    if session.streams.is_empty() || session.arrow_schema.is_empty() {
        return Ok(0);
    }

    let mut total_rows = 0u64;
    for stream_name in &session.streams {
        let token = auth.token().await?;
        let req = encode_read_rows(stream_name, 0);
        let resp = http
            .post(format!("{ENDPOINT}{READ_ROWS}"))
            .bearer_auth(&token)
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(grpc_frame(&req))
            .send()
            .await
            .context("Storage Read API: ReadRows failed")?;
        check_grpc_http(&resp)?;

        let mut buf: Vec<u8> = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            buf.extend_from_slice(&chunk);
            while buf.len() >= 5 {
                let compressed = buf[0];
                let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
                if buf.len() < 5 + len {
                    break;
                }
                let frame_data: Vec<u8> = buf.drain(..5 + len).skip(5).collect();
                if compressed != 0 {
                    bail!("Storage Read API: compressed gRPC frames are not supported");
                }
                let msg = decode_read_rows_resp(&frame_data)?;
                if msg.arrow_batch.is_empty() {
                    continue;
                }
                let frame = decode_arrow_ipc_batch(&session.arrow_schema, &msg.arrow_batch)?;
                let got = frame.len as u64;
                if got > 0 {
                    on_batch(frame)?;
                    total_rows += got;
                    if limit.is_some_and(|m| total_rows >= m) {
                        return Ok(total_rows);
                    }
                }
            }
        }
    }
    Ok(total_rows)
}

fn check_grpc_http(resp: &reqwest::Response) -> Result<()> {
    if !resp.status().is_success() {
        bail!("Storage Read API returned HTTP {}", resp.status());
    }
    if let Some(st) = resp.headers().get("grpc-status").and_then(|v| v.to_str().ok())
        && st != "0"
    {
        let msg = resp.headers().get("grpc-message").and_then(|v| v.to_str().ok()).unwrap_or("gRPC error");
        bail!("Storage Read API error ({st}): {msg}");
    }
    Ok(())
}

/// Decodes a BigQuery Storage Arrow schema message + record batch message into a `Frame`.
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
///   - read_options (7): repeated `selected_fields` (1)
/// - max_stream_count (3): `streams`
fn encode_create_session(billing: &str, table: &TableRef, selected_fields: &[String], max_streams: u32) -> Vec<u8> {
    let mut session = Vec::new();
    pb_int(&mut session, 3, 2); // DataFormat::ARROW = 2
    pb_string(&mut session, 6, &format!("projects/{}/datasets/{}/tables/{}", table.project, table.dataset, table.table));
    if !selected_fields.is_empty() {
        let mut opts = Vec::new();
        for f in selected_fields {
            pb_string(&mut opts, 1, f);
        }
        pb_bytes(&mut session, 7, &opts);
    }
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

struct ReadRowsMsg {
    arrow_batch: Vec<u8>,
}

/// Decodes `ReadRowsResponse`:
/// - arrow_record_batch (4): message { serialized_record_batch (1): bytes }
fn decode_read_rows_resp(buf: &[u8]) -> Result<ReadRowsMsg> {
    let mut arrow_batch = vec![];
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
                            arrow_batch = sub.get(sp..sp + sl).ok_or_else(|| anyhow!("truncated batch bytes"))?.to_vec();
                            sp += sl;
                        }
                        (_, w) => skip_field(sub, &mut sp, w)?,
                    }
                }
            }
            (_, w) => skip_field(buf, &mut pos, w)?,
        }
    }
    Ok(ReadRowsMsg { arrow_batch })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array as aa;
    use arrow_schema::{DataType, Field as AField, Schema};
    use std::sync::Arc;

    #[test]
    fn grpc_and_protobuf_wire_round_trips() {
        let req = encode_create_session("bill", &TableRef::new("p", "d", "t"), &["id".into()], 2);
        let framed = grpc_frame(&req);
        assert_eq!(unwrap_grpc_frame(&framed), Some(req.as_slice()));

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
