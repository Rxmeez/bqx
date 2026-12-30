//! What is left of the AI subscriptions, and whom to ask when nothing is.
use super::action::Action;
use super::overlay::Overlay;
use super::{App, Msg, Tone};
use crate::ai::{self, Provider, ProviderStatus, Usage};
use std::time::{Duration, Instant};

/// So little is left that it is worth a word.
pub const LOW: f64 = 0.1;

/// What bqx knows about limits, and what it already said about them.
#[derive(Default)]
pub struct Limits {
    pub known: Vec<(Provider, Usage)>,
    /// When the CLIs were asked, and whether it was all of them.
    asked: Option<(Instant, bool)>,
    /// The provider whose end was mentioned, and the one a switch was offered from.
    told: Option<Provider>,
    offered: Option<Provider>,
    /// A request was refused, whatever the numbers say.
    refused: Option<Provider>,
}

impl Limits {
    pub fn of(&self, p: Provider) -> Option<&Usage> {
        self.known.iter().find(|(k, _)| *k == p).map(|(_, u)| u)
    }

    /// The next answer counts, however fresh the last one is.
    pub fn stale(&mut self) {
        self.asked = None;
    }
}

impl App {
    /// Asks the provider in use what is left, or every one that is signed in.
    pub(super) fn fetch_usage(&mut self, all: bool) {
        let active = self.ai.client.provider();
        let fresh = |(at, every): (Instant, bool)| at.elapsed() < Duration::from_secs(60) && (every || !all);
        if !self.cfg.ai.enabled || self.ai.limits.asked.is_some_and(fresh) {
            return;
        }
        let ready = |p: Provider| self.ai.detected.iter().any(|d| d.provider == p && d.status == ProviderStatus::Ready);
        let ask: Vec<_> = ai::ALL_PROVIDERS.into_iter().filter(|p| p.cli_bin().is_some() && ready(*p) && (all || *p == active)).collect();
        self.ai.limits.asked = Some((Instant::now(), all));
        // Tests bring their own numbers, and start no program of whoever runs them.
        if ask.is_empty() || cfg!(test) {
            return;
        }
        let model = self.cfg.ai.ask_model.clone();
        self.spawn(move |tx| async move {
            let one = async |p| (p, ai::usage(p, if p == active { &model } else { "default" }).await);
            let list = futures::future::join_all(ask.into_iter().map(one)).await;
            _ = tx.send(Msg::AiUsage { list, all });
        });
    }

    pub(super) fn on_usage(&mut self, list: Vec<(Provider, Option<Usage>)>, all: bool) {
        for (p, u) in list {
            self.ai.limits.known.retain(|(k, _)| *k != p);
            self.ai.limits.known.extend(u.map(|u| (p, u)));
        }
        let p = self.ai.client.provider();
        let refused = self.ai.limits.refused == Some(p);
        let left = self.ai.limits.of(p).map_or(1.0, Usage::left);
        if !refused && left > LOW {
            (self.ai.limits.told, self.ai.limits.offered) = (None, None);
            return;
        }
        // Advice needs to know the others.
        if !all {
            return self.fetch_usage(true);
        }
        let offered = refused && self.overlay.is_none() && self.offer_switch();
        if !offered && self.ai.limits.told != Some(p) {
            self.ai.limits.told = Some(p);
            let other = self.better_ai().map_or(String::new(), |(_, why)| format!(" · {why}, Space a p switches"));
            self.toast(Tone::Warn, format!("{}{other}", self.usage_line(p)));
        }
        // Said once, or every later answer would bring the offer back.
        self.ai.limits.refused = None;
    }

    /// Notes that a CLI said no because of a limit, and looks who else could answer.
    pub(super) fn ai_failed(&mut self, e: &str) {
        let p = self.ai.client.provider();
        if p.cli_bin().is_some() && ai::is_limit_error(e) {
            self.ai.limits.refused = Some(p);
            self.ai.limits.offered = None;
            self.ai.limits.stale();
            self.fetch_usage(true);
        }
    }

    /// `Antigravity is used up until Sun 23:01` or `Antigravity has 4% left until 21:40`
    fn usage_line(&self, p: Provider) -> String {
        let u = self.ai.limits.of(p);
        let l = u.and_then(Usage::tightest);
        let until = l.and_then(ai::Limit::resets).map_or(String::new(), |r| format!(" until {r}"));
        match l {
            Some(l) if !u.is_some_and(Usage::is_out) && self.ai.limits.refused != Some(p) => format!("{} has {} left{until}", p.badge(), l.percent()),
            Some(l) if l.left() < LOW => format!("{} is used up{until}", p.badge()),
            _ => format!("{} has reached a limit", p.badge()),
        }
    }

    /// The provider to go on with and why: a paid plan before a free one, the
    /// one with most left, else the model on this machine. Never one that is
    /// paid by the request, which is for the user to decide.
    pub(super) fn better_ai(&self) -> Option<(Provider, String)> {
        let active = self.ai.client.provider();
        let ready = || self.ai.detected.iter().filter(|d| d.status == ProviderStatus::Ready && d.provider != active).map(|d| d.provider);
        let plan = ready().filter_map(|p| Some((p, self.ai.limits.of(p)?))).filter(|(_, u)| u.left() > LOW);
        let best = plan.max_by(|(_, a), (_, b)| (!a.free, a.left()).partial_cmp(&(!b.free, b.left())).unwrap_or(std::cmp::Ordering::Equal));
        match best {
            Some((p, u)) => Some((p, format!("{} has {} left", p.badge(), u.tightest()?.percent()))),
            None => ready().find(|p| *p == Provider::Ollama).map(|p| (p, format!("{} on this machine has no limit", p.badge()))),
        }
    }

    /// Whether to wait for an answer about switching before `then` starts. Asked
    /// once: whoever says no may try.
    pub(super) fn ask_to_switch(&mut self, then: Action) -> bool {
        let p = self.ai.client.provider();
        let limits = &self.ai.limits;
        let out = limits.of(p).is_some_and(Usage::is_out);
        if !out || limits.offered == Some(p) || !self.offer_switch() {
            return false;
        }
        self.ai.want = Some(then);
        true
    }

    fn offer_switch(&mut self) -> bool {
        let p = self.ai.client.provider();
        let Some((to, why)) = self.better_ai() else { return false };
        self.ai.limits.offered = Some(p);
        self.ai.limits.told = Some(p);
        let mut body = vec![format!("{why}.")];
        // Enter also approves the new provider, so this has to be said here.
        if to != Provider::Ollama {
            body.push("It gets table names, schemas, sampled values and your prompt, never your query results.".into());
        }
        self.overlay = Some(Overlay::Confirm { title: self.usage_line(p), body, yes: Action::SwitchAi });
        true
    }

    /// Goes on with the better provider and with what was asked of the last one.
    pub(super) fn switch_ai(&mut self) {
        let Some((p, _)) = self.better_ai() else { return };
        let has = self.ai.detected.iter().find(|d| d.provider == p).map_or(&[][..], |d| &d.models);
        let model = match p.default_ask_model() {
            m if has.is_empty() || has.iter().any(|x| x == m) => m.to_string(),
            _ => has[0].clone(),
        };
        self.use_provider(p, &model);
        self.ai.confirmed_remote = self.ai_remote_key();
        self.toast(Tone::Good, format!("{} answers from now on", p.badge()));
    }
}
