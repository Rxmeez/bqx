//! Headless CLI / pipe mode: `bqx -e "SELECT ..." --format=csv|tsv|jsonl|parquet`.
//! Uses the exact same ADC auth, config, and cost guard as the interactive TUI.
use crate::bq::client::{Client, RunOpts, Source};
use crate::bq::types::{Param, Ty};
use crate::config::Config;
use crate::export::{Format, Writer};
use crate::grid::frame::Frame;
use crate::util;
use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutFormat {
    Csv,
    Tsv,
    Jsonl,
    Parquet,
}

impl OutFormat {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "csv" => Ok(Self::Csv),
            "tsv" => Ok(Self::Tsv),
            "jsonl" | "ndjson" | "json" => Ok(Self::Jsonl),
            "parquet" => Ok(Self::Parquet),
            other => bail!("Unknown format '{other}'. Use csv, tsv, jsonl or parquet"),
        }
    }

    pub fn from_path(p: &std::path::Path) -> Option<Self> {
        p.extension().and_then(|e| e.to_str()).and_then(|e| Self::parse(e).ok())
    }
}

pub struct ExecOpts {
    pub sql: String,
    pub project: Option<String>,
    pub location: Option<String>,
    pub format: OutFormat,
    pub output: Option<PathBuf>,
    pub dry_run: bool,
    pub yes: bool,
    pub max_gb: Option<f64>,
    pub params: Vec<Param>,
    pub storage_api: bool,
}

/// Parses `name=value` or `name:TYPE=value` into a named BigQuery `Param`.
pub fn parse_param(s: &str) -> Result<Param> {
    let (lhs, val) = s.split_once('=').ok_or_else(|| anyhow::anyhow!("Parameter must be name=value or name:TYPE=value: {s}"))?;
    let (name, ty) = match lhs.split_once(':') {
        Some((n, t)) => (n.trim(), Ty::parse(&t.trim().to_ascii_uppercase())),
        None => (lhs.trim(), infer_ty(val)),
    };
    anyhow::ensure!(!name.is_empty(), "Parameter name cannot be empty: {s}");
    Ok(Param { name: name.into(), ty, value: val.into() })
}

fn infer_ty(v: &str) -> Ty {
    if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") {
        Ty::Bool
    } else if v.parse::<i64>().is_ok() && (v.len() < 2 || !v.starts_with('0')) {
        Ty::Int
    } else if v.parse::<f64>().is_ok() && v.contains('.') {
        Ty::Float
    } else if chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok() {
        Ty::Date
    } else {
        Ty::String
    }
}

pub fn run(cfg: &Config, exec: ExecOpts) -> Result<()> {
    let project = exec
        .project
        .or_else(|| cfg.project.clone())
        .or_else(crate::bq::auth::gcloud_project)
        .filter(|p| !p.is_empty())
        .context("No Google Cloud project set. Pass --project=<id> or configure gcloud")?;
    if exec.format == OutFormat::Parquet && exec.output.is_none() {
        bail!("--format=parquet requires --output=<file.parquet>");
    }

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build()?;
    rt.block_on(async move {
        let bq = Client::new()?;
        let max_gb = exec.max_gb.unwrap_or(cfg.max_gb_billed);
        let opts = RunOpts {
            params: exec.params,
            location: exec.location.or_else(|| cfg.location.clone()),
            max_bytes: (max_gb > 0.0).then_some((max_gb * (1u64 << 30) as f64) as u64),
            slice: false,
        };
        let dry = bq.dry_run(&project, &exec.sql, &opts).await?;
        let cost = util::cost(dry.bytes, cfg.usd_per_tib);
        if exec.dry_run {
            let price = if dry.unknown { "$ ? (unknown)".into() } else { util::usd(cost) };
            println!("statement: {}", dry.statement);
            println!("bytes:     {} ({})", util::bytes(dry.bytes), dry.bytes);
            println!("estimate:  {price}");
            if !dry.tables.is_empty() {
                let ts: Vec<String> = dry.tables.iter().map(|t| t.full()).collect();
                println!("tables:    {}", ts.join(", "));
            }
            return Ok(());
        }
        // Cost guard holds in headless mode too: refuse expensive or unknown-cost queries without --yes.
        if !exec.yes && (dry.unknown || cost > cfg.confirm_above_usd) {
            if dry.unknown {
                bail!("Refusing to run query with unknown cost in headless mode. Pass --yes to proceed");
            }
            bail!(
                "Query scans {} (~{}), above confirm_above_usd ({}). Pass --yes to proceed",
                util::bytes(dry.bytes),
                util::usd(cost),
                util::usd(cfg.confirm_above_usd)
            );
        }

        let started = bq.start(&project, &exec.sql, &opts, 5000).await?;
        let first = match started.first {
            Some(p) => p,
            None => bq.wait(&started.job, 5000).await?,
        };
        if first.frame.fields.is_empty() {
            if let Some(n) = first.affected {
                eprintln!("{n} rows affected");
            }
            return Ok(());
        }

        let fields = Arc::new(first.frame.fields.clone());
        let total = first.total;
        let use_storage = (exec.storage_api || cfg.storage_read_api) && total > first.frame.len as u64;

        match exec.output {
            Some(path) if exec.format != OutFormat::Tsv => {
                let fmt = match exec.format {
                    OutFormat::Csv => Format::Csv,
                    OutFormat::Jsonl => Format::Jsonl,
                    OutFormat::Parquet => Format::Parquet,
                    OutFormat::Tsv => unreachable!(),
                };
                if use_storage && let Ok(job) = bq.job(&started.job).await && let Some(dest) = job.dest {
                    if fmt == Format::Parquet {
                        let mut pw: Option<Writer> = None;
                        let res = bq
                            .read_table_storage_batches(&project, &dest, &[], None, |schema, batch| {
                                let w = match pw.as_mut() {
                                    Some(w) => w,
                                    None => pw.insert(Writer::create_parquet_arrow(&path, schema)?),
                                };
                                w.write_arrow_batch(&batch)
                            })
                            .await;
                        if res.is_ok() {
                            if let Some(w) = pw {
                                w.finish()?;
                            }
                            return Ok(());
                        }
                    } else {
                        let mut w = Writer::create(&path, fmt, &fields)?;
                        let res = bq.read_table_storage(&project, &dest, &[], None, |f| w.write(&f)).await;
                        if res.is_ok() {
                            w.finish()?;
                            return Ok(());
                        }
                    }
                }
                let mut w = Writer::create(&path, fmt, &fields)?;
                let mut have = first.frame.len as u64;
                w.write(&first.frame)?;
                let src = Source::Job(started.job);
                while have < total {
                    let (f, _) = bq.rows(&src, &fields, have, 20_000.min(total - have)).await?;
                    if f.len == 0 {
                        break;
                    }
                    have += f.len as u64;
                    w.write(&f)?;
                }
                w.finish()?;
            }
            other => {
                let mut out: Box<dyn Write> = match other {
                    Some(p) => Box::new(std::io::BufWriter::new(std::fs::File::create(&p)?)),
                    None => Box::new(std::io::BufWriter::new(std::io::stdout().lock())),
                };
                write_header(&mut out, &fields, exec.format)?;
                if use_storage && let Ok(job) = bq.job(&started.job).await && let Some(dest) = job.dest {
                    let res = bq.read_table_storage(&project, &dest, &[], None, |f| write_stream_rows(&mut out, &f, exec.format)).await;
                    if res.is_ok() {
                        out.flush()?;
                        return Ok(());
                    }
                }
                let mut have = first.frame.len as u64;
                write_stream_rows(&mut out, &first.frame, exec.format)?;
                let src = Source::Job(started.job);
                while have < total {
                    let (f, _) = bq.rows(&src, &fields, have, 20_000.min(total - have)).await?;
                    if f.len == 0 {
                        break;
                    }
                    have += f.len as u64;
                    write_stream_rows(&mut out, &f, exec.format)?;
                }
                out.flush()?;
            }
        }
        Ok(())
    })
}

fn write_header(out: &mut dyn Write, fields: &[crate::bq::types::Field], fmt: OutFormat) -> Result<()> {
    match fmt {
        OutFormat::Csv => {
            let mut w = csv::WriterBuilder::new().from_writer(vec![]);
            w.write_record(fields.iter().map(|f| f.name.as_str()))?;
            out.write_all(&w.into_inner()?)?;
        }
        OutFormat::Tsv => {
            let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
            writeln!(out, "{}", names.join("\t"))?;
        }
        OutFormat::Jsonl | OutFormat::Parquet => {}
    }
    Ok(())
}

pub fn write_stream_rows(out: &mut dyn Write, f: &Frame, fmt: OutFormat) -> Result<()> {
    match fmt {
        OutFormat::Csv => {
            let mut w = csv::WriterBuilder::new().from_writer(out);
            let mut buf = String::new();
            for r in 0..f.len {
                for c in &f.cols {
                    buf.clear();
                    c.write(r, &mut buf);
                    w.write_field(&buf)?;
                }
                w.write_record(None::<&[u8]>)?;
            }
            w.flush()?;
        }
        OutFormat::Tsv => {
            let mut buf = String::new();
            for r in 0..f.len {
                for (i, c) in f.cols.iter().enumerate() {
                    if i > 0 {
                        out.write_all(b"\t")?;
                    }
                    buf.clear();
                    c.write(r, &mut buf);
                    if buf.bytes().any(|b| matches!(b, b'\t' | b'\n' | b'\r')) {
                        let clean = buf.replace(['\t', '\n', '\r'], " ");
                        out.write_all(clean.as_bytes())?;
                    } else {
                        out.write_all(buf.as_bytes())?;
                    }
                }
                out.write_all(b"\n")?;
            }
        }
        OutFormat::Jsonl => {
            let mut buf = String::with_capacity(f.cols.len() * 24);
            for r in 0..f.len {
                buf.clear();
                crate::export::write_json_row(f, r, &mut buf);
                buf.push('\n');
                out.write_all(buf.as_bytes())?;
            }
        }
        OutFormat::Parquet => bail!("Parquet cannot stream to stdout"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bq::types::Field;

    #[test]
    fn parses_formats_and_params() {
        assert_eq!(OutFormat::parse("CSV").unwrap(), OutFormat::Csv);
        assert_eq!(OutFormat::parse("ndjson").unwrap(), OutFormat::Jsonl);
        assert_eq!(OutFormat::parse("tsv").unwrap(), OutFormat::Tsv);
        assert_eq!(OutFormat::parse("parquet").unwrap(), OutFormat::Parquet);
        assert!(OutFormat::parse("xml").is_err());

        let p = parse_param("limit=10").unwrap();
        assert_eq!((p.name.as_str(), p.ty, p.value.as_str()), ("limit", Ty::Int, "10"));
        let p = parse_param("day:DATE=2026-01-01").unwrap();
        assert_eq!((p.name.as_str(), p.ty, p.value.as_str()), ("day", Ty::Date, "2026-01-01"));
        let p = parse_param("zip=00123").unwrap();
        assert_eq!(p.ty, Ty::String);
    }

    #[test]
    fn streams_csv_tsv_and_jsonl() {
        let mut f = Frame::new(vec![Field::new("id", Ty::Int), Field::new("name", Ty::String)]);
        f.cols[0].push_int(1);
        f.cols[1].push_str("a,b");
        f.len = 1;

        let mut csv_out = vec![];
        write_header(&mut csv_out, &f.fields, OutFormat::Csv).unwrap();
        write_stream_rows(&mut csv_out, &f, OutFormat::Csv).unwrap();
        assert_eq!(String::from_utf8(csv_out).unwrap(), "id,name\n1,\"a,b\"\n");

        let mut tsv_out = vec![];
        write_header(&mut tsv_out, &f.fields, OutFormat::Tsv).unwrap();
        write_stream_rows(&mut tsv_out, &f, OutFormat::Tsv).unwrap();
        assert_eq!(String::from_utf8(tsv_out).unwrap(), "id\tname\n1\ta,b\n");

        let mut json_out = vec![];
        write_stream_rows(&mut json_out, &f, OutFormat::Jsonl).unwrap();
        assert_eq!(String::from_utf8(json_out).unwrap(), "{\"id\":1,\"name\":\"a,b\"}\n");
    }
}
