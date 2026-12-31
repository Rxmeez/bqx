//! Rendering for the AI Mini-Dashboard Builder (Blueprint Preview & parallel
//! generation progress) and the two-pane AI Connection Studio (brand logos,
//! truthful auth status, model & effort selector, and live verification).
use super::*;
use crate::dashboard;
use crate::util::{self, width};
use ratatui::crossterm::event::{KeyCode, KeyModifiers};

// ---- Phase 2: AI Mini-Dashboard & Blueprint Preview Overlay ------------

pub fn draw_ai_dash(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, st: &mut crate::app::ai_dash::AiDashState) -> Option<(u16, u16)> {
    use crate::app::ai_dash::AiDashPhase;
    let w = area.width.saturating_sub(6).clamp(52, 110).min(area.width.saturating_sub(2));
    let inner_w_est = w.saturating_sub(6) as usize;
    let prompt_lines = st.prompt.wrap_lines(inner_w_est).0.len();
    let max_prompt_h = (area.height / 3).clamp(3, 8) as usize;
    let prompt_box_h = prompt_lines.clamp(2, max_prompt_h) as u16;
    let revise_lines = st.revise.wrap_lines(inner_w_est).0.len();
    let revise_box_h = revise_lines.clamp(1, 4) as u16;
    let h = match st.phase {
        AiDashPhase::Prompt => 11 + prompt_box_h + u16::from(st.error.is_some()),
        AiDashPhase::Planning => 17,
        AiDashPhase::Blueprint | AiDashPhase::EditingWidget => 26,
        AiDashPhase::Revising => 25 + revise_box_h,
        AiDashPhase::Generating => (11 + st.progress.len() as u16 * 2).clamp(16, 24),
    }
    .min(area.height.saturating_sub(2));
    let r = Rect { x: area.x + (area.width.saturating_sub(w)) / 2, y: area.y + (area.height.saturating_sub(h)) / 2, width: w, height: h };
    fill(b, r, t.raised);
    for x in r.x..r.right() {
        put(b, x, r.y, 1, "▔", t.s(t.accent2).bg(t.raised));
    }
    app.pointer.hits.push((r, Hit::Card));

    let (x, right) = (r.x + 2, r.right() - 2);
    let inner_w = right.saturating_sub(x);
    let heading = if st.append_to_active { "✦ AI Dashboard · Add Widgets" } else { "✦ AI Mini-Dashboard Builder" };
    put(b, x, r.y + 1, inner_w, heading, t.bold(t.text));

    // Clickable provider switcher pill in the top-right corner.
    let prov = app.ai.client.provider();
    let prov_lbl = if app.cfg.ai.enabled {
        format!(" {} {} · {} · Ctrl+P ", prov.icon(), prov.badge(), app.ai.client.effort().id())
    } else {
        " ⊘ No AI · Ctrl+P ".into()
    };
    let px = put_right(b, x + 24, right, r.y + 1, &prov_lbl, t.s(t.accent2).bg(t.panel));
    app.pointer.hits.push((Rect { x: px, y: r.y + 1, width: right.saturating_sub(px), height: 1 }, Hit::Press(KeyCode::Char('p'), KeyModifiers::CONTROL)));

    let mut caret = None;
    match st.phase {
        AiDashPhase::Prompt => {
            put(b, x, r.y + 3, inner_w, "Describe what you want to monitor (tables & schemas are grounded automatically):", t.s(t.dim));
            if st.prompt.has_active_pastes() {
                put_right(b, x + 40, right, r.y + 3, "hover [[ … ]] to preview", t.s(t.accent2));
            } else if prompt_lines > 1 {
                let meta = format!("{prompt_lines} lines · {} chars", st.prompt.text.chars().count());
                put_right(b, x + 40, right, r.y + 3, &meta, t.s(t.faint));
            }
            let fr = Rect { x, y: r.y + 5, width: inner_w, height: prompt_box_h };
            let placeholder = "e.g. Track daily orders & revenue by status, conversion rate, and top recent days";
            caret = Some(multiline_field(b, fr, t, &st.prompt, placeholder, true, &mut app.pointer.hits));
            let after_box = fr.bottom() + 1;
            if after_box < r.bottom().saturating_sub(2) {
                put(b, x, after_box, inner_w, "Step 1: Blueprint Preview (edit cards before writing SQL)   Step 2: Free BigQuery dry-run check", t.s(t.faint));
            }
            if let Some(e) = &st.error
                && after_box + 1 < r.bottom().saturating_sub(2)
            {
                put(b, x, after_box + 1, inner_w, &util::fit(e, inner_w as usize), t.s(t.bad));
            }
            let go_lbl = " Enter · Plan Blueprint ";
            let gx = put(b, x, r.bottom() - 2, inner_w, go_lbl, t.bold(t.bg).bg(t.accent));
            app.pointer.hits.push((Rect { x, y: r.bottom() - 2, width: gx.saturating_sub(x), height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
            put_right(b, gx + 2, right, r.bottom() - 2, "Shift+Enter newline   Ctrl+P AI   Esc close", t.s(t.dim));
        }
        AiDashPhase::Planning => {
            let brand = super::logos::brand_color(Some(prov), t);
            let elapsed = st.since.map_or(0.0, |s| s.elapsed().as_secs_f64());
            let mut y = r.y + 3;
            let stats = if st.plan_chars > 0 {
                format!("{elapsed:.1}s · {} chars", util::count(st.plan_chars as u64))
            } else {
                format!("{elapsed:.1}s")
            };
            let rx = put_right(b, x + 20, right, y, &stats, t.s(t.dim)).saturating_sub(2);
            put(b, x, y, rx.saturating_sub(x), &format!("Prompt: {}", util::fit(&st.prompt.text, rx.saturating_sub(x + 8) as usize)), t.s(t.dim));
            y += 2;

            // Live step checklist for grounding + blueprint design.
            for (label, done) in st.plan_steps.iter().rev().take(3).collect::<Vec<_>>().into_iter().rev() {
                if y >= r.bottom().saturating_sub(3) {
                    break;
                }
                let (icon, ic, tc) = if *done {
                    ("✓", t.s(t.good), t.s(t.dim))
                } else {
                    (spin(), t.bold(brand), t.bold(t.text))
                };
                runs(b, x, y, right, &[(icon, ic), (" ", Style::new()), (label, tc)]);
                y += 1;
            }
            if st.plan_steps.is_empty() && y < r.bottom().saturating_sub(3) {
                put(b, x, y, inner_w, &format!("{} {}", spin(), st.step_msg), t.bold(brand));
                y += 1;
            }

            // Collapsible AI thinking disclosure (click or press `t` to expand/collapse).
            if y < r.bottom().saturating_sub(3) {
                y += 1;
                let th_y = y;
                let max_th = r.bottom().saturating_sub(y + 3).min(6);
                let next_y = draw_thinking_box(b, x, y, inner_w, max_th, t, &st.thinking, st.thought_ms, st.think_since, st.plan_chars > 0, st.show_thinking, "t");
                if next_y > th_y {
                    app.pointer.hits.push((Rect { x, y: th_y, width: inner_w, height: 1 }, Hit::ToggleThinking));
                    y = next_y;
                }
            }
            if y + 1 < r.bottom().saturating_sub(2) {
                pulse_bar(b, x, y + 1, inner_w.min(48), t, brand, app.cfg.animations);
            }

            let cancel_lbl = " Esc Cancel ";
            let cw = width(cancel_lbl) as u16;
            let cx = put_right(b, x + 20, right, r.bottom() - 2, cancel_lbl, t.s(t.text).bg(t.panel));
            app.pointer.hits.push((Rect { x: cx, y: r.bottom() - 2, width: cw, height: 1 }, Hit::Press(KeyCode::Esc, KeyModifiers::NONE)));
            put(b, x, r.bottom() - 2, cx.saturating_sub(x + 2), "Building editable Blueprint Preview (no SQL run yet)", t.s(t.faint));
        }
        AiDashPhase::Blueprint | AiDashPhase::Revising | AiDashPhase::EditingWidget => {
            if let Some(bp) = &st.blueprint {
                let mut y = r.y + 3;
                // Board summary line
                let filters_s = if bp.filters.is_empty() {
                    "none".into()
                } else {
                    bp.filters.iter().map(|f| format!("@{}", f.name)).collect::<Vec<_>>().join(", ")
                };
                let mut cx = put(b, x, y, inner_w, &bp.name, t.bold(t.accent2));
                cx = put(b, cx + 2, y, right.saturating_sub(cx + 2), &format!(" Date: {} ", dashboard::date_range_label(&bp.date_range)), t.s(t.text).bg(t.panel));
                put(b, cx + 2, y, right.saturating_sub(cx + 2), &format!("Filters: {filters_s}"), t.s(t.dim));
                y += 1;
                if !st.tables.is_empty() {
                    let tnames = st.tables.iter().take(4).map(|tr| tr.table.as_str()).collect::<Vec<_>>().join(", ");
                    put(b, x, y, inner_w, &format!("Grounded tables: {tnames}"), t.s(t.faint));
                    y += 1;
                }
                y += 1;

                // Widget cards list
                let bottom_reserve = match st.phase {
                    AiDashPhase::EditingWidget => 7,
                    AiDashPhase::Revising => 5 + revise_box_h,
                    _ => 4,
                };
                let max_y = r.bottom().saturating_sub(bottom_reserve);
                for (i, wdef) in bp.widgets.iter().enumerate() {
                    if y + 1 >= max_y {
                        break;
                    }
                    let on = i == st.sel;
                    let row1 = Rect { x, y, width: inner_w, height: 2 };
                    if on {
                        fill(b, row1, t.sel);
                    }
                    app.pointer.hits.push((row1, Hit::AiDashWidget(i)));
                    let chk = if wdef.enabled { "[✓]" } else { "[ ]" };
                    let kind_tag = format!(" {} ", wdef.kind.to_uppercase());
                    let width_tag = format!(" {} ", if wdef.width.eq_ignore_ascii_case("full") { "FULL" } else { "HALF" });
                    let kcol = match wdef.kind.to_ascii_lowercase().as_str() {
                        "tile" | "kpi" => t.good,
                        "table" => t.warn,
                        _ => t.accent,
                    };
                    let mut wx = put(b, x + 1, y, 4, chk, t.s(if wdef.enabled { t.good } else { t.faint }));
                    wx = put(b, wx + 1, y, 9, &kind_tag, t.bold(t.bg).bg(kcol));
                    wx = put(b, wx + 1, y, 8, &width_tag, t.s(t.dim).bg(t.panel));
                    put(b, wx + 2, y, right.saturating_sub(wx + 2), &util::fit(&wdef.title, right.saturating_sub(wx + 2) as usize), t.bold(if wdef.enabled { t.text } else { t.faint }));
                    put(b, x + 5, y + 1, inner_w.saturating_sub(5), &util::fit(&wdef.goal, inner_w.saturating_sub(5) as usize), t.s(t.dim));
                    y += 3;
                }
            }
            if st.phase == AiDashPhase::EditingWidget {
                let ey = r.bottom() - 6;
                put(b, x, ey, inner_w, "Edit selected widget (Tab switch field · Enter save · Esc cancel):", t.s(t.accent));
                let lw = 7u16;
                let fw = inner_w.saturating_sub(lw + 1);
                for (fi, (lbl, inp)) in [("Title:", &st.edit_title), ("Goal:", &st.edit_goal)].iter().enumerate() {
                    let row_y = ey + 1 + fi as u16;
                    let active = st.edit_field == fi;
                    put(b, x, row_y, lw, lbl, if active { t.bold(t.accent) } else { t.s(t.dim) });
                    let fr = Rect { x: x + lw + 1, y: row_y, width: fw, height: 1 };
                    let c = single_field(b, fr, t, inp, active, &mut app.pointer.hits);
                    if active {
                        caret = Some(c);
                    }
                }
            } else if st.phase == AiDashPhase::Revising {
                let ry = r.bottom().saturating_sub(4 + revise_box_h);
                put(b, x, ry, inner_w, "Tweak blueprint (Enter revise · Shift+Enter newline · Esc cancel):", t.s(t.accent));
                let fr = Rect { x, y: ry + 1, width: inner_w, height: revise_box_h };
                caret = Some(multiline_field(b, fr, t, &st.revise, "e.g. Add a conversion KPI tile and split revenue by country", true, &mut app.pointer.hits));
            }
            if let Some(e) = &st.error {
                put(b, x, r.bottom() - 3, inner_w, &util::fit(e, inner_w as usize), t.s(t.bad));
            }
            let go_lbl = " ▶ Enter · Generate SQL & Dry-Run ";
            let gx = put(b, x, r.bottom() - 2, inner_w, go_lbl, t.bold(t.bg).bg(t.good));
            app.pointer.hits.push((Rect { x, y: r.bottom() - 2, width: gx.saturating_sub(x), height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));
            let mut bx = right;
            for (lbl, key) in [
                (" e Edit ", KeyCode::Char('e')),
                (" r Revise ", KeyCode::Char('r')),
                (" d Dates ", KeyCode::Char('d')),
                (" w Width ", KeyCode::Char('w')),
                (" v View ", KeyCode::Char('v')),
                (" Space Toggle ", KeyCode::Char(' ')),
            ] {
                let bw = width(lbl) as u16;
                if bx >= gx + 2 + bw {
                    let px = put_right(b, gx + 2, bx, r.bottom() - 2, lbl, t.s(t.dim).bg(t.panel));
                    app.pointer.hits.push((Rect { x: px, y: r.bottom() - 2, width: bw, height: 1 }, Hit::Press(key, KeyModifiers::NONE)));
                    bx = px.saturating_sub(1);
                }
            }
        }
        AiDashPhase::Generating => {
            let brand = super::logos::brand_color(Some(prov), t);
            let total_w = st.progress.len().max(1);
            let done_w = st.progress.iter().filter(|w| w.done).count();
            let est_bytes: u64 = st.progress.iter().filter_map(|w| w.bytes).sum();
            let elapsed = st.since.map_or(0.0, |s| s.elapsed().as_secs_f64());

            // Overall progress bar row: [██████░░░░░░] 3/5 verified · 12.4 MB · 8.1s
            let bar_w = 14usize;
            let filled = (done_w * bar_w) / total_w;
            let bar_fill = "█".repeat(filled);
            let bar_rest = "░".repeat(bar_w - filled);
            let bytes_s = if est_bytes > 0 { format!(" · {}", util::bytes(est_bytes)) } else { String::new() };
            let summary = format!(" {done_w}/{total_w} verified{bytes_s} · {elapsed:.1}s");
            runs(
                b,
                x,
                r.y + 3,
                right,
                &[
                    ("[", t.s(t.dim)),
                    (&bar_fill, t.s(t.good)),
                    (&bar_rest, t.s(t.border)),
                    ("]", t.s(t.dim)),
                    (&summary, t.bold(t.text)),
                ],
            );

            // Per-widget live status rows + streaming SQL / thinking preview under active widget.
            let mut y = r.y + 5;
            let max_y = r.bottom().saturating_sub(3);
            for wp in &st.progress {
                if y >= max_y {
                    break;
                }
                let active = !wp.done && wp.step != "queued";
                let (icon, col) = if wp.done && !wp.failed {
                    ("✓", t.good)
                } else if wp.failed {
                    ("!", t.warn)
                } else if wp.step == "queued" {
                    ("·", t.faint)
                } else {
                    (spin(), brand)
                };
                let mut right_parts = vec![];
                if let Some(ms) = wp.took_ms {
                    right_parts.push(format!("{:.1}s", ms as f64 / 1000.0));
                } else if let Some(s) = wp.started {
                    right_parts.push(format!("{:.1}s", s.elapsed().as_secs_f64()));
                }
                if let Some(bytes) = wp.bytes {
                    right_parts.push(util::bytes(bytes));
                }
                let right_s = right_parts.join(" · ");
                let rx = if right_s.is_empty() { right } else { put_right(b, x + 22, right, y, &right_s, t.s(t.dim)).saturating_sub(2) };
                let mut wx = put(b, x, y, 2, icon, t.bold(col));
                wx = put(b, wx + 1, y, rx.saturating_sub(wx + 1), &wp.title, if active { t.bold(t.text) } else { t.s(t.text) });
                let attempt_s = if wp.attempt > 1 && !wp.done { format!(" (attempt {})", wp.attempt) } else { String::new() };
                let step_lbl = format!("{}{attempt_s}", wp.step);
                put(b, wx + 2, y, rx.saturating_sub(wx + 2), &step_lbl, t.s(col));
                y += 1;

                // Show live 1–2 line SQL or thinking preview directly under the active widget.
                if active && y < max_y {
                    let sql_preview = crate::ai::partial_sql(&wp.draft);
                    if !sql_preview.is_empty() {
                        let lines: Vec<&str> = sql_preview.lines().filter(|l| !l.trim().is_empty()).collect();
                        let take = (max_y - y).min(2) as usize;
                        let skip = lines.len().saturating_sub(take);
                        for (li, line) in lines.into_iter().skip(skip).enumerate() {
                            if y >= max_y {
                                break;
                            }
                            let trimmed = util::fit(line, inner_w.saturating_sub(4) as usize);
                            put(b, x + 2, y, 1, "│", t.s(t.border));
                            let end_x = put(b, x + 4, y, inner_w.saturating_sub(5), &trimmed, t.s(t.dim));
                            if li + 1 == take && end_x < right {
                                put(b, end_x, y, 1, "▍", t.bold(brand));
                            }
                            y += 1;
                        }
                    } else if !st.thinking.is_empty() {
                        let last_th = st.thinking.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
                        if !last_th.is_empty() {
                            put(b, x + 2, y, 1, "│", t.s(t.border));
                            let snippet = format!("◈ {}", util::fit(last_th, inner_w.saturating_sub(8) as usize));
                            put(b, x + 4, y, inner_w.saturating_sub(5), &snippet, t.s(t.dim).add_modifier(Modifier::ITALIC));
                            y += 1;
                        }
                    }
                }
            }

            let cancel_lbl = " Esc Cancel ";
            let cw = width(cancel_lbl) as u16;
            let cx = put_right(b, x + 20, right, r.bottom() - 2, cancel_lbl, t.s(t.text).bg(t.panel));
            app.pointer.hits.push((Rect { x: cx, y: r.bottom() - 2, width: cw, height: 1 }, Hit::Press(KeyCode::Esc, KeyModifiers::NONE)));
            put(b, x, r.bottom() - 2, cx.saturating_sub(x + 2), "Every widget is verified with a $0 BigQuery dry-run before opening", t.s(t.faint));
        }
    }
    caret
}

// ---- Two-Pane AI Connection Studio (Logos, No AI, Model & Effort) ------

fn brand_meta(p: Option<crate::ai::Provider>, t: &Theme) -> (&'static str, &'static str, Color) {
    use crate::ai::Provider;
    let col = super::logos::brand_color(p, t);
    match p {
        None => ("No AI (Off)", "100% manual BigQuery · zero AI calls or probes", col),
        Some(Provider::Ollama) => ("Ollama (Local)", "Runs locally · zero schemas or SQL leave localhost", col),
        Some(Provider::ClaudeCli) => ("Claude · Claude Code", "Uses your Claude Pro/Max login via `claude` CLI", col),
        Some(Provider::CodexCli) => ("OpenAI Codex", "Uses your ChatGPT Plus/Pro login via `codex` CLI", col),
        Some(Provider::Antigravity) => ("Google Antigravity", "Uses your Google account via `agy` CLI (Neon, Helium, Carbon)", col),
        Some(Provider::Anthropic) => ("Anthropic API", "Direct HTTPS to api.anthropic.com (ANTHROPIC_API_KEY)", col),
        Some(Provider::OpenAi) => ("OpenAI-Compatible API", "OpenAI API, LM Studio, llama.cpp, vLLM, or OpenRouter", col),
    }
}

pub fn draw_ai_setup(b: &mut Buffer, area: Rect, app: &mut App, t: &Theme, st: &mut crate::app::ai_dash::AiSetupState) -> Option<(u16, u16)> {
    use crate::ai::{ALL_EFFORTS, ALL_PROVIDERS, Provider, ProviderStatus};
    use crate::app::ai_dash::{AiSetupFocus, AiTestState};

    let w = area.width.saturating_sub(6).clamp(56, 124).min(area.width.saturating_sub(2));
    let h = 30u16.min(area.height.saturating_sub(2));
    if w < 52 || h < 14 {
        return None;
    }
    let r = Rect { x: area.x + (area.width.saturating_sub(w)) / 2, y: area.y + (area.height.saturating_sub(h)) / 2, width: w, height: h };
    fill(b, r, t.raised);
    for x in r.x..r.right() {
        put(b, x, r.y, 1, "▔", t.s(t.accent2).bg(t.raised));
    }
    app.pointer.hits.push((r, Hit::Card));

    let (x, right) = (r.x + 2, r.right() - 2);
    put(b, x, r.y + 1, right.saturating_sub(x), "✦ AI Provider, Model & Effort", t.bold(t.text));
    let sel_status = st.status_for(&app.ai.detected);
    let needs_login = sel_status == Some(ProviderStatus::NeedsLogin);
    let (apply_lbl, apply_bg) = if needs_login {
        (" → Enter · Sign in ", t.warn)
    } else if st.provider().is_none() {
        (" ✓ Enter · Turn AI Off ", t.good)
    } else {
        (" ✓ Enter · Apply & Verify ", t.good)
    };
    let ax = put_right(b, x + 26, right, r.y + 1, apply_lbl, t.bold(t.bg).bg(apply_bg));
    app.pointer.hits.push((Rect { x: ax, y: r.y + 1, width: right.saturating_sub(ax), height: 1 }, Hit::Press(KeyCode::Enter, KeyModifiers::NONE)));

    // Two-pane layout: left provider rail, right pixel logo + model + effort controls.
    let inner = Rect { x, y: r.y + 3, width: right.saturating_sub(x), height: h.saturating_sub(6) };
    let lw = (inner.width * 36 / 100).clamp(28, 38);
    let left = Rect { width: lw, ..inner };
    let rp = Rect { x: inner.x + lw + 2, width: inner.width.saturating_sub(lw + 2), ..inner };

    // Left rail: No AI (index 0) + 6 Providers (index 1..=6).
    let active_enabled = app.cfg.ai.enabled;
    let active_prov = app.ai.client.provider();
    let probing = app.ai.detected.is_empty();
    put(b, left.x, left.y, left.width, "PROVIDERS", t.bold(if st.focus == AiSetupFocus::Providers { t.accent } else { t.dim }));

    let total_rows = 1 + ALL_PROVIDERS.len();
    for idx in 0..total_rows {
        let y = left.y + 2 + idx as u16 * 2;
        if y >= left.bottom() {
            break;
        }
        let selected = st.sel == idx;
        let row_r = Rect { x: left.x, y, width: left.width, height: 1 };
        if selected {
            fill(b, row_r, t.sel);
        }
        app.pointer.hits.push((row_r, Hit::AiSetupProvider(idx)));

        let prov = idx.checked_sub(1).and_then(|i| ALL_PROVIDERS.get(i).copied());
        let is_active = match prov {
            None => !active_enabled,
            Some(p) => active_enabled && p == active_prov,
        };
        let det = prov.and_then(|p| app.ai.detected.iter().find(|d| d.provider == p));
        let brand_col = super::logos::brand_color(prov, t);
        let icon = prov.map_or("⊘", Provider::icon);
        let name = match prov {
            None => "No AI (Off)",
            Some(Provider::Ollama) => "Ollama (Local)",
            Some(Provider::ClaudeCli) => "Claude Code",
            Some(Provider::CodexCli) => "OpenAI Codex",
            Some(Provider::Antigravity) => "Antigravity (agy)",
            Some(Provider::Anthropic) => "Anthropic API",
            Some(Provider::OpenAi) => "OpenAI-Compatible",
        };
        let tag = match (prov, det) {
            (None, _) if is_active => ("● active", t.good),
            (None, _) => ("off", t.faint),
            (_, None) if probing => ("…", t.faint),
            (_, Some(d)) if d.status == ProviderStatus::NeedsLogin => ("! login", t.warn),
            (_, Some(d)) if d.status == ProviderStatus::Ready && is_active => ("● active", t.good),
            (_, Some(d)) if d.status == ProviderStatus::Ready => ("✓", t.good),
            (_, _) if is_active => ("● setup", t.warn),
            _ => ("·", t.faint),
        };
        let usage = prov.and_then(|p| usage_left(app, p, t));
        // Next to a number there is no room for the word.
        let word = if usage.is_some() { tag.0.trim_end_matches(" active") } else { tag.0 };
        let mut rx = put_right(b, left.x + 12, left.right().saturating_sub(1), y, word, t.s(tag.1));
        if let Some((l, c)) = usage {
            rx = put_right(b, left.x + 12, rx.saturating_sub(1), y, &format!("{l} left"), t.s(c));
        }
        put(b, left.x + 1, y, 2, icon, t.bold(brand_col));
        let room = rx.saturating_sub(left.x + 5);
        // `Antigravity (agy)` in full or without the brackets, never cut within them.
        let name = if width(name) > room as usize { name.split(" (").next().unwrap_or(name) } else { name };
        put(b, left.x + 4, y, room, name, if selected { t.bold(t.text) } else { t.s(t.text) });
    }

    // Right pane: High-res pixel logo + truthful auth/test controls + Model & Effort selectors.
    fill(b, rp, t.panel);
    let sel_prov = st.provider();
    let (title_str, subtitle, brand_col) = brand_meta(sel_prov, t);
    for px in rp.x..rp.right() {
        put(b, px, rp.y, 1, "▔", t.s(brand_col).bg(t.panel));
    }
    let rx0 = rp.x + 2;
    let rw = rp.width.saturating_sub(4);
    // Compact layout on small terminals (e.g. 80x24) so Model, Effort 1-4, and Ghost never clip.
    let compact_logo = rp.height < 21 || rw < 42;
    let (tx, tw, status_y, btn_y, mut y) = if compact_logo {
        let icon = sel_prov.map_or("⊘", Provider::icon);
        put(b, rx0, rp.y + 1, rw, &format!("{icon} {title_str}"), t.bold(t.text));
        put(b, rx0, rp.y + 2, rw, &util::fit(subtitle, rw as usize), t.s(t.dim));
        (rx0, rw, rp.y + 3, rp.y + 4, rp.y + 6)
    } else {
        let logo_r = Rect { x: rx0, y: rp.y + 1, width: super::logos::LOGO_W.min(rw), height: super::logos::LOGO_H.min(rp.height.saturating_sub(2)) };
        super::logos::draw(b, logo_r, sel_prov, t.panel, t);
        let tx = rx0 + super::logos::LOGO_W + 3;
        let tw = rp.right().saturating_sub(tx + 2);
        put(b, tx, rp.y + 1, tw, title_str, t.bold(t.text));
        for (i, l) in wrap(subtitle, tw as usize).iter().take(2).enumerate() {
            put(b, tx, rp.y + 2 + i as u16, tw, l, t.s(t.dim));
        }
        (tx, tw, rp.y + 5, rp.y + 7, rp.y + super::logos::LOGO_H + 2)
    };
    let mut caret = None;
    if let Some(p) = sel_prov {
        // Truthful live auth status badge + actionable Sign in / Test buttons beside the logo.
        let det = app.ai.detected.iter().find(|d| d.provider == p);
        let (badge, bcol, status_txt) = match det {
            Some(d) => match d.status {
                ProviderStatus::Ready => ("✓ Ready", t.good, d.detail.clone()),
                ProviderStatus::NeedsLogin => ("! Sign in", t.warn, d.detail.clone()),
                ProviderStatus::Unavailable => ("✗ Setup", t.bad, d.detail.clone()),
            },
            None => (spin(), t.accent, "Checking CLI sign-in & credentials…".into()),
        };
        let bx = put(b, tx, status_y, 12, badge, t.bold(bcol));
        put(b, bx + 1, status_y, rp.right().saturating_sub(bx + 3), &util::fit(&status_txt, tw.saturating_sub(11) as usize), t.s(t.dim));

        // Action pills right below status: `Sign in` (for CLIs needing login) and `Test connection`.
        let mut act_x = tx;
        if needs_login
            && let Some(cmd) = p.login_cmd()
        {
            let lbl = format!(" s  Sign in ({}) ", cmd.join(" "));
            let lw = width(&lbl) as u16;
            if act_x + lw <= rp.right() - 2 {
                put(b, act_x, btn_y, lw, &lbl, t.bold(t.pill_fg).bg(t.warn));
                app.pointer.hits.push((Rect { x: act_x, y: btn_y, width: lw, height: 1 }, Hit::AiSetupSignIn));
            }
        } else if det.is_some_and(|d| d.status == ProviderStatus::Ready) {
            let tlbl = match &st.test_state {
                AiTestState::Running(_, t0) => format!(" {} Testing {:.1}s ", spin(), t0.elapsed().as_secs_f64()),
                _ => " ▷ t  Test connection ".into(),
            };
            let tw_btn = width(&tlbl) as u16;
            if act_x + tw_btn <= rp.right() - 2 {
                let tst = match &st.test_state {
                    AiTestState::Running(..) => t.bold(t.accent).bg(t.raised),
                    _ => t.bold(t.text).bg(t.raised),
                };
                put(b, act_x, btn_y, tw_btn, &tlbl, tst);
                app.pointer.hits.push((Rect { x: act_x, y: btn_y, width: tw_btn, height: 1 }, Hit::AiSetupTest));
                act_x += tw_btn + 2;
            }
            if p.login_cmd().is_some() {
                let rlbl = " s  Re-auth ";
                let rw_btn = width(rlbl) as u16;
                if act_x + rw_btn <= rp.right() - 2 {
                    put(b, act_x, btn_y, rw_btn, rlbl, t.s(t.dim).bg(t.raised));
                    app.pointer.hits.push((Rect { x: act_x, y: btn_y, width: rw_btn, height: 1 }, Hit::AiSetupSignIn));
                }
            }
        }

        // What is left of the subscription: a bar for each limit, or a line on small terminals.
        let limits = app.ai.limits.of(p).map_or(&[][..], |u| &u.limits);
        if compact_logo {
            let line = limits.iter().map(|l| format!("{} {} left", l.name, l.percent())).collect::<Vec<_>>().join(" · ");
            put(b, rx0, btn_y + 1, rw, &line, t.s(t.dim));
        } else {
            for (i, l) in limits.iter().take(2).enumerate() {
                let (ly, col) = (btn_y + 2 + i as u16, left_color(l.left(), t));
                put(b, tx, ly, 8, &l.name, t.s(t.dim));
                let full = (l.left() * 10.0).ceil() as usize;
                let end = runs(b, tx + 8, ly, rp.right() - 2, &[(&"▰".repeat(full), t.s(if col == t.dim { t.good } else { col })), (&"▱".repeat(10 - full), t.s(t.faint)), (&format!(" {:>4} left", l.percent()), t.s(t.text))]);
                let resets = l.resets().map_or(String::new(), |r| format!(" · resets {r}"));
                put(b, end, ly, rp.right().saturating_sub(end + 2), &resets, t.s(t.dim));
            }
        }

        // Live test result banner (between logo and model selector).
        match &st.test_state {
            AiTestState::Ok(msg) => {
                put(b, rx0, y, rw, &util::fit(&format!("✓ {msg}"), rw as usize), t.bold(t.good));
                y += 2;
            }
            AiTestState::Err(msg) => {
                put(b, rx0, y, rw, &util::fit(&format!("✗ {msg}"), rw as usize), t.bold(t.bad));
                y += 2;
            }
            AiTestState::Running(_, t0) => {
                let m = format!("{} Running live end-to-end check on {} ({:.1}s)…", spin(), p.badge(), t0.elapsed().as_secs_f64());
                put(b, rx0, y, rw, &util::fit(&m, rw as usize), t.s(t.accent2));
                y += 2;
            }
            AiTestState::Idle => {}
        }

        // Model selector section
        let m_focus = st.focus == AiSetupFocus::Model || st.editing_model;
        let m_hdr = if st.editing_model { "▌ MODEL  (type custom model · Enter apply · Esc back)" } else { "MODEL  (←/→ or click · / custom)" };
        put(b, rx0, y, rw, m_hdr, t.bold(if m_focus { t.accent } else { t.dim }));
        y += 1;
        if st.editing_model {
            let fr = Rect { x: rx0, y, width: rw, height: 1 };
            caret = Some(single_field(b, fr, t, &st.custom_model, true, &mut app.pointer.hits));
            y += 3;
        } else {
            let models = st.models_for(&app.ai.detected, &app.ai.models, active_prov);
            let mut mx = rx0;
            let mut mrow = 0u16;
            for (i, m) in models.iter().take(8).enumerate() {
                let lbl = format!(" {m} ");
                let pw = width(&lbl) as u16;
                if mx + pw > rx0 + rw && mx > rx0 {
                    mx = rx0;
                    mrow += 1;
                    if mrow >= 2 {
                        break;
                    }
                }
                let on = i == st.model_idx;
                let pst = if on { t.bold(t.bg).bg(brand_col) } else { t.s(t.text).bg(t.raised) };
                put(b, mx, y + mrow, pw.min((rx0 + rw).saturating_sub(mx)), &lbl, pst);
                app.pointer.hits.push((Rect { x: mx, y: y + mrow, width: pw.min((rx0 + rw).saturating_sub(mx)), height: 1 }, Hit::AiSetupModel(i)));
                mx += pw + 1;
            }
            y += 3;
        }

        // Reasoning Effort selector section
        if y + 3 < rp.bottom() {
            let e_focus = st.focus == AiSetupFocus::Effort;
            put(b, rx0, y, rw, "REASONING EFFORT  (1-4 or click)", t.bold(if e_focus { t.accent } else { t.dim }));
            y += 1;
            let mut ex = rx0;
            for (i, eff) in ALL_EFFORTS.iter().enumerate() {
                let lbl = format!(" {} {} ", i + 1, eff.label());
                let pw = width(&lbl) as u16;
                let on = i == st.effort_idx;
                let est = if on { t.bold(t.bg).bg(t.accent2) } else { t.s(t.dim).bg(t.raised) };
                put(b, ex, y, pw.min((rx0 + rw).saturating_sub(ex)), &lbl, est);
                app.pointer.hits.push((Rect { x: ex, y, width: pw.min((rx0 + rw).saturating_sub(ex)), height: 1 }, Hit::AiSetupEffort(i)));
                ex += pw + 1;
            }
            y += 1;
            let eff_note = match st.effort() {
                crate::ai::Effort::Low => "Fastest answers, minimal thinking — great for quick SQL",
                crate::ai::Effort::Medium => "Balanced speed and reasoning quality (recommended)",
                crate::ai::Effort::High => "Deep reasoning for multi-CTE SQL & multi-widget dashboards",
                crate::ai::Effort::Max => "Maximum thinking budget for the hardest analytical problems",
            };
            put(b, rx0, y, rw, &util::fit(eff_note, rw as usize), t.s(t.faint));
            y += 2;
        }

        // Ghost text note / toggle
        if y < rp.bottom() {
            if p.supports_ghost() {
                let g_lbl = format!("{} Inline ghost text autocomplete (g)", if st.ghost { "[✓]" } else { "[ ]" });
                let gw = width(&g_lbl) as u16;
                put(b, rx0, y, rw, &g_lbl, t.s(if st.ghost { t.good } else { t.dim }));
                app.pointer.hits.push((Rect { x: rx0, y, width: gw.min(rw), height: 1 }, Hit::AiSetupGhost));
            } else {
                let gets = if app.cfg.ai.read_results { "It gets schemas, sampled values, your prompt & rows of results" } else { "It gets schemas, sampled values & your prompt, never result rows" };
                put(b, rx0, y, rw, gets, t.s(t.faint));
            }
        }
    } else {
        put(b, tx, rp.y + 6, tw, "● AI is completely disabled", t.bold(t.text));
        for line in [
            "• Zero network requests, zero CLI spawns, zero ghost text",
            "• BigQuery SQL, slicing, charts, exports & boards stay 100% ready",
            "• Click ⊘ No AI in the bottom bar anytime to reconnect",
        ] {
            if y < rp.bottom() {
                put(b, rx0, y, rw, &util::fit(line, rw as usize), t.s(t.dim));
                y += 1;
            }
        }
    }

    let foot = "↑↓ provider   ←→ model/effort   s sign in   t test   1-4 effort   / custom   Enter apply/sign in   Esc close";
    put(b, x, r.bottom() - 2, right.saturating_sub(x), &util::fit(foot, right.saturating_sub(x) as usize), t.s(t.dim));
    caret
}
