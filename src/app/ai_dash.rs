//! Phase 1 & 2: Seamless AI provider switcher + AI Mini-Dashboard Builder
//! with an editable Blueprint Preview and free BigQuery dry-run verification.
use super::action::Action;
use super::overlay::{Input, Overlay};
use super::state::*;
use super::{App, Msg, Tone};
use crate::ai::{self, ALL_EFFORTS, ALL_PROVIDERS, Blueprint, BlueprintWidget, Effort, Provider, ProviderStatus};
use crate::bq::types::*;
use crate::dashboard::{self, DATE_PRESETS, DashFilter, DashboardDef, WidgetDef};
use crate::values::Column;
use futures::FutureExt;
use futures::stream::StreamExt;
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use tokio::task::AbortHandle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiSetupFocus {
    Providers,
    Model,
    Effort,
}

/// Live connection-test status inside the AI Connection Studio.
#[derive(Clone, Debug, Default)]
pub enum AiTestState {
    #[default]
    Idle,
    Running(u64, Instant),
    Ok(String),
    Err(String),
}

/// Interactive two-pane AI Connection Studio: choose No AI or any provider,
/// pick model + reasoning effort level, sign in interactively, test connection,
/// and save directly to `config.toml`.
pub struct AiSetupState {
    /// `0` = No AI (Off), `1..=6` = `ALL_PROVIDERS[sel - 1]`.
    pub sel: usize,
    pub focus: AiSetupFocus,
    pub model_idx: usize,
    pub effort_idx: usize,
    pub ghost: bool,
    pub custom_model: Input,
    pub editing_model: bool,
    pub test_state: AiTestState,
}

impl AiSetupState {
    pub fn provider(&self) -> Option<Provider> {
        self.sel.checked_sub(1).and_then(|i| ALL_PROVIDERS.get(i).copied())
    }

    pub fn effort(&self) -> Effort {
        ALL_EFFORTS.get(self.effort_idx).copied().unwrap_or(Effort::Medium)
    }

    pub fn status_for(&self, detected: &[ai::DetectedProvider]) -> Option<ProviderStatus> {
        let p = self.provider()?;
        detected.iter().find(|d| d.provider == p).map(|d| d.status)
    }

    pub fn chosen_model(&self, detected: &[ai::DetectedProvider], live_models: &[String], active_prov: Provider) -> String {
        let Some(p) = self.provider() else { return String::new() };
        let models = self.models_for(detected, live_models, active_prov);
        if !self.custom_model.text.trim().is_empty() {
            self.custom_model.text.trim().to_string()
        } else {
            models.get(self.model_idx).cloned().unwrap_or_else(|| p.default_ask_model().into())
        }
    }

    /// Available model choices for the currently highlighted provider.
    pub fn models_for(&self, detected: &[ai::DetectedProvider], live_models: &[String], active_prov: Provider) -> Vec<String> {
        let Some(p) = self.provider() else { return vec![] };
        if let Some(d) = detected.iter().find(|d| d.provider == p)
            && !d.models.is_empty()
        {
            return d.models.clone();
        }
        if p == active_prov && !live_models.is_empty() {
            return live_models.to_vec();
        }
        p.curated_models().iter().map(|s| (*s).into()).collect()
    }

    pub fn sync_model_for(&mut self, cfg_model: &str, detected: &[ai::DetectedProvider], live_models: &[String], active_prov: Provider) {
        let models = self.models_for(detected, live_models, active_prov);
        self.editing_model = false;
        if let Some(pos) = models.iter().position(|m| m == cfg_model) {
            self.model_idx = pos;
        } else {
            self.model_idx = 0;
        }
        let chosen = models.get(self.model_idx).cloned().unwrap_or_default();
        self.custom_model = Input::new(chosen);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiDashPhase {
    /// Step 1: User describes the monitoring problem.
    Prompt,
    /// Step 1b: Grounding tables & asking AI for a compact JSON blueprint.
    Planning,
    /// Step 2: Editable Blueprint Preview before any SQL is generated.
    Blueprint,
    /// Step 2b: User is typing a quick tweak to the blueprint.
    Revising,
    /// Step 2c: User is inline-editing a single blueprint widget's title & goal.
    EditingWidget,
    /// Step 3: Per-widget SQL generation + free BigQuery dry-run repair.
    Generating,
}

#[derive(Clone, Debug)]
pub struct WidgetProgress {
    pub title: String,
    pub step: String,
    pub bytes: Option<u64>,
    pub done: bool,
    pub failed: bool,
    pub started: Option<Instant>,
    pub took_ms: Option<u64>,
    pub attempt: u8,
    pub draft: String,
}

/// Completed Stage 1 output: structured blueprint + grounded table context.
pub struct BlueprintReady {
    pub blueprint: Blueprint,
    pub tables_notes: String,
    pub value_notes: String,
    pub values: Vec<Column>,
    pub tables: Vec<TableRef>,
    /// Notes about them and about the terms of the request.
    pub team_ctx: String,
}

pub struct AiDashState {
    pub phase: AiDashPhase,
    pub prompt: Input,
    pub revise: Input,
    pub edit_title: Input,
    pub edit_goal: Input,
    pub edit_field: usize,
    pub blueprint: Option<Blueprint>,
    pub sel: usize,
    pub team_ctx: String,
    pub tables_notes: String,
    pub value_notes: String,
    pub values: Vec<Column>,
    pub tables: Vec<TableRef>,
    pub gen_id: u64,
    pub step_msg: String,
    pub since: Option<Instant>,
    pub plan_steps: Vec<(String, bool)>,
    pub thinking: String,
    pub show_thinking: bool,
    pub think_since: Option<Instant>,
    pub thought_ms: Option<u64>,
    pub plan_chars: usize,
    pub progress: Vec<WidgetProgress>,
    pub error: Option<String>,
    pub stop: Option<AbortHandle>,
    /// When true, appends generated widgets into the active `DashboardTab`.
    pub append_to_active: bool,
}

impl AiDashState {
    pub fn new(append_to_active: bool) -> Self {
        Self {
            phase: AiDashPhase::Prompt,
            prompt: Input::default(),
            revise: Input::default(),
            edit_title: Input::default(),
            edit_goal: Input::default(),
            edit_field: 0,
            blueprint: None,
            sel: 0,
            tables_notes: String::new(),
            team_ctx: String::new(),
            value_notes: String::new(),
            values: vec![],
            tables: vec![],
            gen_id: 0,
            step_msg: String::new(),
            since: None,
            plan_steps: vec![],
            thinking: String::new(),
            show_thinking: false,
            think_since: None,
            thought_ms: None,
            plan_chars: 0,
            progress: vec![],
            error: None,
            stop: None,
            append_to_active,
        }
    }

    pub fn cancel_work(&mut self) {
        if let Some(h) = self.stop.take() {
            h.abort();
        }
    }
}

/// Marks an approval that covers rows of results.
const DATA: &str = " +data";

impl App {
    /// Unique approval key for any hosted/remote AI provider (`None` for local).
    pub fn ai_remote_key(&self) -> Option<String> {
        if self.ai.client.is_local() {
            None
        } else {
            let data = if self.cfg.ai.read_results { DATA } else { "" };
            Some(format!("{}:{}{data}", self.ai.client.provider().id(), self.ai.client.effective_url()))
        }
    }

    /// Whether the user has agreed to send schemas and queries to this AI, and
    /// rows of results if those are meant to go too.
    pub fn ai_approved(&self, chat: bool) -> bool {
        let (Some(k), yes) = (self.ai_remote_key(), self.ai.confirmed_remote.as_deref()) else { return true };
        let bare = |k: &str| k.trim_end_matches(DATA).to_string();
        yes == Some(k.as_str()) || !(chat && self.cfg.ai.read_results) && yes.map(bare) == Some(bare(&k))
    }

    /// Probes local CLIs (`claude`, `codex`, `gemini`), API keys, and Ollama asynchronously.
    pub fn fetch_providers(&self) {
        let (url, key_env) = (self.cfg.ai.url.clone(), self.cfg.ai.api_key_env.clone());
        self.spawn(|tx| async move {
            let list = ai::detect_providers(&url, &key_env).await;
            _ = tx.send(Msg::Providers(list));
        });
    }

    /// Opens the two-pane AI Connection Studio (No AI, providers with logos, model & effort).
    pub fn open_ai_provider_picker(&mut self) {
        self.fetch_providers();
        let active = self.ai.client.provider();
        let sel = if !self.cfg.ai.enabled {
            0
        } else {
            ALL_PROVIDERS.iter().position(|&p| p == active).map_or(1, |i| i + 1)
        };
        let eff = Effort::parse(&self.cfg.ai.effort);
        let effort_idx = ALL_EFFORTS.iter().position(|&e| e == eff).unwrap_or(1);
        let mut st = AiSetupState {
            sel,
            focus: AiSetupFocus::Providers,
            model_idx: 0,
            effort_idx,
            ghost: self.cfg.ai.ghost,
            custom_model: Input::default(),
            editing_model: false,
            test_state: AiTestState::Idle,
        };
        st.sync_model_for(&self.cfg.ai.ask_model, &self.ai.detected, &self.ai.models, active);
        self.overlay = Some(Overlay::AiSetup(Box::new(st)));
    }

    pub(super) fn ai_setup_key(&mut self, k: KeyEvent) {
        let Some(Overlay::AiSetup(mut st)) = self.overlay.take() else { return };
        let active_prov = self.ai.client.provider();
        let count = 1 + ALL_PROVIDERS.len();
        if st.editing_model {
            match k.code {
                K::Esc => st.editing_model = false,
                K::Enter => {
                    st.editing_model = false;
                    self.apply_ai_setup(*st);
                    return;
                }
                _ => _ = st.custom_model.key(k),
            }
            self.overlay = Some(Overlay::AiSetup(st));
            return;
        }
        match k.code {
            K::Esc => return,
            K::Enter => {
                if let Some(p) = st.provider()
                    && st.status_for(&self.ai.detected) == Some(ProviderStatus::NeedsLogin)
                    && p.login_cmd().is_some()
                {
                    self.overlay = Some(Overlay::AiSetup(st));
                    self.start_ai_login(p);
                    return;
                }
                self.apply_ai_setup(*st);
                return;
            }
            K::Char('s') => {
                if let Some(p) = st.provider()
                    && p.login_cmd().is_some()
                {
                    self.overlay = Some(Overlay::AiSetup(st));
                    self.start_ai_login(p);
                    return;
                }
            }
            K::Char('t') if st.provider().is_some() => {
                self.overlay = Some(Overlay::AiSetup(st));
                self.ai_setup_test();
                return;
            }
            K::Tab => {
                st.focus = if st.provider().is_none() {
                    AiSetupFocus::Providers
                } else {
                    match st.focus {
                        AiSetupFocus::Providers => AiSetupFocus::Model,
                        AiSetupFocus::Model => AiSetupFocus::Effort,
                        AiSetupFocus::Effort => AiSetupFocus::Providers,
                    }
                };
            }
            K::BackTab => {
                st.focus = if st.provider().is_none() {
                    AiSetupFocus::Providers
                } else {
                    match st.focus {
                        AiSetupFocus::Providers => AiSetupFocus::Effort,
                        AiSetupFocus::Model => AiSetupFocus::Providers,
                        AiSetupFocus::Effort => AiSetupFocus::Model,
                    }
                };
            }
            K::Down | K::Char('j') => {
                st.sel = (st.sel + 1) % count;
                st.test_state = AiTestState::Idle;
                st.sync_model_for(&self.cfg.ai.ask_model, &self.ai.detected, &self.ai.models, active_prov);
            }
            K::Up | K::Char('k') => {
                st.sel = (st.sel + count - 1) % count;
                st.test_state = AiTestState::Idle;
                st.sync_model_for(&self.cfg.ai.ask_model, &self.ai.detected, &self.ai.models, active_prov);
            }
            K::Left | K::Char('h') => match st.focus {
                AiSetupFocus::Model | AiSetupFocus::Providers if st.provider().is_some() => {
                    let models = st.models_for(&self.ai.detected, &self.ai.models, active_prov);
                    if !models.is_empty() {
                        st.model_idx = (st.model_idx + models.len() - 1) % models.len();
                        st.custom_model = Input::new(models[st.model_idx].clone());
                        st.test_state = AiTestState::Idle;
                    }
                }
                AiSetupFocus::Effort if st.provider().is_some() => {
                    st.effort_idx = (st.effort_idx + ALL_EFFORTS.len() - 1) % ALL_EFFORTS.len();
                    st.test_state = AiTestState::Idle;
                }
                _ => {}
            },
            K::Right | K::Char('l') => match st.focus {
                AiSetupFocus::Model | AiSetupFocus::Providers if st.provider().is_some() => {
                    let models = st.models_for(&self.ai.detected, &self.ai.models, active_prov);
                    if !models.is_empty() {
                        st.model_idx = (st.model_idx + 1) % models.len();
                        st.custom_model = Input::new(models[st.model_idx].clone());
                        st.test_state = AiTestState::Idle;
                    }
                }
                AiSetupFocus::Effort if st.provider().is_some() => {
                    st.effort_idx = (st.effort_idx + 1) % ALL_EFFORTS.len();
                    st.test_state = AiTestState::Idle;
                }
                _ => {}
            },
            K::Char('m') if st.provider().is_some() => {
                let models = st.models_for(&self.ai.detected, &self.ai.models, active_prov);
                if !models.is_empty() {
                    st.model_idx = (st.model_idx + 1) % models.len();
                    st.custom_model = Input::new(models[st.model_idx].clone());
                }
            }
            K::Char('e') if st.provider().is_some() => {
                st.effort_idx = (st.effort_idx + 1) % ALL_EFFORTS.len();
            }
            K::Char('1') if st.provider().is_some() => st.effort_idx = 0,
            K::Char('2') if st.provider().is_some() => st.effort_idx = 1,
            K::Char('3') if st.provider().is_some() => st.effort_idx = 2,
            K::Char('4') if st.provider().is_some() => st.effort_idx = 3,
            K::Char('g') if st.provider().is_some_and(Provider::supports_ghost) => st.ghost = !st.ghost,
            K::Char('/') if st.provider().is_some() => st.editing_model = true,
            _ => {}
        }
        self.overlay = Some(Overlay::AiSetup(st));
    }

    /// Queues an interactive CLI sign-in (`agy login`, `claude auth login`, `codex login`)
    /// so the main loop cleanly suspends the TUI, gives the user a full terminal to
    /// complete OAuth/token paste, and returns seamlessly to `bqx`.
    pub fn start_ai_login(&mut self, prov: Provider) {
        let Some(cmd) = prov.login_cmd() else {
            return self.toast(Tone::Info, format!("{} uses an API key or local server rather than CLI sign-in", prov.badge()));
        };
        if let Some(bin) = prov.cli_bin()
            && ai::which_bin(bin).is_none()
        {
            return self.toast(Tone::Bad, format!("`{bin}` CLI is not installed on PATH yet"));
        }
        self.ai_login_cmd = Some((prov, cmd.iter().map(|s| (*s).to_string()).collect()));
    }

    /// Called by `main.rs` right after interactive CLI sign-in returns to the TUI.
    pub fn after_ai_login(&mut self, prov: Provider, res: anyhow::Result<()>) {
        // Clear cached detection so the spinner reflects a fresh live probe.
        self.ai.detected.clear();
        self.fetch_providers();
        self.fetch_models();
        match res {
            Ok(()) => {
                self.toast(Tone::Good, format!("{} sign-in finished — verifying connection…", prov.badge()));
                if matches!(self.overlay, Some(Overlay::AiSetup(_))) {
                    self.ai_setup_test();
                }
            }
            Err(e) => {
                if let Some(Overlay::AiSetup(st)) = &mut self.overlay {
                    st.test_state = AiTestState::Err(e.to_string());
                }
                self.toast(Tone::Bad, format!("Sign-in failed: {e}"));
            }
        }
    }

    /// Runs an end-to-end live verification for the provider/model currently highlighted
    /// in the AI Connection Studio.
    pub fn ai_setup_test(&mut self) {
        let active_prov = self.ai.client.provider();
        let (prov, eff, model) = {
            let Some(Overlay::AiSetup(st)) = &self.overlay else { return };
            let Some(p) = st.provider() else { return };
            (p, st.effort(), st.chosen_model(&self.ai.detected, &self.ai.models, active_prov))
        };
        let id = self.id();
        if let Some(Overlay::AiSetup(st)) = &mut self.overlay {
            st.test_state = AiTestState::Running(id, Instant::now());
        }
        let client = ai::Ai::configured(&self.cfg.ai.url, prov.id(), &self.cfg.ai.api_key_env, eff.id());
        let model_c = model.clone();
        self.spawn(move |tx| async move {
            let res = client.verify_live(&model_c).await;
            _ = tx.send(Msg::AiTestDone { id, provider: prov, model: model_c, res });
        });
    }

    pub(super) fn on_ai_test_done(&mut self, id: u64, prov: Provider, model: String, res: anyhow::Result<u64>) {
        // Refresh detected badges whenever a check completes so Ready / NeedsLogin stays truthful.
        self.fetch_providers();
        if let Some(Overlay::AiSetup(st)) = &mut self.overlay
            && matches!(st.test_state, AiTestState::Running(tid, _) if tid == id)
        {
            match res {
                Ok(ms) => {
                    st.test_state = AiTestState::Ok(format!("Verified {} ({model}) in {:.1}s — ready to use!", prov.badge(), ms as f64 / 1000.0));
                }
                Err(e) => {
                    st.test_state = AiTestState::Err(e.to_string());
                }
            }
            return;
        }
        // Background verification triggered after clicking Apply: surface result clearly via toast.
        match res {
            Ok(ms) => {
                self.ai.ask_ready = true;
                self.toast(Tone::Good, format!("✓ {} ({model}) verified in {:.1}s — ready to use", prov.badge(), ms as f64 / 1000.0));
            }
            Err(e) => {
                self.ai.ask_ready = false;
                self.toast(Tone::Warn, format!("{} check failed: {} · click ✦ {} to sign in or fix", prov.badge(), crate::util::one_line(&e.to_string(), 72), prov.badge()));
            }
        }
    }

    pub fn apply_ai_setup(&mut self, st: AiSetupState) {
        let Some(p) = st.provider() else {
            self.stop_ai();
            self.timers.ghost_at = None;
            let _ = self.enter("ai.enabled", "false");
            self.ai.ready = false;
            self.ai.ask_ready = false;
            self.toast(Tone::Info, "AI turned off (No AI). Click ⊘ No AI anytime to re-enable");
            return;
        };
        let eff = st.effort();
        let active_prov = self.ai.client.provider();
        let chosen_model = st.chosen_model(&self.ai.detected, &self.ai.models, active_prov);
        let _ = self.enter("ai.enabled", "true");
        let _ = self.enter("ai.effort", eff.id());
        if p.supports_ghost() {
            let _ = self.enter("ai.ghost", if st.ghost { "true" } else { "false" });
        }
        self.use_provider(p, &chosen_model);
        // Automatically verify the selected provider + model end-to-end so the user knows immediately if it works.
        let id = self.id();
        let client = self.ai.client.clone();
        let model_c = chosen_model.clone();
        self.spawn(move |tx| async move {
            let res = client.verify_live(&model_c).await;
            _ = tx.send(Msg::AiTestDone { id, provider: p, model: model_c, res });
        });
        self.toast(Tone::Info, format!("Checking {} ({chosen_model} · {} effort)…", p.badge(), eff.label()));
    }

    /// Makes `p` the one that answers, and finds out whether it can.
    pub(super) fn use_provider(&mut self, p: Provider, model: &str) {
        let _ = self.enter("ai.provider", p.id());
        let _ = self.enter("ai.ask_model", model);
        self.ai.client = ai::Ai::configured(&self.cfg.ai.url, &self.cfg.ai.provider, &self.cfg.ai.api_key_env, &self.cfg.ai.effort);
        self.ai.confirmed_remote = None;
        self.ai.ask_ready = false;
        self.ai.ready = false;
        // Antigravity counts its models separately.
        self.ai.limits.stale();
        self.fetch_models();
        self.fetch_providers();
    }

    // ---- Phase 2: AI Mini-Dashboard Builder ----------------------------

    pub fn open_ai_dashboard(&mut self, append_to_active: bool) {
        if let Some((saved_prompt, saved_append)) = self.ai.pending_dash_prompt.take() {
            let mut st = AiDashState::new(saved_append && matches!(self.tab().kind, TabKind::Dashboard(_)));
            st.prompt = Input::new(saved_prompt);
            self.overlay = Some(Overlay::AiDash(Box::new(st)));
            if self.need_ai(Action::AiDashboard) {
                self.ai_dash_start_plan(None);
            }
            return;
        }
        let append = append_to_active && matches!(self.tab().kind, TabKind::Dashboard(_));
        self.overlay = Some(Overlay::AiDash(Box::new(AiDashState::new(append))));
    }

    pub(super) fn ai_dash_key(&mut self, k: KeyEvent) {
        let Some(Overlay::AiDash(mut st)) = self.overlay.take() else { return };
        let ctrl = k.modifiers.contains(M::CONTROL);
        let shift = k.modifiers.contains(M::SHIFT);
        // Ctrl+P switches AI provider right from the dialog!
        if ctrl && k.code == K::Char('p') {
            st.cancel_work();
            self.open_ai_provider_picker();
            return;
        }
        match st.phase {
            AiDashPhase::Prompt => {
                let newline = (k.code == K::Enter && (shift || k.modifiers.contains(M::ALT)))
                    || (ctrl && k.code == K::Char('j'));
                if newline {
                    st.error = None;
                    st.prompt.insert_newline();
                    self.overlay = Some(Overlay::AiDash(st));
                    return;
                }
                match k.code {
                    K::Esc => return,
                    K::Up => st.prompt.move_vert(-1, 96, shift),
                    K::Down => st.prompt.move_vert(1, 96, shift),
                    K::Enter => {
                        let req = st.prompt.expanded().trim().to_string();
                        if req.is_empty() {
                            st.error = Some("Describe what you want to monitor (e.g. \"daily orders and revenue by status\")".into());
                            self.overlay = Some(Overlay::AiDash(st));
                            return;
                        }
                        let append = st.append_to_active;
                        self.overlay = Some(Overlay::AiDash(st));
                        if !self.need_ai(Action::AiDashboard) {
                            // Preserve the typed prompt so approving remote AI resumes planning immediately.
                            self.ai.pending_dash_prompt = Some((req, append));
                            return;
                        }
                        self.ai_dash_start_plan(None);
                        return;
                    }
                    _ => {
                        st.error = None;
                        st.prompt.key_multiline(k);
                    }
                }
            }
            AiDashPhase::Planning | AiDashPhase::Generating => {
                if k.code == K::Char('t') {
                    st.show_thinking = !st.show_thinking;
                    self.overlay = Some(Overlay::AiDash(st));
                    return;
                }
                if k.code == K::Esc {
                    st.cancel_work();
                    if st.blueprint.is_some() {
                        st.phase = AiDashPhase::Blueprint;
                        st.step_msg.clear();
                        self.overlay = Some(Overlay::AiDash(st));
                    } else {
                        st.phase = AiDashPhase::Prompt;
                        st.step_msg.clear();
                        self.overlay = Some(Overlay::AiDash(st));
                    }
                    return;
                }
            }
            AiDashPhase::Revising => {
                let newline = (k.code == K::Enter && (shift || k.modifiers.contains(M::ALT)))
                    || (ctrl && k.code == K::Char('j'));
                if newline {
                    st.revise.insert_newline();
                    self.overlay = Some(Overlay::AiDash(st));
                    return;
                }
                match k.code {
                    K::Esc => {
                        st.phase = AiDashPhase::Blueprint;
                        st.revise = Input::default();
                    }
                    K::Up => st.revise.move_vert(-1, 96, shift),
                    K::Down => st.revise.move_vert(1, 96, shift),
                    K::Enter => {
                        let tweak = st.revise.expanded().trim().to_string();
                        st.revise = Input::default();
                        if tweak.is_empty() {
                            st.phase = AiDashPhase::Blueprint;
                        } else {
                            self.overlay = Some(Overlay::AiDash(st));
                            self.ai_dash_start_plan(Some(tweak));
                            return;
                        }
                    }
                    _ => _ = st.revise.key_multiline(k),
                }
            }
            AiDashPhase::EditingWidget => match k.code {
                K::Esc => st.phase = AiDashPhase::Blueprint,
                K::Tab | K::BackTab | K::Up | K::Down => st.edit_field = 1 - st.edit_field,
                K::Enter => {
                    if let Some(w) = st.blueprint.as_mut().and_then(|b| b.widgets.get_mut(st.sel)) {
                        let t = st.edit_title.text.trim();
                        if !t.is_empty() {
                            w.title = t.to_string();
                        }
                        let g = st.edit_goal.text.trim();
                        if !g.is_empty() {
                            w.goal = g.to_string();
                        }
                    }
                    st.phase = AiDashPhase::Blueprint;
                }
                _ => {
                    if st.edit_field == 0 {
                        st.edit_title.key(k);
                    } else {
                        st.edit_goal.key(k);
                    }
                }
            },
            AiDashPhase::Blueprint => {
                let n = st.blueprint.as_ref().map_or(0, |b| b.widgets.len());
                match k.code {
                    K::Esc => return,
                    K::Down | K::Char('j') if n > 0 => st.sel = (st.sel + 1) % n,
                    K::Up | K::Char('k') if n > 0 => st.sel = (st.sel + n - 1) % n,
                    K::Char(' ') => {
                        if let Some(w) = st.blueprint.as_mut().and_then(|b| b.widgets.get_mut(st.sel)) {
                            w.enabled = !w.enabled;
                        }
                    }
                    K::Char('v') => {
                        if let Some(w) = st.blueprint.as_mut().and_then(|b| b.widgets.get_mut(st.sel)) {
                            w.cycle_kind();
                        }
                    }
                    K::Char('w') => {
                        if let Some(w) = st.blueprint.as_mut().and_then(|b| b.widgets.get_mut(st.sel)) {
                            w.toggle_width();
                        }
                    }
                    K::Char('d') => {
                        if let Some(bp) = &mut st.blueprint {
                            let cur = DATE_PRESETS.iter().position(|(k, _)| *k == bp.date_range).unwrap_or(1);
                            bp.date_range = DATE_PRESETS[(cur + 1) % DATE_PRESETS.len()].0.into();
                        }
                    }
                    K::Char('e') => {
                        if let Some(w) = st.blueprint.as_ref().and_then(|b| b.widgets.get(st.sel)) {
                            st.edit_title = Input::new(&w.title);
                            st.edit_goal = Input::new(&w.goal);
                            st.edit_field = 0;
                            st.phase = AiDashPhase::EditingWidget;
                        }
                    }
                    K::Char('r') => {
                        st.phase = AiDashPhase::Revising;
                        st.revise = Input::default();
                    }
                    K::Char('p') => {
                        self.open_ai_provider_picker();
                        return;
                    }
                    K::Backspace => {
                        st.phase = AiDashPhase::Prompt;
                    }
                    K::Enter => {
                        let any = st.blueprint.as_ref().is_some_and(|b| b.widgets.iter().any(|w| w.enabled));
                        if !any {
                            st.error = Some("Enable at least one widget with Space before generating".into());
                        } else {
                            self.overlay = Some(Overlay::AiDash(st));
                            self.ai_dash_start_generate();
                            return;
                        }
                    }
                    _ => {}
                }
            }
        }
        self.overlay = Some(Overlay::AiDash(st));
    }

    /// Stage 1: Grounds relevant BigQuery tables/schemas and asks AI for a structured JSON blueprint.
    fn ai_dash_start_plan(&mut self, revision: Option<String>) {
        let Some(Overlay::AiDash(st)) = &mut self.overlay else { return };
        let request = st.prompt.expanded().trim().to_string();
        let prev_bp = st.blueprint.clone();
        let cached_notes = (!st.tables_notes.is_empty()).then(|| (st.tables_notes.clone(), st.value_notes.clone(), st.values.clone(), st.tables.clone()));
        let gen_id = self.next_id;
        self.next_id += 1;
        st.gen_id = gen_id;
        st.phase = AiDashPhase::Planning;
        st.error = None;
        st.since = Some(Instant::now());
        st.thinking.clear();
        st.show_thinking = false;
        st.think_since = None;
        st.thought_ms = None;
        st.plan_chars = 0;
        let init_step = if revision.is_some() {
            format!("Revising blueprint with {}…", self.ai.client.provider().badge())
        } else {
            "Finding relevant tables & schemas…".into()
        };
        st.step_msg = init_step.clone();
        st.plan_steps = vec![(init_step, false)];

        let project = self.project.clone();
        let mut seed_tables = vec![];
        if let Some(q) = self.q() {
            seed_tables = crate::sql::scope::Ctx::new(q.ed.text(), q.ed.toks(), q.ed.statement(), &project).tables();
        } else if let TabKind::Dashboard(d) = &self.tab().kind {
            for w in &d.def.widgets {
                let toks = crate::sql::lex(&w.sql);
                seed_tables.extend(crate::sql::scope::Ctx::new(&w.sql, &toks, (0, w.sql.len()), &project).tables());
            }
            seed_tables.sort_by_key(|t| t.full());
            seed_tables.dedup();
        }

        // Pin any tables explicitly named in the user's dashboard prompt (`p.d.t`, `p:d.t`, `d.t`).
        for r in super::work::extract_prompt_table_refs(&request, &project) {
            let r = self.cat.concrete(&r);
            if !seed_tables.contains(&r) {
                seed_tables.push(r);
            }
        }
        let (mut ranked, intact_tokens, words) = super::work::rank_catalog_tables(&self.cat, &request, &project, &seed_tables);
        ranked.truncate(20);
        let unloaded_datasets = super::work::unloaded_datasets_for(&self.cat, &project, &intact_tokens, &words);

        let mut infos: HashMap<TableRef, Arc<TableInfo>> = seed_tables
            .iter()
            .chain(ranked.iter().map(|x| &x.1))
            .filter_map(|t| Some((t.clone(), self.cat.infos.get(t)?.clone())))
            .collect();
        let mut sampled: HashMap<TableRef, Vec<Column>> = self.cat.samples.clone();
        let (ai_client, bq, model) = (self.ai.client.clone(), self.bq.clone(), self.cfg.ai.ask_model.clone());
        let dir = self.notes_folder();

        let stop = self.spawn(move |tx| async move {
            let bundle = super::notes::load(dir).await;
            let (tables_notes, value_notes, values, tables) = if let Some(cached) = cached_notes {
                cached
            } else {
                bundle.hint(&request, &project, &mut seed_tables, &mut ranked);
                if ranked.first().map_or(0, |x| x.0) < 1000 && !unloaded_datasets.is_empty() && !intact_tokens.is_empty() {
                    let extra = super::work::discover_in_unloaded_datasets(&bq, &tx, &project, &unloaded_datasets, &intact_tokens, &words, &seed_tables).await;
                    if !extra.is_empty() {
                        let mut seen: HashSet<TableRef> = ranked.iter().map(|x| x.1.clone()).collect();
                        for (sc, tr) in extra {
                            if seen.insert(tr.clone()) {
                                ranked.push((sc, tr));
                            }
                        }
                        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.full().cmp(&b.1.full())));
                        ranked.truncate(20);
                    }
                }
                let missing: Vec<TableRef> = seed_tables.iter().chain(ranked.iter().map(|x| &x.1)).filter(|t| !infos.contains_key(t)).cloned().collect();
                let mut found = futures::stream::iter(missing.into_iter().map(|t| {
                    let bq = bq.clone();
                    async move { super::work::fetch_table_or_shard(&bq, t).await }
                }))
                .buffer_unordered(8);
                while let Some((i, orig, resolved)) = found.next().await {
                    if let Ok(i) = i {
                        let arc = Arc::new(i.clone());
                        infos.insert(orig.clone(), arc.clone());
                        if resolved != orig {
                            infos.insert(resolved.clone(), arc);
                        }
                        _ = tx.send(Msg::Table(resolved, Ok(i)));
                    }
                }
                let every: Vec<TableRef> = seed_tables.iter().chain(ranked.iter().map(|x| &x.1)).filter(|t| infos.contains_key(t)).cloned().collect();
                let reads: Vec<_> = every
                    .iter()
                    .filter(|t| !sampled.contains_key(t) && infos[*t].view_sql.is_none() && !crate::values::string_fields(&infos[*t]).is_empty())
                    .take(8)
                    .map(|t| super::work::sample_values(bq.clone(), t.clone(), infos[t].clone(), t.sql(&project), 4))
                    .collect();
                let mut reads = futures::stream::iter(reads).buffer_unordered(6);
                while let Some(r) = reads.next().await {
                    if let Some((t, c)) = r {
                        sampled.insert(t.clone(), c.clone());
                        _ = tx.send(Msg::Samples(t, c));
                    }
                }
                let texts: Vec<String> = ranked
                    .iter()
                    .map(|(_, t)| {
                        let cols = infos.get(t).into_iter().flat_map(|i| i.fields.iter().map(|f| f.name.to_lowercase()));
                        let vals = sampled.get(t).into_iter().flatten().flat_map(|c| c.values.iter().map(|v| v.to_lowercase()));
                        cols.chain(vals).collect::<Vec<_>>().join(" ")
                    })
                    .collect();
                for w in &words {
                    let has: Vec<usize> = (0..texts.len()).filter(|&i| texts[i].contains(w.as_str())).collect();
                    has.iter().for_each(|&i| ranked[i].0 += 120 / has.len() as u32);
                }
                ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.full().cmp(&b.1.full())));
                let mut tables = seed_tables;
                tables.extend(ranked.into_iter().take(6).map(|x| x.1));
                tables.retain(|t| infos.contains_key(t));
                let mut values: Vec<Column> = sampled.into_values().flatten().collect();
                values.sort_by(|a, b| (&a.table, &a.name).cmp(&(&b.table, &b.name)));
                let used: Vec<String> = tables.iter().map(|t| t.sql(&project)).collect();
                let mut notes = String::new();
                for t in &tables {
                    notes += &super::work::schema_note_pub(t, &infos[t], &project);
                }
                let vnotes = crate::values::notes(&values, &used);
                (notes, vnotes, values, tables)
            };

            let picked = bundle.pick(&tables, tables.len(), &request, &project, &infos, crate::knowledge::ROOM);
            let team_ctx = crate::context::prompt_block();
            let ground_step = if tables.is_empty() {
                format!("Designing blueprint with {}…", ai_client.provider().badge())
            } else {
                let mut ctx_tag = if team_ctx.is_empty() { "" } else { " + context.md" }.to_string();
                ctx_tag += &super::notes::count(picked.names.len());
                format!("Grounded {} table{}{ctx_tag} · designing blueprint…", tables.len(), if tables.len() == 1 { "" } else { "s" })
            };
            let _ = tx.send(Msg::AiDashStep { id: gen_id, idx: usize::MAX, step: ground_step, bytes: None, err: None });
            let team_ctx = team_ctx + &crate::knowledge::block(&picked);
            let user_prompt = if let (Some(tweak), Some(bp)) = (revision, prev_bp) {
                let prev_json = serde_json::to_string_pretty(&bp).unwrap_or_default();
                format!("{team_ctx}Tables:\n{tables_notes}{value_notes}\nOriginal problem: {request}\n\nCurrent blueprint:\n```json\n{prev_json}\n```\n\nUser revision request: {tweak}\nReply with the updated JSON blueprint only.")
            } else if tables_notes.is_empty() {
                format!("{team_ctx}No project tables are cached yet; use `bigquery-public-data.thelook_ecommerce.orders` if no table is named.\n\nProblem to monitor: {request}\nReply with the JSON blueprint only.")
            } else {
                format!("{team_ctx}Tables:\n{tables_notes}{value_notes}\nProblem to monitor: {request}\nReply with the JSON blueprint only.")
            };

            let res = async {
                let tx_t = tx.clone();
                let tx_th = tx.clone();
                let raw = ai_client
                    .chat_stream(
                        &model,
                        ai::BLUEPRINT_SYSTEM,
                        &user_prompt,
                        0.2,
                        |s| _ = tx_t.send(Msg::AiDashText { id: gen_id, idx: usize::MAX, text: s.into() }),
                        |th| _ = tx_th.send(Msg::AiDashThink { id: gen_id, text: th.into() }),
                    )
                    .await?;
                let blueprint = ai::parse_blueprint(&raw)?;
                anyhow::Ok(Box::new(BlueprintReady { blueprint, tables_notes, value_notes, values, tables, team_ctx }))
            }
            .await;
            _ = tx.send(Msg::AiDashBlueprint { id: gen_id, res });
        });

        if let Some(Overlay::AiDash(st)) = &mut self.overlay {
            st.stop = Some(stop);
        }
    }

    /// Stage 2: Generates SQL per enabled widget, validates with free BigQuery dry-runs,
    /// auto-repairs errors, and deterministically binds chart axes from dry-run schemas.
    fn ai_dash_start_generate(&mut self) {
        let Some(Overlay::AiDash(st)) = &mut self.overlay else { return };
        let Some(bp) = st.blueprint.clone() else { return };
        let enabled: Vec<BlueprintWidget> = bp.widgets.iter().filter(|w| w.enabled).cloned().collect();
        if enabled.is_empty() {
            return;
        }
        let gen_id = self.next_id;
        self.next_id += 1;
        st.gen_id = gen_id;
        st.phase = AiDashPhase::Generating;
        st.error = None;
        st.since = Some(Instant::now());
        st.thinking.clear();
        st.show_thinking = false;
        st.think_since = None;
        st.thought_ms = None;
        st.step_msg = format!("Generating {} widgets with {}…", enabled.len(), self.ai.client.provider().badge());
        st.progress = enabled
            .iter()
            .map(|w| WidgetProgress {
                title: w.title.clone(),
                step: "queued".into(),
                bytes: None,
                done: false,
                failed: false,
                started: None,
                took_ms: None,
                attempt: 1,
                draft: String::new(),
            })
            .collect();

        let st_team = st.team_ctx.clone();
        let (tables_notes, value_notes, values, grounded_tables) = (st.tables_notes.clone(), st.value_notes.clone(), st.values.clone(), st.tables.clone());
        let project = self.project.clone();
        let (ai_client, bq, model) = (self.ai.client.clone(), self.bq.clone(), self.cfg.ai.ask_model.clone());
        let filters: Vec<DashFilter> = bp
            .filters
            .iter()
            .map(|f| DashFilter { name: f.name.clone(), ty: f.ty.clone(), value: f.default.clone(), options: f.options.clone(), options_sql: String::new() })
            .collect();
        let today = chrono::Utc::now().date_naive();
        let base_opts = self.opts(vec![]);
        let lower = self.history.first().is_some_and(|h| crate::sql::writes_lower(&h.sql));
        let team_ctx = Arc::new(st_team);
        let dir = self.notes_folder();

        let stop = self.spawn(move |tx| async move {
            let bundle = super::notes::load(dir).await;
            let tables_notes = Arc::new(tables_notes);
            let value_notes = Arc::new(value_notes);
            let values = Arc::new(values);
            let known: Arc<tokio::sync::Mutex<HashSet<TableRef>>> = Arc::new(tokio::sync::Mutex::new(grounded_tables.into_iter().collect()));
            let filters_arc = Arc::new(filters);
            let range = bp.date_range.clone();
            type GenWidget = (WidgetDef, Option<DryRun>);
            let mut results: Vec<(usize, Option<GenWidget>)> = futures::stream::iter(enabled.into_iter().enumerate().map(|(idx, w)| {
                let (tx, ai_client, bq, model, project, base_opts) = (tx.clone(), ai_client.clone(), bq.clone(), model.clone(), project.clone(), base_opts.clone());
                let (tables_notes, value_notes, team_ctx, values, filters_arc, known) = (tables_notes.clone(), value_notes.clone(), team_ctx.clone(), values.clone(), filters_arc.clone(), known.clone());
                let (range_c, bundle) = (range.clone(), bundle.clone());
                async move {
                    let prompt = ai::widget_sql_prompt(&tables_notes, &value_notes, &team_ctx, &range_c, &filters_arc, &w);
                    let last_dry: Arc<std::sync::Mutex<Option<DryRun>>> = Arc::new(std::sync::Mutex::new(None));
                    let last_dry_c = last_dry.clone();
                    let filters_c = filters_arc.clone();
                    let range_d = range_c.clone();
                    let (bq_c, proj_c, opts_c) = (bq.clone(), project.clone(), base_opts.clone());
                    let check = move |s: String| {
                        let (bq, project, mut opts, last_dry_c) = (bq_c.clone(), proj_c.clone(), opts_c.clone(), last_dry_c.clone());
                        opts.params = dashboard::bind_params(&s, &range_d, &filters_c, today);
                        async move {
                            let d = bq.dry_run(&project, &s, &opts).await?;
                            *last_dry_c.lock().unwrap() = Some(d);
                            Ok(())
                        }
                        .boxed()
                    };
                    let lookup = super::work::make_schema_lookup(bq.clone(), tx.clone(), project.clone(), known.clone(), bundle);
                    let tx_step = tx.clone();
                    let step_cb = move |s: &str, why: Option<String>| {
                        let _ = tx_step.send(Msg::AiDashStep { id: gen_id, idx, step: s.into(), bytes: None, err: why });
                    };
                    let tx_text = tx.clone();
                    let write_cb = move |s: &str| {
                        let _ = tx_text.send(Msg::AiDashText { id: gen_id, idx, text: s.into() });
                    };
                    let tx_think = tx.clone();
                    let think_cb = move |th: &str| {
                        let _ = tx_think.send(Msg::AiDashThink { id: gen_id, text: th.into() });
                    };
                    match ai::draft(&ai_client, &model, &prompt, &w.goal, &values, check, lookup, step_cb, write_cb, think_cb).await {
                        Ok((sql, wrong)) => {
                            let sql = sql.trim().trim_end_matches(';').trim_end();
                            let sql = if lower { crate::sql::lower_keywords(sql) } else { sql.to_string() };
                            let sql = crate::sql::format::format(&sql).trim_end().to_string();
                            let dry = last_dry.lock().unwrap().take();
                            let (kind, chart_cfg) = if let Some(d) = &dry {
                                ai::bind_widget_from_fields(&d.fields, w.kind_enum())
                            } else {
                                let (k, bars) = w.kind_enum();
                                (k, (k == crate::dashboard::WidgetKind::Chart).then(|| crate::dashboard::ChartCfg { bars, ..Default::default() }))
                            };
                            let wid = format!("w_{}_{}", idx + 1, dashboard::slug(&w.title));
                            let bytes = dry.as_ref().map(|d| d.bytes);
                            let err = wrong.as_ref().map(|e| e.to_string());
                            let _ = tx.send(Msg::AiDashStep {
                                id: gen_id,
                                idx,
                                step: if wrong.is_some() { "needs SQL tweak".into() } else { "ready".into() },
                                bytes,
                                err,
                            });
                            let wdef = WidgetDef { id: wid, title: w.title.clone(), kind, width: w.width_enum(), sql, chart: chart_cfg, ..Default::default() };
                            (idx, Some((wdef, dry)))
                        }
                        Err(e) => {
                            let _ = tx.send(Msg::AiDashStep { id: gen_id, idx, step: "failed".into(), bytes: None, err: Some(e.to_string()) });
                            (idx, None)
                        }
                    }
                }
            }))
            .buffer_unordered(3)
            .collect()
            .await;
            results.sort_by_key(|(idx, _)| *idx);
            let mut widgets = vec![];
            let mut drys = vec![];
            for (_, item) in results {
                if let Some((w, d)) = item {
                    widgets.push(w);
                    drys.push(d);
                }
            }
            if widgets.is_empty() {
                let _ = tx.send(Msg::AiDashDone { id: gen_id, res: Err(anyhow::anyhow!("None of the widgets could be generated")) });
                return;
            }
            let def = DashboardDef {
                name: bp.name.clone(),
                project,
                date_range: bp.date_range.clone(),
                filters: (*filters_arc).clone(),
                widgets,
            };
            let _ = tx.send(Msg::AiDashDone { id: gen_id, res: Ok((def, drys)) });
        });

        if let Some(Overlay::AiDash(st)) = &mut self.overlay {
            st.stop = Some(stop);
        }
    }

    pub(super) fn on_ai_dash_blueprint(&mut self, id: u64, res: anyhow::Result<Box<BlueprintReady>>) {
        let Some(Overlay::AiDash(st)) = &mut self.overlay else { return };
        if st.gen_id != id {
            return;
        }
        st.stop = None;
        match res {
            Ok(ready) => {
                st.blueprint = Some(ready.blueprint);
                st.tables_notes = ready.tables_notes;
                st.team_ctx = ready.team_ctx;
                st.value_notes = ready.value_notes;
                st.values = ready.values;
                st.tables = ready.tables;
                st.sel = 0;
                st.phase = AiDashPhase::Blueprint;
                st.step_msg.clear();
                st.error = None;
            }
            Err(e) => {
                st.phase = if st.blueprint.is_some() { AiDashPhase::Blueprint } else { AiDashPhase::Prompt };
                st.step_msg.clear();
                st.error = Some(e.to_string());
                self.ai_failed(&e.to_string());
            }
        }
        self.fetch_usage(false);
    }

    pub(super) fn on_ai_dash_step(&mut self, id: u64, idx: usize, step: String, bytes: Option<u64>, err: Option<String>) {
        let Some(Overlay::AiDash(st)) = &mut self.overlay else { return };
        if st.gen_id != id {
            return;
        }
        if idx == usize::MAX {
            if let Some(last) = st.plan_steps.last_mut() {
                last.1 = true;
            }
            st.plan_steps.push((step.clone(), false));
            if st.plan_steps.len() > 6 {
                st.plan_steps.remove(0);
            }
            st.step_msg = step;
            return;
        }
        if let Some(p) = st.progress.get_mut(idx) {
            if p.started.is_none() && step != "queued" {
                p.started = Some(Instant::now());
            }
            if step.contains("attempt") || step.starts_with("repairing") || step.starts_with("starting over") {
                p.attempt = p.attempt.saturating_add(1);
                p.draft.clear();
            }
            p.step = step.clone();
            if bytes.is_some() {
                p.bytes = bytes;
            }
            if step == "ready" || step == "needs SQL tweak" || step == "failed" {
                p.done = true;
                p.failed = step != "ready";
                if let Some(t0) = p.started {
                    p.took_ms = Some(t0.elapsed().as_millis() as u64);
                }
            }
            if let Some(e) = err {
                st.step_msg = format!("{}: {}", p.title, crate::util::one_line(&e, 72));
            }
        }
    }

    pub(super) fn on_ai_dash_think(&mut self, id: u64, text: String) {
        let Some(Overlay::AiDash(st)) = &mut self.overlay else { return };
        if st.gen_id != id {
            return;
        }
        if st.think_since.is_none() {
            st.think_since = Some(Instant::now());
        }
        st.thought_ms = None;
        st.thinking.push_str(&text);
        if st.thinking.len() > 2400 {
            let cut = st.thinking.len() - 1800;
            let at = st.thinking.ceil_char_boundary(cut);
            st.thinking.drain(..at);
        }
    }

    pub(super) fn on_ai_dash_text(&mut self, id: u64, idx: usize, text: String) {
        let Some(Overlay::AiDash(st)) = &mut self.overlay else { return };
        if st.gen_id != id {
            return;
        }
        if st.thought_ms.is_none()
            && let Some(t0) = st.think_since
        {
            st.thought_ms = Some(t0.elapsed().as_millis() as u64);
        }
        if idx == usize::MAX {
            st.plan_chars += text.chars().count();
            return;
        }
        if let Some(p) = st.progress.get_mut(idx) {
            p.draft.push_str(&text);
            if p.draft.len() > 2000 {
                let cut = p.draft.len() - 1500;
                let at = p.draft.ceil_char_boundary(cut);
                p.draft.drain(..at);
            }
        }
    }

    pub(super) fn on_ai_dash_done(&mut self, id: u64, res: anyhow::Result<(DashboardDef, Vec<Option<DryRun>>)>) {
        let append = match &self.overlay {
            Some(Overlay::AiDash(st)) if st.gen_id == id => st.append_to_active,
            _ => return,
        };
        match res {
            Ok((def, drys)) => {
                self.overlay = None;
                let count = def.widgets.len();
                if append && let TabKind::Dashboard(d) = &mut self.tab().kind {
                    for (w, dry) in def.widgets.into_iter().zip(drys) {
                        d.def.widgets.push(w);
                        let mut run = super::dashboard::WidgetRun { stale: true, ..Default::default() };
                        if let Some(dr) = dry {
                            run.dry = Dry::Ok(Arc::new(dr));
                        }
                        d.widgets.push(run);
                    }
                    let _ = dashboard::save_at(&d.path, &d.def);
                    self.toast(Tone::Good, format!("Added {count} AI widget{}! Press r to refresh", if count == 1 { "" } else { "s" }));
                    return;
                }
                let dir = self.dashboards_dir();
                let mut path = dir.join(format!("{}.toml", dashboard::slug(&def.name)));
                let mut n = 2usize;
                while path.exists() {
                    path = dir.join(format!("{}-{n}.toml", dashboard::slug(&def.name)));
                    n += 1;
                }
                if let Err(e) = dashboard::save_at(&path, &def) {
                    self.toast(Tone::Bad, format!("Could not save dashboard: {e}"));
                    return;
                }
                self.open_dashboard_with_drys(path, def, drys);
                self.toast(Tone::Good, format!("Created AI dashboard ({count} widgets, $0 spent). Press r to refresh"));
            }
            Err(e) => {
                if let Some(Overlay::AiDash(st)) = &mut self.overlay {
                    st.stop = None;
                    st.phase = AiDashPhase::Blueprint;
                    st.error = Some(e.to_string());
                }
                self.ai_failed(&e.to_string());
            }
        }
    }
}
