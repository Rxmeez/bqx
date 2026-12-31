//! `bqx doctor [--live] [--json]`: one-shot environment, BigQuery, storage,
//! and AI provider health check with actionable fix hints.
use crate::ai::{self, Provider, ProviderStatus};
use crate::bq::client::Client;
use crate::config::{self, Config};
use crate::store::Store;
use anyhow::Result;
use serde::Serialize;
use std::time::Instant;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
    Skip,
}

#[derive(Clone, Debug, Serialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProviderDiag {
    pub id: String,
    pub label: String,
    pub status: String,
    pub active: bool,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_cmd: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub version: String,
    pub checks: Vec<DoctorCheck>,
    pub ai_providers: Vec<ProviderDiag>,
}

impl DoctorReport {
    pub fn summarize(checks: Vec<DoctorCheck>, ai_providers: Vec<ProviderDiag>) -> Self {
        let ok = checks.iter().all(|c| c.status != CheckStatus::Fail);
        Self { ok, version: env!("BQX_VERSION").to_string(), checks, ai_providers }
    }

    pub fn format_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("bqx doctor — v{}\n\n", self.version));
        for c in &self.checks {
            let icon = match c.status {
                CheckStatus::Ok => "✓",
                CheckStatus::Warn => "!",
                CheckStatus::Fail => "✗",
                CheckStatus::Skip => "·",
            };
            let lat = c.latency_ms.map(|ms| format!(" ({ms}ms)")).unwrap_or_default();
            out.push_str(&format!("  {icon} {:<16} {}{lat}\n", c.name, c.detail));
            if let Some(fix) = &c.fix {
                out.push_str(&format!("    {:16} → {fix}\n", ""));
            }
        }
        if !self.ai_providers.is_empty() {
            out.push_str("\nAI Providers:\n");
            for p in &self.ai_providers {
                let icon = match p.status.as_str() {
                    "ready" => "✓",
                    "needs_login" => "!",
                    _ => "·",
                };
                let act = if p.active { " [active]" } else { "" };
                out.push_str(&format!("  {icon} {:<18} {}{act}\n", p.label, p.detail));
                if p.status == "needs_login"
                    && let Some(cmd) = &p.login_cmd
                {
                    out.push_str(&format!("    {:18} → run `{cmd}` (or press s in Space a p)\n", ""));
                }
            }
        }
        let fails = self.checks.iter().filter(|c| c.status == CheckStatus::Fail).count();
        let warns = self.checks.iter().filter(|c| c.status == CheckStatus::Warn).count();
        out.push_str(&format!(
            "\nSummary: {}\n",
            if fails == 0 && warns == 0 {
                "all checks passed".into()
            } else {
                format!("{fails} failed, {warns} warning(s)")
            }
        ));
        out
    }
}

pub fn run(cfg: &Config, explicit_project: Option<String>, live_ai: bool, as_json: bool) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let report = rt.block_on(collect_report(cfg, explicit_project, live_ai));
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", report.format_text());
    }
    if !report.ok {
        anyhow::bail!("bqx doctor found failing checks");
    }
    Ok(())
}

async fn collect_report(cfg: &Config, explicit_project: Option<String>, live_ai: bool) -> DoctorReport {
    let mut checks = Vec::new();

    // 1. Binary & version
    let exe = std::env::current_exe().ok().map(|p| p.display().to_string()).unwrap_or_else(|| "bqx".into());
    checks.push(DoctorCheck {
        name: "binary".into(),
        status: CheckStatus::Ok,
        detail: format!("{} ({exe})", env!("BQX_VERSION")),
        latency_ms: None,
        fix: None,
    });

    // 2. Config & cost guard
    let cfg_path = config::config_path();
    let cfg_exists = cfg_path.is_file();
    let project = crate::cli::resolve_project(explicit_project, cfg).ok();
    checks.push(DoctorCheck {
        name: "config".into(),
        status: if project.is_some() { CheckStatus::Ok } else { CheckStatus::Warn },
        detail: format!(
            "{} · project={} · confirm>${:.2} · cap={}GB",
            if cfg_exists { cfg_path.display().to_string() } else { "defaults (no config.toml)".into() },
            project.as_deref().unwrap_or("<none>"),
            cfg.confirm_above_usd,
            cfg.max_gb_billed
        ),
        latency_ms: None,
        fix: project.is_none().then(|| "Run `gcloud config set project <id>` or pass `--project=<id>`".into()),
    });

    // 3. Local SQLite store
    let data_dir = config::data_dir();
    match Store::open_readonly(&data_dir).or_else(|_| Store::open(&data_dir)) {
        Ok(store) => {
            let hist = store.history_len();
            checks.push(DoctorCheck {
                name: "store".into(),
                status: CheckStatus::Ok,
                detail: format!("{}/bqx.db · {} history entr{}", data_dir.display(), hist, if hist == 1 { "y" } else { "ies" }),
                latency_ms: None,
                fix: None,
            });
        }
        Err(e) => {
            checks.push(DoctorCheck {
                name: "store".into(),
                status: CheckStatus::Fail,
                detail: format!("SQLite store error: {e}"),
                latency_ms: None,
                fix: Some(format!("Check directory permissions for {}", data_dir.display())),
            });
        }
    }

    // 4. Team context file
    let ctx_paths = crate::context::load().sources;
    let notes = crate::knowledge::Bundle::load(&crate::util::expand_home(&cfg.knowledge_dir), &cfg.projects()).notes.len();
    let notes = if notes == 0 { String::new() } else { format!(" · {notes} notes in {}", cfg.knowledge_dir) };
    checks.push(DoctorCheck {
        name: "context".into(),
        status: CheckStatus::Ok,
        detail: if ctx_paths.is_empty() {
            format!("none found (optional){notes}")
        } else {
            ctx_paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ") + &notes
        },
        latency_ms: None,
        fix: ctx_paths.is_empty().then(|| "Optional: run `bqx context init` to share team SQL context".into()),
    });

    // 4b. Installed agent SKILL.md freshness check
    let skills = crate::cli::installed_skill_states();
    if skills.is_empty() {
        checks.push(DoctorCheck {
            name: "agent_skill".into(),
            status: CheckStatus::Ok,
            detail: "not installed (optional)".into(),
            latency_ms: None,
            fix: Some("Optional: run `bqx skill install --target=all` to install SKILL.md for Claude, Codex & Antigravity".into()),
        });
    } else {
        let stale: Vec<String> = skills
            .iter()
            .filter(|(_, _, _, fresh)| !fresh)
            .map(|(lbl, _, ver, _)| format!("{lbl} ({})", ver.as_deref().unwrap_or("unversioned")))
            .collect();
        let fresh_labels: Vec<&str> = skills.iter().filter(|(_, _, _, f)| *f).map(|(l, ..)| *l).collect();
        if stale.is_empty() {
            checks.push(DoctorCheck {
                name: "agent_skill".into(),
                status: CheckStatus::Ok,
                detail: format!("v{} up to date ({})", env!("CARGO_PKG_VERSION"), fresh_labels.join(", ")),
                latency_ms: None,
                fix: None,
            });
        } else {
            checks.push(DoctorCheck {
                name: "agent_skill".into(),
                status: CheckStatus::Warn,
                detail: format!("stale SKILL.md detected: {} (binary is v{})", stale.join(", "), env!("CARGO_PKG_VERSION")),
                latency_ms: None,
                fix: Some("Run `bqx skill install --target=all` to refresh installed SKILL.md files".into()),
            });
        }
    }

    // 5. GCP ADC + BigQuery reachability ($0 metadata check) + AI provider probes in parallel
    let ai_url = cfg.ai.url.clone();
    let ai_key_env = cfg.ai.api_key_env.clone();
    let ai_fut = ai::detect_providers(&ai_url, &ai_key_env);

    let bq_fut = async {
        let t0 = Instant::now();
        let client = match Client::live_check() {
            Ok(c) => c,
            Err(e) => return (Err(e), None, 0u64),
        };
        let auth_res = client.auth_token().await;
        let auth_ms = t0.elapsed().as_millis() as u64;
        if let Err(e) = auth_res {
            return (Err(e), None, auth_ms);
        }
        let Some(proj) = project.as_deref() else {
            return (Ok(()), None, auth_ms);
        };
        let t1 = Instant::now();
        let ds_res = client.datasets(proj).await.map(|v| (v.len(), t1.elapsed().as_millis() as u64));
        (Ok(()), Some(ds_res), auth_ms)
    };

    let (detected, (auth_res, ds_res, auth_ms)) = tokio::join!(ai_fut, bq_fut);

    match auth_res {
        Ok(()) => checks.push(DoctorCheck {
            name: "gcp_auth".into(),
            status: CheckStatus::Ok,
            detail: "Application Default Credentials valid".into(),
            latency_ms: Some(auth_ms),
            fix: None,
        }),
        Err(e) => checks.push(DoctorCheck {
            name: "gcp_auth".into(),
            status: CheckStatus::Fail,
            detail: e.to_string(),
            latency_ms: Some(auth_ms),
            fix: Some("Run `gcloud auth application-default login`".into()),
        }),
    }

    match ds_res {
        Some(Ok((count, ms))) => checks.push(DoctorCheck {
            name: "bigquery".into(),
            status: CheckStatus::Ok,
            detail: format!(
                "project {} reachable · {} dataset{} ($0 metadata check)",
                project.as_deref().unwrap_or(""),
                count,
                if count == 1 { "" } else { "s" }
            ),
            latency_ms: Some(ms),
            fix: None,
        }),
        Some(Err(e)) => checks.push(DoctorCheck {
            name: "bigquery".into(),
            status: CheckStatus::Fail,
            detail: e.to_string(),
            latency_ms: None,
            fix: Some("Verify project ID and BigQuery IAM permissions (`roles/bigquery.user`)".into()),
        }),
        None => checks.push(DoctorCheck {
            name: "bigquery".into(),
            status: CheckStatus::Skip,
            detail: "skipped (requires valid GCP auth and project)".into(),
            latency_ms: None,
            fix: None,
        }),
    }

    // 6. Storage Read API status
    checks.push(DoctorCheck {
        name: "storage_api".into(),
        status: CheckStatus::Ok,
        detail: if cfg.storage_read_api {
            "enabled by default for large fetches & Parquet exports".into()
        } else {
            "auto-enabled for multi-page CLI Parquet exports (set storage_read_api = true for all TUI loads)".into()
        },
        latency_ms: None,
        fix: None,
    });

    // 7. Active AI provider check + optional live round-trip ping
    let active_prov = Provider::parse(&cfg.ai.provider);
    let ai_providers: Vec<ProviderDiag> = detected
        .iter()
        .map(|d| ProviderDiag {
            id: d.provider.id().into(),
            label: d.provider.label().into(),
            status: match d.status {
                ProviderStatus::Ready => "ready".into(),
                ProviderStatus::NeedsLogin => "needs_login".into(),
                ProviderStatus::Unavailable => "unavailable".into(),
            },
            active: cfg.ai.enabled && d.provider == active_prov,
            detail: d.detail.clone(),
            login_cmd: d.provider.login_cmd().map(|c| c.join(" ")),
        })
        .collect();

    if !cfg.ai.enabled {
        checks.push(DoctorCheck {
            name: "ai_active".into(),
            status: CheckStatus::Skip,
            detail: "No AI (disabled in config)".into(),
            latency_ms: None,
            fix: None,
        });
    } else {
        let det = detected.iter().find(|d| d.provider == active_prov);
        match det.map(|d| d.status) {
            Some(ProviderStatus::Ready) => {
                if live_ai {
                    let client = ai::Ai::configured(&cfg.ai.url, &cfg.ai.provider, &cfg.ai.api_key_env, &cfg.ai.effort);
                    let model = if cfg.ai.ask_model.trim().is_empty() {
                        active_prov.default_ask_model().to_string()
                    } else {
                        cfg.ai.ask_model.clone()
                    };
                    match client.verify_live(&model).await {
                        Ok(ms) => checks.push(DoctorCheck {
                            name: "ai_active".into(),
                            status: CheckStatus::Ok,
                            detail: format!("{} ({model} · effort={}) live check passed", active_prov.badge(), cfg.ai.effort),
                            latency_ms: Some(ms),
                            fix: None,
                        }),
                        Err(e) => checks.push(DoctorCheck {
                            name: "ai_active".into(),
                            status: CheckStatus::Warn,
                            detail: format!("{} ({model}) live check failed: {e}", active_prov.badge()),
                            latency_ms: None,
                            fix: Some("Open Space a p in bqx to test or switch AI provider".into()),
                        }),
                    }
                } else {
                    checks.push(DoctorCheck {
                        name: "ai_active".into(),
                        status: CheckStatus::Ok,
                        detail: format!(
                            "{} ({} · effort={}) ready (pass --live for end-to-end ping)",
                            active_prov.badge(),
                            cfg.ai.ask_model,
                            cfg.ai.effort
                        ),
                        latency_ms: None,
                        fix: None,
                    });
                }
            }
            Some(ProviderStatus::NeedsLogin) => {
                let cmd = active_prov.login_cmd().map(|c| c.join(" ")).unwrap_or_else(|| "login".into());
                checks.push(DoctorCheck {
                    name: "ai_active".into(),
                    status: CheckStatus::Warn,
                    detail: format!("{} is installed but not signed in", active_prov.badge()),
                    latency_ms: None,
                    fix: Some(format!("Run `{cmd}` or open Space a p in bqx and press s")),
                });
            }
            _ => checks.push(DoctorCheck {
                name: "ai_active".into(),
                status: CheckStatus::Warn,
                detail: format!(
                    "{} unavailable ({})",
                    active_prov.badge(),
                    det.map(|d| d.detail.as_str()).unwrap_or("not detected")
                ),
                latency_ms: None,
                fix: Some("Open Space a p in bqx to pick another provider or turn AI off".into()),
            }),
        }
    }

    DoctorReport::summarize(checks, ai_providers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_summarizes_status_and_formats_cleanly() {
        let ok_rep = DoctorReport::summarize(
            vec![
                DoctorCheck {
                    name: "gcp_auth".into(),
                    status: CheckStatus::Ok,
                    detail: "ADC valid".into(),
                    latency_ms: Some(42),
                    fix: None,
                },
                DoctorCheck {
                    name: "ai_active".into(),
                    status: CheckStatus::Warn,
                    detail: "Antigravity not signed in".into(),
                    latency_ms: None,
                    fix: Some("Run `agy login`".into()),
                },
            ],
            vec![ProviderDiag {
                id: "antigravity".into(),
                label: "Antigravity (agy CLI)".into(),
                status: "needs_login".into(),
                active: true,
                detail: "Not signed in".into(),
                login_cmd: Some("agy login".into()),
            }],
        );
        assert!(ok_rep.ok, "warnings should not mark doctor failed");
        let txt = ok_rep.format_text();
        assert!(txt.contains("✓ gcp_auth") && txt.contains("(42ms)") && txt.contains("→ Run `agy login`"), "{txt}");
        assert!(txt.contains("Antigravity (agy CLI)") && txt.contains("[active]"), "{txt}");

        let fail_rep = DoctorReport::summarize(
            vec![DoctorCheck {
                name: "gcp_auth".into(),
                status: CheckStatus::Fail,
                detail: "No credentials".into(),
                latency_ms: None,
                fix: Some("Run gcloud auth application-default login".into()),
            }],
            vec![],
        );
        assert!(!fail_rep.ok);
        let j = serde_json::to_value(&fail_rep).unwrap();
        assert_eq!(j["ok"], false);
        assert_eq!(j["checks"][0]["status"], "fail");
    }
}
