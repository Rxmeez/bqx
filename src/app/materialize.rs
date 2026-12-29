//! Materialize query results or a filtered/sorted slice into a BigQuery table.
use super::overlay::{Input, Overlay};
use super::state::*;
use super::{App, Msg, Tone};
use crate::bq::client::{Source, WriteDisposition};
use crate::bq::types::*;
use crate::grid::remote::Remote;
use crate::util;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent};

/// Dialog state for materializing results (or uploading a local file) into a BigQuery table.
pub struct SaveTable {
    pub key: u64,
    pub dest: Input,
    pub disp: WriteDisposition,
    /// SQL that will be materialized into `dest` (empty when uploading a local file).
    pub sql: String,
    /// Local `.parquet`/`.csv`/`.tsv`/`.jsonl` file being uploaded directly via `load_file`.
    pub source_file: Option<std::path::PathBuf>,
    /// Dry-run bytes for `sql` (or `Ok(0)` for free local loads), or an error.
    pub price: Option<Result<u64, String>>,
    /// Second Enter required when cost exceeds limit or write disposition overwrites.
    pub armed: bool,
    pub note: Option<String>,
}

/// Parses `dataset.table` or `project.dataset.table` into a `TableRef`.
pub fn parse_dest(s: &str, default_project: &str) -> Result<TableRef, String> {
    let clean = s.trim().trim_matches('`');
    let parts: Vec<&str> = clean.split('.').map(str::trim).filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        [d, t] if !default_project.is_empty() => Ok(TableRef::new(default_project, d, t)),
        [p, d, t] => Ok(TableRef::new(p, d, t)),
        _ => Err("Enter dataset.table or project.dataset.table".into()),
    }
}

impl App {
    /// Opens the dialog to save the active query or result slice to a BigQuery table.
    pub(super) fn save_table_dialog(&mut self) {
        let project = self.project.clone();
        let default_ds = self.cat.datasets.get(&project).and_then(|v| v.first()).map_or("dataset", |d| d.id.as_str()).to_string();
        let stem: String = self.tabs[self.active]
            .title
            .split('.')
            .next()
            .unwrap_or("table")
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
            .collect();
        let suggested = format!("{default_ds}.{stem}");

        // Direct TUI upload for local `.parquet`/`.csv`/`.tsv`/`.jsonl` files!
        if let TabKind::File(g) = &self.tabs[self.active].kind
            && let Some(path) = g.source_file.clone()
        {
            if let Err(e) = crate::bq::client::load_format_for(&path) {
                return self.toast(Tone::Bad, e.to_string());
            }
            let key = self.id();
            self.overlay = Some(Overlay::SaveTable(Box::new(SaveTable {
                key,
                dest: Input::new(suggested),
                disp: WriteDisposition::Empty,
                sql: String::new(),
                source_file: Some(path),
                price: Some(Ok(0)),
                armed: false,
                note: None,
            })));
            return;
        }
        let suggested = format!("{suggested}_out");

        let q_sql = match &self.tabs[self.active].kind {
            TabKind::Query(q) if !q.sql.trim().is_empty() => Some(q.sql.clone()),
            _ => None,
        };
        let (base_sql, src, remote_opt, fields, visible_cols, filters, sorts) = if let Some(g) = self.grid() {
            let root = g.sheets.len() == 1;
            if !root {
                return self.toast(Tone::Info, "Go back to the result sheet (q) or press e in a BigQuery slice to materialize");
            }
            let src = g.source.clone();
            let remote_opt = g.remote.clone();
            let s = g.top();
            let has_local_ops = !s.filters.is_empty() || !s.sorts.is_empty() || s.cols.iter().any(|c| c.hidden);
            (
                q_sql,
                src,
                remote_opt,
                s.frame.fields.clone(),
                if has_local_ops { Some(s.visible_src()) } else { None },
                s.filters.clone(),
                s.sorts.clone(),
            )
        } else if let Some(q) = self.q().filter(|q| !q.statement_text().trim().is_empty()) {
            (Some(q.statement_text().to_string()), None, None, vec![], None, vec![], vec![])
        } else {
            return self.toast(Tone::Info, "Write or run a query first");
        };

        let key = self.id();
        let dlg = SaveTable {
            key,
            dest: Input::new(suggested),
            disp: WriteDisposition::Empty,
            sql: base_sql.clone().unwrap_or_default(),
            source_file: None,
            price: None,
            armed: false,
            note: None,
        };
        self.overlay = Some(Overlay::SaveTable(Box::new(dlg)));

        let bq = self.bq.clone();
        let billing = self.bill_to();
        let params = self.q().map(|q| q.param_list()).unwrap_or_default();
        let o = self.opts(params);
        let need_remote = remote_opt.is_some() || visible_cols.is_some() || !filters.is_empty() || !sorts.is_empty();
        self.spawn(|tx| async move {
            let res = async {
                let sql = if !need_remote && let Some(s) = base_sql {
                    s
                } else if let Some(src) = src {
                    let mut rem = remote_opt.unwrap_or_else(|| Remote::new(src.clone()));
                    for f in &filters {
                        rem.filter(f, &fields);
                    }
                    for &(c, desc) in &sorts {
                        rem.order.push(crate::grid::remote::order(&fields[c], desc));
                    }
                    let table = match &rem.base {
                        Source::Table(t) => format!("`{}`", t.full()),
                        Source::Job(j) => {
                            let d = bq.job(j).await?.dest.ok_or_else(|| anyhow::anyhow!("The stored result is no longer available"))?;
                            format!("`{}`", d.full())
                        }
                    };
                    let col_refs: Vec<&Field> = visible_cols.as_ref().map_or_else(Vec::new, |v| v.iter().map(|&i| &fields[i]).collect());
                    rem.rows(&table, visible_cols.as_ref().map(|_| col_refs.as_slice()), false)
                } else {
                    base_sql.ok_or_else(|| anyhow::anyhow!("No SQL or BigQuery source to materialize"))?
                };
                let d = bq.dry_run(&billing, &sql, &o).await?;
                anyhow::Ok((sql, d.bytes))
            }
            .await;
            _ = tx.send(Msg::SaveTablePriced { key, res });
        });
    }

    pub(super) fn save_table_priced(&mut self, key: u64, res: anyhow::Result<(String, u64)>) {
        let Some(Overlay::SaveTable(s)) = &mut self.overlay else { return };
        if s.key != key {
            return;
        }
        match res {
            Ok((sql, bytes)) => {
                s.sql = sql;
                s.price = Some(Ok(bytes));
            }
            Err(e) => s.price = Some(Err(e.to_string())),
        }
    }

    pub(super) fn save_table_key(&mut self, k: KeyEvent) {
        let Some(Overlay::SaveTable(mut s)) = self.overlay.take() else { return };
        match k.code {
            K::Tab => {
                s.disp = s.disp.next(1);
                s.armed = false;
                s.note = None;
            }
            K::BackTab => {
                s.disp = s.disp.next(-1);
                s.armed = false;
                s.note = None;
            }
            K::Enter => {
                let dest = match parse_dest(&s.dest.text, &self.project) {
                    Ok(d) => d,
                    Err(e) => {
                        s.note = Some(e);
                        self.overlay = Some(Overlay::SaveTable(s));
                        return;
                    }
                };
                let bytes = match &s.price {
                    Some(Ok(b)) => *b,
                    Some(Err(e)) => {
                        s.note = Some(e.clone());
                        self.overlay = Some(Overlay::SaveTable(s));
                        return;
                    }
                    None => {
                        s.note = Some("Wait for the dry run to finish".into());
                        self.overlay = Some(Overlay::SaveTable(s));
                        return;
                    }
                };
                let cost = util::cost(bytes, self.cfg.usd_per_tib);
                let risky = self.cfg.read_only_guard || cost > self.cfg.confirm_above_usd || s.disp == WriteDisposition::Truncate;
                if risky && !s.armed {
                    s.armed = true;
                    s.note = Some(if s.disp == WriteDisposition::Truncate {
                        format!("This will overwrite {}. Press Enter again to approve", dest.full())
                    } else if cost > self.cfg.confirm_above_usd {
                        format!("Estimated {} exceeds your limit. Press Enter again to approve write to {}", util::usd(cost), dest.full())
                    } else {
                        format!("Read-only guard: press Enter again to approve writing ({}) to {}", s.disp.label(), dest.full())
                    });
                    self.overlay = Some(Overlay::SaveTable(s));
                    return;
                }
                let (bq, billing, sql, disp, source_file) = (self.bq.clone(), self.bill_to(), s.sql, s.disp, s.source_file);
                if let Some(path) = source_file {
                    let loc = self.cfg.location.clone();
                    self.toast(Tone::Info, format!("Uploading {} → {}…", path.file_name().unwrap_or_default().to_string_lossy(), dest.full()));
                    self.spawn(|tx| async move {
                        let res = bq.load_file(&billing, &dest, &path, disp, None, loc.as_deref()).await;
                        _ = tx.send(Msg::Materialized { dest, res });
                    });
                    return;
                }
                let params = self.q().map(|q| q.param_list()).unwrap_or_default();
                let o = self.opts(params);
                self.toast(Tone::Info, format!("Writing to {}…", dest.full()));
                self.spawn(|tx| async move {
                    let res = bq.materialize(&billing, &sql, &dest, disp, &o).await;
                    _ = tx.send(Msg::Materialized { dest, res });
                });
                return;
            }
            _ => {
                if s.dest.key(k) {
                    s.armed = false;
                    s.note = None;
                }
            }
        }
        self.overlay = Some(Overlay::SaveTable(s));
    }

    pub(super) fn materialized(&mut self, dest: TableRef, res: anyhow::Result<Job>) {
        match res {
            Ok(j) => {
                if j.billed > 0 {
                    let _ = self.store.add_spend(&j.id.id, j.created, j.billed);
                    self.spend_today = self.store.spend_since(util::midnight_ms());
                }
                self.fetch_table(&dest, true);
                self.toast(Tone::Good, format!("Saved to {} ({})", dest.full(), util::duration(j.elapsed())));
            }
            Err(e) => self.toast(Tone::Bad, format!("Save to table failed: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_table_names_parse() {
        assert_eq!(parse_dest("shop.out", "p").unwrap(), TableRef::new("p", "shop", "out"));
        assert_eq!(parse_dest("`other.shop.out`", "p").unwrap(), TableRef::new("other", "shop", "out"));
        assert!(parse_dest("just_one", "p").is_err());
        assert!(parse_dest("a.b.c.d", "p").is_err());
    }
}
