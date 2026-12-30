//! Fast 3-step First-Time Setup Wizard (`BigQuery & Guardrails` → `AI Provider` → `Feel & Theme`).
//! Auto-detects GCP ADC credentials, active project, installed AI CLIs/servers, and terminal theme
//! so new users get from install to first query in seconds—without forcing a 5-step feature tour
//! or defaulting to an uninstalled Ollama instance.
use super::ai_dash::{AiSetupFocus, AiSetupState, AiTestState};
use super::overlay::{Input, Overlay};
use super::{App, Tone};
use crate::ai::{ALL_EFFORTS, ALL_PROVIDERS, DetectedProvider, Provider, ProviderStatus};
use crate::ui::theme::{NAMES as THEME_NAMES, Theme};
use ratatui::crossterm::event::{KeyCode as K, KeyEvent};

pub const CONFIRM_PRESETS: &[f64] = &[0.10, 0.50, 1.00, 5.00, 0.0];
/// GB the AI may scan for one question. 0 asks every time.
pub const BUDGETS: &[f64] = &[0.0, 1.0, 5.0, 20.0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupStep {
    BigQuery = 0,
    AiProvider = 1,
    FeelAndTheme = 2,
}

impl SetupStep {
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(i: usize) -> Self {
        match i {
            0 => Self::BigQuery,
            1 => Self::AiProvider,
            _ => Self::FeelAndTheme,
        }
    }

    pub fn next(self) -> Option<Self> {
        match self {
            Self::BigQuery => Some(Self::AiProvider),
            Self::AiProvider => Some(Self::FeelAndTheme),
            Self::FeelAndTheme => None,
        }
    }

    pub fn prev(self) -> Option<Self> {
        match self {
            Self::BigQuery => None,
            Self::AiProvider => Some(Self::BigQuery),
            Self::FeelAndTheme => Some(Self::AiProvider),
        }
    }
}

pub struct SetupState {
    pub step: SetupStep,
    /// Step 1: BigQuery credentials, billing project & cost guardrails.
    pub adc_ready: bool,
    pub project: Input,
    pub editing_project: bool,
    pub read_only_guard: bool,
    pub confirm_idx: usize,
    /// Step 2: AI provider, model, effort & smart auto-detection.
    pub ai: AiSetupState,
    pub ai_touched: bool,
    pub ai_auto_note: Option<String>,
    /// Whether the AI may read results, and what its queries may scan for one question.
    pub read_results: bool,
    pub budget_gb: f64,
    /// Step 3: Theme (with live preview) & keybinding style.
    pub theme_idx: usize,
    pub vim: bool,
    /// Theme active before opening the wizard, restored if the user presses Esc.
    pub orig_theme: Theme,
}

impl SetupState {
    pub fn confirm_usd(&self) -> f64 {
        CONFIRM_PRESETS.get(self.confirm_idx).copied().unwrap_or(0.50)
    }

    pub fn theme_name(&self) -> &'static str {
        THEME_NAMES.get(self.theme_idx).copied().unwrap_or("auto")
    }

    /// Picks the best ready AI provider in priority order (preferring already-authenticated
    /// CLIs and API keys over an uninstalled Ollama), falling back cleanly to `No AI` (`0`).
    pub fn best_detected_selection(detected: &[DetectedProvider]) -> (usize, String) {
        const ORDER: [Provider; 6] = [
            Provider::ClaudeCli,
            Provider::CodexCli,
            Provider::Antigravity,
            Provider::Anthropic,
            Provider::OpenAi,
            Provider::Ollama,
        ];
        for p in ORDER {
            if detected.iter().any(|d| d.provider == p && d.status == ProviderStatus::Ready) {
                let idx = ALL_PROVIDERS.iter().position(|&x| x == p).map_or(0, |i| i + 1);
                return (idx, format!("Auto-detected {} (ready)", p.badge()));
            }
        }
        // If a subscription CLI is installed and just needs sign-in, highlight it gently
        // so the user sees the 1-click Sign in button; otherwise default cleanly to No AI!
        for p in [Provider::ClaudeCli, Provider::CodexCli, Provider::Antigravity] {
            if detected.iter().any(|d| d.provider == p && d.status == ProviderStatus::NeedsLogin) {
                let idx = ALL_PROVIDERS.iter().position(|&x| x == p).map_or(0, |i| i + 1);
                return (idx, format!("Found {} CLI — press s to sign in, or pick No AI", p.badge()));
            }
        }
        (0, "No AI provider detected — defaulting cleanly to No AI (SQL-only)".into())
    }
}

impl App {
    /// Auto-opens the 3-step Setup Wizard only on a genuinely fresh interactive TUI session
    /// (never when opening a file/dashboard, never when history already exists, and never
    /// once setup or the legacy walkthrough has already been completed/skipped).
    pub fn maybe_start_setup(&mut self) {
        if !self.cfg.tutorial
            || !self.history.is_empty()
            || self.store.get("setup_done").is_some()
            || self.store.get("tutorial_done").is_some()
        {
            return;
        }
        self.open_setup_wizard(true);
    }

    /// Opens the 3-step Setup Wizard (`first_run == true` auto-picks the best detected AI
    /// provider when detection finishes; `first_run == false` preserves the user's current AI config).
    pub fn open_setup_wizard(&mut self, first_run: bool) {
        self.tutorial = None;
        let adc_ready = crate::bq::auth::has_adc();
        let detected_proj = if !self.project.is_empty() {
            self.project.clone()
        } else {
            crate::bq::auth::gcloud_project().unwrap_or_default()
        };
        let confirm_idx = CONFIRM_PRESETS
            .iter()
            .position(|&v| (v - self.cfg.confirm_above_usd).abs() < 0.005)
            .unwrap_or(1);

        let active_prov = self.ai.client.provider();
        let (ai_sel, ai_auto_note) = if first_run && !self.ai.detected.is_empty() {
            let (idx, note) = SetupState::best_detected_selection(&self.ai.detected);
            (idx, Some(note))
        } else if first_run {
            // While background detection is running on a brand-new install, start on No AI
            // instead of falsely showing Ollama until a ready provider is confirmed.
            (0, None)
        } else if !self.cfg.ai.enabled {
            (0, None)
        } else {
            (ALL_PROVIDERS.iter().position(|&p| p == active_prov).map_or(1, |i| i + 1), None)
        };
        let effort_idx = ALL_EFFORTS.iter().position(|&e| e == self.ai.client.effort()).unwrap_or(1);
        let mut ai_st = AiSetupState {
            sel: ai_sel,
            focus: AiSetupFocus::Providers,
            model_idx: 0,
            effort_idx,
            ghost: self.cfg.ai.ghost,
            custom_model: Input::default(),
            editing_model: false,
            test_state: AiTestState::Idle,
        };
        ai_st.sync_model_for(&self.cfg.ai.ask_model, &self.ai.detected, &self.ai.models, active_prov);

        let theme_idx = THEME_NAMES.iter().position(|&n| n == self.cfg.theme).unwrap_or(0);
        let st = SetupState {
            step: SetupStep::BigQuery,
            adc_ready,
            project: Input::new(detected_proj),
            editing_project: false,
            read_only_guard: self.cfg.read_only_guard,
            confirm_idx,
            ai: ai_st,
            ai_touched: !first_run,
            ai_auto_note,
            read_results: self.cfg.ai.read_results,
            budget_gb: self.cfg.ai.budget_gb,
            theme_idx,
            vim: self.cfg.vim,
            orig_theme: self.theme,
        };
        self.overlay = Some(Overlay::Setup(Box::new(st)));
        self.fetch_providers();
        if adc_ready && self.cat.projects.is_empty() {
            self.fetch_projects();
        }
    }

    /// Called when background AI provider detection completes while the Setup Wizard is open.
    pub(super) fn on_setup_providers_ready(&mut self) {
        let active_prov = self.ai.client.provider();
        let cfg_model = self.cfg.ai.ask_model.clone();
        if let Some(Overlay::Setup(st)) = &mut self.overlay {
            if !st.ai_touched {
                let (idx, note) = SetupState::best_detected_selection(&self.ai.detected);
                st.ai.sel = idx;
                st.ai_auto_note = Some(note);
                st.ai.sync_model_for(&cfg_model, &self.ai.detected, &self.ai.models, active_prov);
            } else if !st.ai.editing_model {
                let cur = st.ai.custom_model.text.clone();
                st.ai.sync_model_for(if cur.is_empty() { &cfg_model } else { &cur }, &self.ai.detected, &self.ai.models, active_prov);
            }
        }
    }

    /// Queues an interactive `gcloud auth application-default login` session from Step 1
    /// so `main.rs` cleanly suspends the TUI, completes browser OAuth, and returns to Step 1.
    pub fn start_gcloud_login(&mut self) {
        if crate::ai::which_bin("gcloud").is_none() {
            return self.toast(Tone::Bad, "`gcloud` CLI is not installed on PATH. Install Google Cloud SDK or try the $0 Sandbox");
        }
        self.gcloud_login_cmd = true;
    }

    /// Called by `main.rs` right after `gcloud auth application-default login` returns to `bqx`.
    pub fn after_gcloud_login(&mut self, res: anyhow::Result<()>) {
        // The old client still knows the login and quota project from before.
        if let Ok(client) = crate::bq::Client::live_check() {
            self.bq = client;
        }
        let has_adc = crate::bq::auth::has_adc();
        let found_proj = crate::bq::auth::gcloud_project()
            .or_else(crate::bq::auth::quota_project);
        if let Some(Overlay::Setup(st)) = &mut self.overlay {
            st.adc_ready = has_adc;
            if st.project.text.trim().is_empty()
                && let Some(p) = &found_proj
            {
                st.project = Input::new(p.clone());
            }
        }
        match res {
            Ok(()) if has_adc => {
                self.fetch_projects();
                self.toast(Tone::Good, "✓ Google Cloud sign-in complete — loading your projects");
            }
            Ok(()) => {
                self.toast(Tone::Warn, "gcloud finished, but no ADC file was found yet");
            }
            Err(e) => {
                self.toast(Tone::Bad, format!("gcloud sign-in failed: {e}"));
            }
        }
    }

    /// Handles keyboard input inside the 3-step Setup Wizard.
    pub(super) fn setup_key(&mut self, k: KeyEvent, mut st: Box<SetupState>) {
        // Inline text field editing takes priority on Step 1 (Project) or Step 2 (Custom model).
        if st.step == SetupStep::BigQuery && st.editing_project {
            match k.code {
                K::Enter | K::Esc => st.editing_project = false,
                _ => {
                    st.project.key(k);
                }
            }
            self.overlay = Some(Overlay::Setup(st));
            return;
        }
        if st.step == SetupStep::AiProvider && st.ai.editing_model {
            match k.code {
                K::Enter | K::Esc => st.ai.editing_model = false,
                _ => {
                    st.ai.custom_model.key(k);
                }
            }
            self.overlay = Some(Overlay::Setup(st));
            return;
        }

        match k.code {
            K::Esc => {
                self.skip_setup(*st, false);
                return;
            }
            K::Enter => {
                // On Step 2, if the user chose a CLI that needs sign-in, pressing `s` signs in;
                // Enter advances smoothly to Step 3 so they are never stuck.
                if let Some(next) = st.step.next() {
                    st.step = next;
                    self.sync_setup_preview(&st);
                    self.overlay = Some(Overlay::Setup(st));
                } else {
                    self.finish_setup(*st);
                }
                return;
            }
            K::Backspace | K::Char('b') if st.step.prev().is_some() => {
                if let Some(prev) = st.step.prev() {
                    st.step = prev;
                    self.sync_setup_preview(&st);
                }
                self.overlay = Some(Overlay::Setup(st));
                return;
            }
            _ => {}
        }

        match st.step {
            SetupStep::BigQuery => match k.code {
                K::Char('p') => st.editing_project = true,
                K::Char('l') => {
                    self.overlay = Some(Overlay::Setup(st));
                    self.start_gcloud_login();
                    return;
                }
                K::Char('s') => {
                    self.skip_setup(*st, true);
                    return;
                }
                K::Char('r') => st.read_only_guard = !st.read_only_guard,
                K::Char('$') | K::Right => {
                    st.confirm_idx = (st.confirm_idx + 1) % CONFIRM_PRESETS.len();
                }
                K::Left => {
                    st.confirm_idx = (st.confirm_idx + CONFIRM_PRESETS.len() - 1) % CONFIRM_PRESETS.len();
                }
                K::Down | K::Char('j') if !self.cat.projects.is_empty() => {
                    let cur = st.project.text.trim();
                    let next = self
                        .cat
                        .projects
                        .iter()
                        .position(|p| p == cur)
                        .map_or(0, |i| (i + 1) % self.cat.projects.len());
                    st.project = Input::new(self.cat.projects[next].clone());
                }
                K::Up | K::Char('k') if !self.cat.projects.is_empty() => {
                    let cur = st.project.text.trim();
                    let prev = self
                        .cat
                        .projects
                        .iter()
                        .position(|p| p == cur)
                        .map_or(0, |i| (i + self.cat.projects.len() - 1) % self.cat.projects.len());
                    st.project = Input::new(self.cat.projects[prev].clone());
                }
                _ => {}
            },
            SetupStep::AiProvider => {
                let count = 1 + ALL_PROVIDERS.len();
                let active_prov = self.ai.client.provider();
                match k.code {
                    K::Down | K::Char('j') => {
                        st.ai_touched = true;
                        st.ai_auto_note = None;
                        st.ai.sel = (st.ai.sel + 1) % count;
                        st.ai.test_state = AiTestState::Idle;
                        st.ai.sync_model_for(&self.cfg.ai.ask_model, &self.ai.detected, &self.ai.models, active_prov);
                    }
                    K::Up | K::Char('k') => {
                        st.ai_touched = true;
                        st.ai_auto_note = None;
                        st.ai.sel = (st.ai.sel + count - 1) % count;
                        st.ai.test_state = AiTestState::Idle;
                        st.ai.sync_model_for(&self.cfg.ai.ask_model, &self.ai.detected, &self.ai.models, active_prov);
                    }
                    K::Left | K::Char('h') if st.ai.provider().is_some() => {
                        st.ai_touched = true;
                        let models = st.ai.models_for(&self.ai.detected, &self.ai.models, active_prov);
                        if !models.is_empty() {
                            st.ai.model_idx = (st.ai.model_idx + models.len() - 1) % models.len();
                            st.ai.custom_model = Input::new(models[st.ai.model_idx].clone());
                        }
                    }
                    K::Right | K::Char('l') | K::Char('m') if st.ai.provider().is_some() => {
                        st.ai_touched = true;
                        let models = st.ai.models_for(&self.ai.detected, &self.ai.models, active_prov);
                        if !models.is_empty() {
                            st.ai.model_idx = (st.ai.model_idx + 1) % models.len();
                            st.ai.custom_model = Input::new(models[st.ai.model_idx].clone());
                        }
                    }
                    K::Char('e') if st.ai.provider().is_some() => {
                        st.ai_touched = true;
                        st.ai.effort_idx = (st.ai.effort_idx + 1) % ALL_EFFORTS.len();
                    }
                    K::Char('1') if st.ai.provider().is_some() => {
                        st.ai_touched = true;
                        st.ai.effort_idx = 0;
                    }
                    K::Char('2') if st.ai.provider().is_some() => {
                        st.ai_touched = true;
                        st.ai.effort_idx = 1;
                    }
                    K::Char('3') if st.ai.provider().is_some() => {
                        st.ai_touched = true;
                        st.ai.effort_idx = 2;
                    }
                    K::Char('4') if st.ai.provider().is_some() => {
                        st.ai_touched = true;
                        st.ai.effort_idx = 3;
                    }
                    K::Char('g') if st.ai.provider().is_some_and(Provider::supports_ghost) => {
                        st.ai_touched = true;
                        st.ai.ghost = !st.ai.ghost;
                    }
                    K::Char('d') if st.ai.provider().is_some() => {
                        st.ai_touched = true;
                        st.read_results = !st.read_results;
                    }
                    K::Char('$') if st.ai.provider().is_some() => {
                        st.ai_touched = true;
                        st.budget_gb = BUDGETS.iter().copied().find(|b| *b > st.budget_gb).unwrap_or(BUDGETS[0]);
                    }
                    K::Char('/') if st.ai.provider().is_some() => {
                        st.ai_touched = true;
                        st.ai.editing_model = true;
                    }
                    K::Char('s') => {
                        if let Some(p) = st.ai.provider() {
                            st.ai_touched = true;
                            self.overlay = Some(Overlay::Setup(st));
                            self.start_ai_login(p);
                            return;
                        }
                    }
                    _ => {}
                }
            }
            SetupStep::FeelAndTheme => match k.code {
                K::Left | K::Char('h') => {
                    st.theme_idx = (st.theme_idx + THEME_NAMES.len() - 1) % THEME_NAMES.len();
                    self.theme = Theme::named(st.theme_name());
                }
                K::Right | K::Char('l') | K::Tab => {
                    st.theme_idx = (st.theme_idx + 1) % THEME_NAMES.len();
                    self.theme = Theme::named(st.theme_name());
                }
                K::Char('v') | K::Char(' ') => {
                    st.vim = !st.vim;
                }
                _ => {}
            },
        }
        self.overlay = Some(Overlay::Setup(st));
    }

    /// Synchronizes live background theme preview when entering/leaving Step 3.
    pub fn sync_setup_preview(&mut self, st: &SetupState) {
        if st.step == SetupStep::FeelAndTheme {
            self.theme = Theme::named(st.theme_name());
        } else {
            self.theme = st.orig_theme;
        }
    }

    /// Saves all 3 steps to `config.toml`, marks first-run setup complete, and starts querying!
    pub fn finish_setup(&mut self, st: SetupState) {
        let proj = st.project.text.trim().to_string();
        if !proj.is_empty() {
            let _ = self.enter("project", &proj);
            self.open_in(&proj);
        }
        let _ = self.enter("read_only_guard", if st.read_only_guard { "true" } else { "false" });
        let _ = self.enter("confirm_above_usd", &format!("{:.2}", st.confirm_usd()));
        let _ = self.enter("theme", st.theme_name());
        let _ = self.enter("vim", if st.vim { "true" } else { "false" });
        let _ = self.enter("tutorial", "false");

        // Persist AI provider choice cleanly (including explicit `No AI`!).
        let active_prov = self.ai.client.provider();
        if let Some(p) = st.ai.provider() {
            let eff = st.ai.effort();
            let chosen_model = st.ai.chosen_model(&self.ai.detected, &self.ai.models, active_prov);
            let _ = self.enter("ai.enabled", "true");
            let _ = self.enter("ai.provider", p.id());
            let _ = self.enter("ai.effort", eff.id());
            let _ = self.enter("ai.read_results", if st.read_results { "true" } else { "false" });
            let _ = self.enter("ai.budget_gb", &st.budget_gb.to_string());
            if !chosen_model.is_empty() {
                let _ = self.enter("ai.ask_model", &chosen_model);
            }
            if p.supports_ghost() {
                let _ = self.enter("ai.ghost", if st.ai.ghost { "true" } else { "false" });
            }
        } else {
            self.stop_ai();
            self.timers.ghost_at = None;
            let _ = self.enter("ai.enabled", "false");
            self.ai.ready = false;
            self.ai.ask_ready = false;
        }

        self.store.set("setup_done", "1");
        self.store.set("tutorial_done", "1");
        self.overlay = None;
        self.theme = Theme::named(&self.cfg.theme);

        let ai_summary: &str = st.ai.provider().map_or("No AI", Provider::badge);
        self.toast(Tone::Good, format!("✓ Setup saved ({ai_summary} · theme: {}) — Ctrl+K finds anything", self.cfg.theme));
    }

    /// Skips the wizard cleanly (restoring theme and marking setup done so it doesn't nag again).
    /// Optionally opens the `$0` offline Walkthrough sandbox when requested from Step 1.
    pub fn skip_setup(&mut self, st: SetupState, launch_sandbox: bool) {
        self.theme = st.orig_theme;
        self.overlay = None;
        self.store.set("setup_done", "1");
        self.store.set("tutorial_done", "1");
        let _ = self.set_setting("tutorial", "false");
        if launch_sandbox {
            self.start_tutorial();
        } else {
            self.toast(Tone::Info, "Setup skipped — replay anytime via Ctrl+K → Setup wizard");
        }
    }
}
