//! Renders the 3-step First-Time Setup Wizard (`BigQuery & Guardrails` → `AI Provider` → `Feel & Theme`).
use super::*;
use crate::ai::{ALL_EFFORTS, ALL_PROVIDERS, Provider, ProviderStatus};
use crate::app::setup::{BUDGETS, CONFIRM_PRESETS, SetupState, SetupStep};
use crate::ui::theme::NAMES as THEME_NAMES;

pub fn draw(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, st: &mut SetupState) -> Option<(u16, u16)> {
    let w = area.width.saturating_sub(6).clamp(58, 108).min(area.width.saturating_sub(2));
    let h = 28u16.min(area.height.saturating_sub(2));
    if w < 52 || h < 16 {
        return None;
    }
    let r = Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    };
    fill(b, r, t.raised);
    for cx in r.x..r.right() {
        put(b, cx, r.y, 1, "▔", t.s(t.accent2).bg(t.raised));
    }
    app.pointer.hits.push((r, Hit::Card));

    let (x, right) = (r.x + 2, r.right() - 2);
    let inner_w = right.saturating_sub(x);

    // Header row: Brand welcome on left, 3-step clickable progress stepper on right.
    let mut hx = runs(
        b,
        x,
        r.y + 1,
        right,
        &[("✦ ", t.bold(t.accent2)), ("Welcome to bqx", t.bold(t.text))],
    );
    let steps_meta = [
        (SetupStep::BigQuery, "1", "BigQuery"),
        (SetupStep::AiProvider, "2", "AI Provider"),
        (SetupStep::FeelAndTheme, "3", "Feel & Theme"),
    ];
    let step_strip_w: u16 = steps_meta.iter().map(|(_, n, l)| (width(n) + width(l) + 4) as u16).sum::<u16>() + 6;
    if right > hx + step_strip_w + 2 {
        let mut sx = right - step_strip_w;
        for (i, (step, num, lbl)) in steps_meta.iter().enumerate() {
            if i > 0 {
                sx = put(b, sx, r.y + 1, 3, " ─ ", t.s(t.border));
            }
            let active = st.step == *step;
            let done = step.index() < st.step.index();
            let badge = if done { "✓" } else { *num };
            let text = format!(" {badge} {lbl} ");
            let tw = width(&text) as u16;
            let style = if active {
                t.bold(t.pill_fg).bg(t.accent2)
            } else if done {
                t.bold(t.good).bg(t.panel)
            } else {
                t.s(t.dim).bg(t.panel)
            };
            put(b, sx, r.y + 1, tw, &text, style);
            app.pointer.hits.push((Rect { x: sx, y: r.y + 1, width: tw, height: 1 }, Hit::SetupStep(i)));
            sx += tw;
        }
    } else {
        let short = format!("Step {}/3", st.step.index() + 1);
        put_right(b, hx + 2, right, r.y + 1, &short, t.s(t.accent2));
    }
    hx = x;
    for cx in hx..right {
        put(b, cx, r.y + 2, 1, "─", t.s(t.border));
    }

    let body = Rect {
        x,
        y: r.y + 4,
        width: inner_w,
        height: r.height.saturating_sub(8),
    };

    let caret = match st.step {
        SetupStep::BigQuery => draw_step_bigquery(b, body, app, t, st),
        SetupStep::AiProvider => draw_step_ai(b, body, app, t, st),
        SetupStep::FeelAndTheme => draw_step_feel(b, body, app, t, st),
    };

    // Footer bar (with 1-row bottom card margin): Back / Next-Finish / Sandbox / Skip
    let fy = r.bottom() - 2;
    for cx in x..right {
        put(b, cx, fy - 1, 1, "─", t.s(t.border));
    }
    let mut bx = x;
    if st.step.prev().is_some() {
        let back = " ← Back ";
        let bw = width(back) as u16;
        put(b, bx, fy, bw, back, t.s(t.text).bg(t.panel));
        app.pointer.hits.push((Rect { x: bx, y: fy, width: bw, height: 1 }, Hit::SetupBack));
        bx += bw + 2;
    }
    let (next_lbl, next_bg) = match st.step {
        SetupStep::BigQuery => (" Next: AI Provider → ", t.accent),
        SetupStep::AiProvider => (" Next: Feel & Theme → ", t.accent),
        SetupStep::FeelAndTheme => (" ✓ Enter · Save & Start Querying ", t.good),
    };
    let nw = width(next_lbl) as u16;
    if bx + nw <= right {
        put(b, bx, fy, nw, next_lbl, t.bold(t.pill_fg).bg(next_bg));
        app.pointer.hits.push((Rect { x: bx, y: fy, width: nw, height: 1 }, Hit::SetupNext));
        bx += nw + 2;
    }
    if st.step == SetupStep::BigQuery {
        let sand = " s  Try $0 Sandbox ";
        let sw = width(sand) as u16;
        if bx + sw + 14 <= right {
            put(b, bx, fy, sw, sand, t.s(t.accent2).bg(t.panel));
            app.pointer.hits.push((Rect { x: bx, y: fy, width: sw, height: 1 }, Hit::SetupSandbox));
            bx += sw + 2;
        }
    }
    let skip = " Esc  Skip ";
    let skw = width(skip) as u16;
    if right > bx + skw {
        let sx = put_right(b, bx, right, fy, skip, t.s(t.dim).bg(t.panel));
        app.pointer.hits.push((Rect { x: sx, y: fy, width: skw, height: 1 }, Hit::SetupSkip));
    }

    caret
}

fn draw_step_bigquery(b: &mut Buffer, body: Rect, app: &mut App, t: &Theme, st: &mut SetupState) -> Option<(u16, u16)> {
    let mut y = body.y;
    let x = body.x;
    let w = body.width;
    let right = body.right();

    put(b, x, y, w, "Step 1 · BigQuery Connection & Safety Guardrails", t.bold(t.text));
    y += 1;
    put(b, x, y, w, "Connect your Google Cloud account (or explore offline with $0 sample data).", t.s(t.dim));
    y += 2;

    // Card 1: Google Cloud ADC status + Billing Project
    let card1_h = 7u16.min(body.bottom().saturating_sub(y));
    let card1 = Rect { x, y, width: w, height: card1_h };
    fill(b, card1, t.panel);
    let accent_col = if st.adc_ready { t.good } else { t.warn };
    for cy in card1.y..card1.bottom() {
        put(b, card1.x, cy, 1, "▌", t.s(accent_col).bg(t.panel));
    }
    let cx = card1.x + 2;
    let cright = card1.right().saturating_sub(2);
    let cw = cright.saturating_sub(cx);

    if st.adc_ready {
        runs(
            b,
            cx,
            card1.y + 1,
            cright,
            &[
                ("✓ ", t.bold(t.good).bg(t.panel)),
                ("Google Cloud credentials ready", t.bold(t.text).bg(t.panel)),
            ],
        );
        let adc_p = crate::bq::auth::adc_display_path();
        put_right(b, cx + 32, cright, card1.y + 1, &util::fit_mid(&adc_p, cw.saturating_sub(34) as usize), t.s(t.faint).bg(t.panel));
    } else {
        runs(
            b,
            cx,
            card1.y + 1,
            cright,
            &[
                ("! ", t.bold(t.warn).bg(t.panel)),
                ("No Google Cloud credentials found", t.bold(t.warn).bg(t.panel)),
            ],
        );
        let login_lbl = " l  Sign in with gcloud ";
        let lw = width(login_lbl) as u16;
        if cright > cx + lw + 34 {
            let lx = put_right(b, cx + 34, cright, card1.y + 1, login_lbl, t.bold(t.pill_fg).bg(t.warn));
            app.pointer.hits.push((Rect { x: lx, y: card1.y + 1, width: lw, height: 1 }, Hit::SetupGcloudLogin));
        }
        if card1_h >= 4 {
            put(
                b,
                cx,
                card1.y + 2,
                cw,
                "Press l to run `gcloud auth application-default login`, or press s to try the $0 sandbox.",
                t.s(t.dim).bg(t.panel),
            );
        }
    }

    // Billing project field inside Card 1
    let mut caret = None;
    if card1_h >= 6 {
        let py = card1.y + 4;
        put(b, cx, py, 18, "Billing project", t.s(t.dim).bg(t.panel));
        let fx = cx + 18;
        let fw = cright.saturating_sub(fx + 14).max(16);
        let field_r = Rect { x: fx, y: py, width: fw, height: 1 };
        if st.editing_project {
            caret = Some(single_field(b, field_r, t, &st.project, true, &mut app.pointer.hits));
        } else {
            fill(b, field_r, t.raised);
            let shown = if st.project.text.trim().is_empty() {
                "click or press p to set project…"
            } else {
                st.project.text.trim()
            };
            let pst = if st.project.text.trim().is_empty() { t.s(t.faint) } else { t.bold(t.accent) };
            put(b, field_r.x + 1, py, fw.saturating_sub(2), &util::fit(shown, fw.saturating_sub(2) as usize), pst.bg(t.raised));
            app.pointer.hits.push((field_r, Hit::SetupProject));
        }
        let hint_txt = if !app.cat.projects.is_empty() {
            format!("↑/↓ cycle ({}) · p edit", app.cat.projects.len())
        } else {
            "p to edit".into()
        };
        if cright > field_r.right() + 2 {
            put_right(b, field_r.right() + 2, cright, py, &hint_txt, t.s(t.faint).bg(t.panel));
        }
    }
    y += card1_h + 1;

    // Card 2: Cost & Safety Guardrails
    if y + 5 <= body.bottom() {
        let card2_h = 6u16.min(body.bottom().saturating_sub(y));
        let card2 = Rect { x, y, width: w, height: card2_h };
        fill(b, card2, t.panel);
        for cy in card2.y..card2.bottom() {
            put(b, card2.x, cy, 1, "▌", t.s(t.accent).bg(t.panel));
        }
        put(b, cx, card2.y + 1, cw, "Cost & Write Guardrails", t.bold(t.text).bg(t.panel));

        // Row 1: Read-only guard toggle
        let ry = card2.y + 3;
        let ro_pill = if st.read_only_guard { " ● ON " } else { " ○ OFF " };
        let ro_st = if st.read_only_guard { t.bold(t.good).bg(t.raised) } else { t.s(t.warn).bg(t.raised) };
        put(b, cx, ry, 24, "Read-only SQL guard", t.s(t.text).bg(t.panel));
        let px = put(b, cx + 24, ry, 9, ro_pill, ro_st);
        put(b, px + 2, ry, cright.saturating_sub(px + 2), "SELECT runs freely; writes show full SQL approval  (r)", t.s(t.dim).bg(t.panel));
        app.pointer.hits.push((Rect { x: cx, y: ry, width: cw, height: 1 }, Hit::SetupReadOnly));

        // Row 2: Confirm above USD presets
        if card2_h >= 6 {
            let cy2 = card2.y + 4;
            put(b, cx, cy2, 24, "Ask before runs above", t.s(t.text).bg(t.panel));
            let mut bx = cx + 24;
            for (i, &val) in CONFIRM_PRESETS.iter().enumerate() {
                let lbl = if val == 0.0 { " No limit ".into() } else { format!(" ${val:.2} ") };
                let bw = width(&lbl) as u16;
                if bx + bw > cright {
                    break;
                }
                let on = st.confirm_idx == i;
                let pst = if on { t.bold(t.pill_fg).bg(t.accent) } else { t.s(t.dim).bg(t.raised) };
                put(b, bx, cy2, bw, &lbl, pst);
                app.pointer.hits.push((Rect { x: bx, y: cy2, width: bw, height: 1 }, Hit::SetupConfirm(i)));
                bx += bw + 1;
            }
            if cright > bx + 4 {
                put_right(b, bx + 1, cright, cy2, "←/→ or $", t.s(t.faint).bg(t.panel));
            }
        }
    }

    let _ = right;
    caret
}

fn draw_step_ai(b: &mut Buffer, body: Rect, app: &mut App, t: &Theme, st: &mut SetupState) -> Option<(u16, u16)> {
    let x = body.x;
    let w = body.width;
    let mut y = body.y;

    let heading_end = put(b, x, y, w, "Step 2 · Choose Your AI Provider", t.bold(t.text));
    if let Some(note) = &st.ai_auto_note
        && body.right() > heading_end + 4
    {
        let avail = body.right().saturating_sub(heading_end + 4) as usize;
        put_right(b, heading_end + 2, body.right(), y, &util::fit(note, avail), t.s(t.accent2));
    }
    y += 1;
    put(b, x, y, w, "Pick an installed CLI, API, local Ollama, or No AI (SQL-only). You can switch anytime.", t.s(t.dim));
    y += 2;

    let inner = Rect { x, y, width: w, height: body.bottom().saturating_sub(y) };
    let lw = (inner.width * 38 / 100).clamp(28, 36);
    let left = Rect { width: lw, ..inner };
    let rp = Rect { x: inner.x + lw + 2, width: inner.width.saturating_sub(lw + 2), ..inner };

    // Left rail: No AI + 6 Providers (2 rows per item when tall, 1 row when compact)
    let step_y: u16 = if left.height >= 15 { 2 } else { 1 };
    let probing = app.ai.detected.is_empty();
    let total_rows = 1 + ALL_PROVIDERS.len();
    for idx in 0..total_rows {
        let ry = left.y + idx as u16 * step_y;
        if ry >= left.bottom() {
            break;
        }
        let selected = st.ai.sel == idx;
        let row_r = Rect { x: left.x, y: ry, width: left.width, height: 1 };
        if selected {
            fill(b, row_r, t.sel);
            put(b, left.x, ry, 1, "▌", t.s(t.accent2).bg(t.sel));
        }
        app.pointer.hits.push((row_r, Hit::AiSetupProvider(idx)));

        let prov = idx.checked_sub(1).and_then(|i| ALL_PROVIDERS.get(i).copied());
        let det = prov.and_then(|p| app.ai.detected.iter().find(|d| d.provider == p));
        let brand_col = super::logos::brand_color(prov, t);
        let icon = prov.map_or("⊘", Provider::icon);
        let name = match prov {
            None => "No AI (SQL-only)",
            Some(Provider::Ollama) => "Ollama (Local)",
            Some(Provider::ClaudeCli) => "Claude Code CLI",
            Some(Provider::CodexCli) => "OpenAI Codex CLI",
            Some(Provider::Antigravity) => "Antigravity (agy)",
            Some(Provider::Anthropic) => "Anthropic API",
            Some(Provider::OpenAi) => "OpenAI-Compatible",
        };
        let tag = match (prov, det) {
            (None, _) => ("off", t.faint),
            (_, None) if probing => ("…", t.faint),
            (_, Some(d)) if d.status == ProviderStatus::Ready => ("✓ ready", t.good),
            (_, Some(d)) if d.status == ProviderStatus::NeedsLogin => ("! login", t.warn),
            _ => ("·", t.faint),
        };
        let rx = put_right(b, left.x + 14, left.right().saturating_sub(1), ry, tag.0, t.s(tag.1));
        put(b, left.x + 2, ry, 2, icon, t.bold(brand_col));
        put(b, left.x + 4, ry, rx.saturating_sub(left.x + 5), name, if selected { t.bold(t.text) } else { t.s(t.text) });
    }

    // Right details pane: brand icon/logo + auth status + model + effort
    fill(b, rp, t.panel);
    let sel_prov = st.ai.provider();
    let brand_col = super::logos::brand_color(sel_prov, t);
    for px in rp.x..rp.right() {
        put(b, px, rp.y, 1, "▔", t.s(brand_col).bg(t.panel));
    }
    let rx0 = rp.x + 2;
    let rw = rp.width.saturating_sub(4);
    let mut ry = rp.y + 1;
    let mut caret = None;
    // Everything has to fit into a small terminal too.
    let gap = if rp.height >= 16 { 2 } else { 1 };

    if let Some(p) = sel_prov {
        let det = app.ai.detected.iter().find(|d| d.provider == p);
        let icon = p.icon();
        runs(b, rx0, ry, rp.right() - 2, &[(&format!("{icon} "), t.bold(brand_col).bg(t.panel)), (p.label(), t.bold(t.text).bg(t.panel))]);
        ry += gap;

        let (badge, bcol, detail) = match det {
            Some(d) => match d.status {
                ProviderStatus::Ready => ("✓ Ready", t.good, d.detail.clone()),
                ProviderStatus::NeedsLogin => ("! Sign in needed", t.warn, d.detail.clone()),
                ProviderStatus::Unavailable => ("○ Not detected", t.dim, d.detail.clone()),
            },
            None => (spin(), t.accent, "Detecting CLI & credentials…".into()),
        };
        let bx = put(b, rx0, ry, 18, badge, t.bold(bcol).bg(t.panel));
        put(b, bx + 1, ry, rp.right().saturating_sub(bx + 3), &util::fit(&detail, rw.saturating_sub(18) as usize), t.s(t.dim).bg(t.panel));
        ry += gap;

        if det.is_some_and(|d| d.status == ProviderStatus::NeedsLogin)
            && let Some(cmd) = p.login_cmd()
            && ry < rp.bottom()
        {
            let lbl = format!(" s  Sign in ({}) ", cmd.join(" "));
            let lw_b = width(&lbl) as u16;
            put(b, rx0, ry, lw_b.min(rw), &lbl, t.bold(t.pill_fg).bg(t.warn));
            app.pointer.hits.push((Rect { x: rx0, y: ry, width: lw_b.min(rw), height: 1 }, Hit::AiSetupSignIn));
            ry += gap;
        }

        // Model selector
        if ry + 1 < rp.bottom() {
            put(b, rx0, ry, rw, "MODEL  (←/→ cycle · / custom)", t.s(t.dim).bg(t.panel));
            ry += 1;
            let active_prov = app.ai.client.provider();
            let models = st.ai.models_for(&app.ai.detected, &app.ai.models, active_prov);
            if st.ai.editing_model {
                caret = Some(single_field(b, Rect { x: rx0, y: ry, width: rw, height: 1 }, t, &st.ai.custom_model, true, &mut app.pointer.hits));
            } else {
                let mut mx = rx0;
                for (i, m) in models.iter().take(4).enumerate() {
                    let lbl = format!(" {} ", util::fit(m, 20));
                    let mw = width(&lbl) as u16;
                    if mx + mw > rp.right() - 2 {
                        break;
                    }
                    let on = i == st.ai.model_idx;
                    let mst = if on { t.bold(t.pill_fg).bg(t.accent) } else { t.s(t.dim).bg(t.raised) };
                    put(b, mx, ry, mw, &lbl, mst);
                    app.pointer.hits.push((Rect { x: mx, y: ry, width: mw, height: 1 }, Hit::AiSetupModel(i)));
                    mx += mw + 1;
                }
            }
            ry += gap;
        }

        // Reasoning effort pills
        if ry + 1 < rp.bottom() {
            put(b, rx0, ry, rw, "REASONING EFFORT  (1-4)", t.s(t.dim).bg(t.panel));
            ry += 1;
            let mut ex = rx0;
            for (i, eff) in ALL_EFFORTS.iter().enumerate() {
                let lbl = format!(" {} {} ", i + 1, eff.id());
                let ew = width(&lbl) as u16;
                if ex + ew > rp.right() - 2 {
                    break;
                }
                let on = i == st.ai.effort_idx;
                let est = if on { t.bold(t.pill_fg).bg(t.accent2) } else { t.s(t.dim).bg(t.raised) };
                put(b, ex, ry, ew, &lbl, est);
                app.pointer.hits.push((Rect { x: ex, y: ry, width: ew, height: 1 }, Hit::AiSetupEffort(i)));
                ex += ew + 1;
            }
            ry += gap;
        }

        if p.supports_ghost() && ry < rp.bottom() {
            let gpill = if st.ai.ghost { " ● Inline ghost text ON (g) " } else { " ○ Inline ghost text OFF (g) " };
            let gst = if st.ai.ghost { t.bold(t.good).bg(t.raised) } else { t.s(t.dim).bg(t.raised) };
            let gw = width(gpill) as u16;
            put(b, rx0, ry, gw.min(rw), gpill, gst);
            app.pointer.hits.push((Rect { x: rx0, y: ry, width: gw.min(rw), height: 1 }, Hit::AiSetupGhost));
            ry += gap;
        }

        // Rows of results are only sent to an AI when the user says so here.
        if ry < rp.bottom() {
            let on = st.read_results;
            let pill = if on { " ● AI reads results ON (d) " } else { " ○ AI reads results OFF (d) " };
            let end = put(b, rx0, ry, rw, pill, if on { t.bold(t.good).bg(t.raised) } else { t.s(t.dim).bg(t.raised) });
            let what = match (on, p == Provider::Ollama) {
                (false, _) => "It sees schemas, never result rows".to_string(),
                (true, true) => "Needs a large model to be of use".into(),
                (true, false) => format!("Rows go to {}", p.badge()),
            };
            put(b, end + 1, ry, (rp.right() - 2).saturating_sub(end + 1), &what, t.s(t.dim).bg(t.panel));
            app.pointer.hits.push((Rect { x: rx0, y: ry, width: rw, height: 1 }, Hit::SetupAiData));
            ry += 1;
        }
        if ry < rp.bottom() {
            let mut bx = put(b, rx0, ry, rw, if rw < 56 { "Budget ($) " } else { "Budget per question ($) " }, t.s(t.dim).bg(t.panel));
            for (i, &gb) in BUDGETS.iter().enumerate() {
                let lbl = if gb == 0.0 { " ask ".into() } else { format!(" {gb} GB ") };
                let bw = width(&lbl) as u16;
                if bx + bw > rp.right() - 2 {
                    break;
                }
                let on = st.budget_gb == gb;
                put(b, bx, ry, bw, &lbl, if on && st.read_results { t.bold(t.pill_fg).bg(t.accent) } else if on { t.s(t.text).bg(t.raised) } else { t.s(t.dim).bg(t.raised) });
                app.pointer.hits.push((Rect { x: bx, y: ry, width: bw, height: 1 }, Hit::SetupBudget(i)));
                bx += bw + 1;
            }
        }
    } else {
        runs(b, rx0, ry, rp.right() - 2, &[("⊘ ", t.bold(t.dim).bg(t.panel)), ("No AI — Pure BigQuery SQL Mode", t.bold(t.text).bg(t.panel))]);
        ry += 2;
        for line in wrap("Zero AI calls, zero prompts, zero background model probes. All SQL authoring, dry-run cost guards, local profiling, charts, and dashboards work 100% locally. Enable AI anytime from the bottom-right status bar.", rw as usize) {
            if ry >= rp.bottom() {
                break;
            }
            put(b, rx0, ry, rw, &line, t.s(t.dim).bg(t.panel));
            ry += 1;
        }
    }

    caret
}

fn draw_step_feel(b: &mut Buffer, body: Rect, app: &mut App, t: &Theme, st: &mut SetupState) -> Option<(u16, u16)> {
    let x = body.x;
    let w = body.width;
    let mut y = body.y;

    put(b, x, y, w, "Step 3 · Editor Feel & Live Theme Preview", t.bold(t.text));
    y += 1;
    put(b, x, y, w, "Cycle themes with ←/→ to preview live behind this card, and choose your editing style.", t.s(t.dim));
    y += 2;

    // Theme selector card
    let tc_h = 5u16.min(body.bottom().saturating_sub(y));
    let tc = Rect { x, y, width: w, height: tc_h };
    fill(b, tc, t.panel);
    for cy in tc.y..tc.bottom() {
        put(b, tc.x, cy, 1, "▌", t.s(t.accent2).bg(t.panel));
    }
    let cx = tc.x + 2;
    let cw = tc.width.saturating_sub(4);
    put(b, cx, tc.y + 1, cw, "COLOR THEME  (←/→ live preview)", t.bold(t.text).bg(t.panel));
    let mut tx = cx;
    for (i, &name) in THEME_NAMES.iter().enumerate() {
        let lbl = if name == "auto" { " auto (terminal) ".into() } else { format!(" {name} ") };
        let tw = width(&lbl) as u16;
        if tx + tw > tc.right().saturating_sub(2) {
            break;
        }
        let on = st.theme_idx == i;
        let st_pill = if on { t.bold(t.pill_fg).bg(t.accent2) } else { t.s(t.dim).bg(t.raised) };
        put(b, tx, tc.y + 3, tw, &lbl, st_pill);
        app.pointer.hits.push((Rect { x: tx, y: tc.y + 3, width: tw, height: 1 }, Hit::SetupTheme(i)));
        tx += tw + 1;
    }
    y += tc_h + 1;

    // Keybinding style selector (2 side-by-side cards: Standard vs Vim)
    if y + 5 <= body.bottom() {
        let kc_h = 5u16;
        let half = w.saturating_sub(2) / 2;
            let cards = [
            (false, "Standard Keys (VS Code / SQL)", "Type SQL immediately · Ctrl+Enter runs · Esc → Results"),
            (true, "Vim Modal Keys  (v / Space)", "Normal / Insert / Visual · hjkl · Space leader menu"),
        ];
        for (idx, (is_vim, title_s, desc)) in cards.iter().enumerate() {
            let kx = x + idx as u16 * (half + 2);
            let kr = Rect { x: kx, y, width: half, height: kc_h };
            let on = st.vim == *is_vim;
            let bg = if on { t.sel } else { t.panel };
            fill(b, kr, bg);
            for cy in kr.y..kr.bottom() {
                put(b, kr.x, cy, 1, "▌", t.s(if on { t.good } else { t.border }).bg(bg));
            }
            let dot = if on { "● " } else { "○ " };
            runs(
                b,
                kr.x + 2,
                kr.y + 1,
                kr.right() - 2,
                &[(dot, t.bold(if on { t.good } else { t.faint }).bg(bg)), (*title_s, if on { t.bold(t.text).bg(bg) } else { t.s(t.text).bg(bg) })],
            );
            for (li, line) in wrap(desc, half.saturating_sub(4) as usize).iter().take(2).enumerate() {
                put(b, kr.x + 2, kr.y + 2 + li as u16, half.saturating_sub(4), line, t.s(t.dim).bg(bg));
            }
            app.pointer.hits.push((kr, Hit::SetupVim(*is_vim)));
        }
        y += kc_h + 1;
    }

    // Live configuration summary strip
    if y + 2 <= body.bottom() {
        let proj = if st.project.text.trim().is_empty() { "choose later" } else { st.project.text.trim() };
        let ai_s = st.ai.provider().map_or_else(
            || "No AI".into(),
            |p| {
                let m = st.ai.chosen_model(&app.ai.detected, &app.ai.models, app.ai.client.provider());
                if m.is_empty() || m == "default" { p.badge().into() } else { format!("{} ({})", p.badge(), util::fit(&m, 14)) }
            },
        );
        let ro_s = if st.read_only_guard { "RO Guard ON" } else { "RO Guard OFF" };
        let keys_s = if st.vim { "Vim" } else { "Standard" };
        let summary = format!("Summary: {proj} · AI: {ai_s} · {ro_s} · Theme: {} · Keys: {keys_s}", st.theme_name());
        put(b, x, y + 1, w, &util::fit(&summary, w as usize), t.s(t.dim));
    }

    None
}
