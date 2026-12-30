//! Mouse input. Views record what each region means in `App::hits`; everything
//! here works from that map, so nothing needs to know the layout.
use super::overlay::*;
use super::state::*;
use super::{Action, App};
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M, MouseButton, MouseEvent, MouseEventKind as E};
use ratatui::layout::Rect;
use std::time::{Duration, Instant};

/// What a held button is moving. Captured on press, so a fast pointer that
/// leaves the thin handle keeps dragging it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drag {
    Split,
    Explorer,
    /// Visible column, the pointer's start and the width it had.
    Column(usize, u16, u16),
    Text(Rect),
    /// Text selection drag inside any single-line or multi-line `Input` box.
    Input(Rect, TextInputGeo),
    /// Text selection drag inside the AI conversation transcript.
    Transcript(Rect, usize),
    /// Scrollbar track.
    Bar(Rect, Pane),
}

const DOUBLE: Duration = Duration::from_millis(400);

impl App {
    fn hit(&self, x: u16, y: u16) -> Option<(Rect, Hit)> {
        self.pointer.hits.iter().rev().find(|(r, _)| r.contains((x, y).into())).cloned()
    }

    pub(super) fn mouse(&mut self, m: MouseEvent) {
        let (x, y) = (m.column, m.row);
        match m.kind {
            E::Moved => {
                let prev = self.pointer.hover;
                let old = prev.and_then(|(x, y)| self.hit(x, y));
                self.pointer.hover = Some((x, y));
                let cur = self.hit(x, y);
                // Repaint when the pointer reaches another target, or tracks across a chart point
                // so the floating hover tooltip follows cursor X/Y smoothly. Cells of a grid look
                // the same under it. An earlier message may have asked for a frame already.
                let tracking_point = matches!(cur.as_ref().map(|h| &h.1), Some(Hit::Point(_))) && prev != Some((x, y));
                let cell = |h: &Option<(Rect, Hit)>| matches!(h, Some((_, Hit::GridCell(..))));
                self.redraw |= tracking_point || old != cur && !(cell(&old) && cell(&cur));
            }
            E::ScrollDown | E::ScrollUp if m.modifiers.contains(M::SHIFT) => self.wheel_x(if m.kind == E::ScrollDown { 1 } else { -1 }),
            E::ScrollRight => self.wheel_x(1),
            E::ScrollLeft => self.wheel_x(-1),
            E::ScrollDown => self.wheel(x, y, 3),
            E::ScrollUp => self.wheel(x, y, -3),
            E::Down(b) => {
                let prefix = self.prefix.take();
                if let (Some(p), Some((_, Hit::Leader(c)))) = (prefix, self.hit(x, y)) {
                    self.prefix = Some(p);
                    return self.key(KeyEvent::from(K::Char(c)));
                }
                let now = Instant::now();
                let twice = self.pointer.click.is_some_and(|(t, cx, cy)| now - t < DOUBLE && (cx, cy) == (x, y));
                self.pointer.click = (!twice).then_some((now, x, y));
                self.press(b, m, twice);
            }
            E::Drag(MouseButton::Left) => self.dragged(m),
            E::Up(_) => self.pointer.drag = None,
            E::Drag(_) => {}
        }
    }

    fn wheel_x(&mut self, d: isize) {
        if self.overlay.is_none()
            && let Some(g) = self.grid()
        {
            g.top().move_col(d);
        }
    }

    /// Scrolls the view under the pointer; a cursor moves only to stay visible.
    fn wheel(&mut self, x: u16, y: u16, d: isize) {
        let slide = |top: &mut usize, sel: &mut usize, page: usize, n: usize| {
            *top = top.saturating_add_signed(d).min(n.saturating_sub(page));
            *sel = (*sel).clamp(*top, (*top + page.max(1) - 1).min(n.saturating_sub(1)).max(*top));
        };
        if let Some(o) = &mut self.overlay {
            match o {
                Overlay::Picker(p) => {
                    let n = p.view.len();
                    slide(&mut p.top, &mut p.sel, p.page, n);
                }
                Overlay::Settings(s) if s.edit.is_none() => {
                    let vis = s.visible_indices();
                    if !vis.is_empty() {
                        let cur = vis.iter().position(|&i| i == s.sel).unwrap_or(0);
                        let next = cur.saturating_add_signed(d.signum()).min(vis.len() - 1);
                        s.sel = vis[next];
                        if s.sel != 0 {
                            s.preview_theme = false;
                        }
                    }
                }
                Overlay::Help { top, .. } => *top = top.saturating_add_signed(d),
                Overlay::ApproveWrite { scroll, sql, .. } => {
                    let max_line = sql.lines().count().saturating_sub(1);
                    *scroll = scroll.saturating_add_signed(d).min(max_line);
                }
                Overlay::Cell(cv) => cv.step(d),
                Overlay::CopyAs { sel } => {
                    let n = super::facet::COPY_AS_FORMATS.len();
                    *sel = sel.saturating_add_signed(d.signum()).min(n - 1);
                }
                Overlay::Facet(st) => {
                    let n = st.view.len();
                    if n > 0 {
                        st.sel = st.sel.saturating_add_signed(d).min(n - 1);
                    }
                }
                Overlay::DashFilter(df) if !df.editing => match df.mode {
                    super::dashboard::FilterMode::Date => {
                        let n = crate::dashboard::DATE_PRESETS.len() + 1;
                        df.sel = df.sel.saturating_add_signed(d.signum()).min(n - 1);
                    }
                    super::dashboard::FilterMode::Param(_) if !df.choices.is_empty() => {
                        df.sel = df.sel.saturating_add_signed(d.signum()).min(df.choices.len() - 1);
                    }
                    _ => {}
                },
                Overlay::WidgetStudio(s) => {
                    if s.focus == super::dashboard::StudioFocus::Sql {
                        s.ed.wheel(d);
                    } else if !s.editing_text {
                        let n = s.control_rows().len().max(1);
                        s.ctrl_sel = s.ctrl_sel.saturating_add_signed(d.signum()).min(n - 1);
                    }
                }
                Overlay::AiDash(st) => {
                    if let Some(bp) = &st.blueprint
                        && !bp.widgets.is_empty()
                    {
                        st.sel = st.sel.saturating_add_signed(d.signum()).min(bp.widgets.len() - 1);
                    }
                }
                _ => {}
            }
            return;
        }
        match self.hit(x, y).map(|h| h.1) {
            Some(Hit::Explorer(_) | Hit::ExplorerPane | Hit::Bar(Pane::Explorer)) => {
                let e = &mut self.explorer;
                let n = e.nodes.len();
                slide(&mut e.top, &mut e.sel, e.page, n);
                self.timers.peek_at = Some(Instant::now() + Duration::from_millis(120));
            }
            Some(Hit::EditorPane | Hit::Bar(Pane::Editor)) => {
                if let Some(q) = self.q() {
                    q.ed.wheel(d);
                }
            }
            Some(_) => {
                if let Some(q) = self.q()
                    && q.bottom == BottomView::Ai
                {
                    if d < 0 {
                        q.ai_thread.scroll_up = q.ai_thread.scroll_up.saturating_add((-d) as usize);
                    } else {
                        q.ai_thread.scroll_up = q.ai_thread.scroll_up.saturating_sub(d as usize);
                    }
                    return;
                }
                if let Some(g) = self.grid() {
                    let s = g.top();
                    let n = s.rows.len();
                    slide(&mut s.top, &mut s.row, s.page, n);
                    self.maybe_more();
                    return;
                }
                let (area_y, zoomed) = (self.layout.area.y, self.layout.zoom);
                match &mut self.tab().kind {
                    TabKind::Jobs(j) => {
                        let detail_top = area_y + 3 + (j.page as u16);
                        if y > detail_top && !zoomed {
                            j.scroll = j.scroll.saturating_add_signed(d);
                        } else {
                            let n = j.view.len();
                            slide(&mut j.top, &mut j.sel, j.page, n);
                            let end = j.top + j.page + 20 >= n && j.next.is_some();
                            self.timers.detail_at = Some(Instant::now() + Duration::from_millis(200));
                            if end {
                                self.jobs_page(true);
                            }
                        }
                    }
                    TabKind::Table(t) => t.sel = t.sel.saturating_add_signed(d),
                    TabKind::Query(q) => q.plan_top = q.plan_top.saturating_add_signed(d),
                    TabKind::Dashboard(db) => {
                        db.scroll = db.scroll.saturating_add_signed(d).min(db.content_h.saturating_sub(db.view_h));
                    }
                    TabKind::File(_) | TabKind::Catalog(_) => {}
                }
            }
            None => {}
        }
    }

    fn press(&mut self, b: MouseButton, m: MouseEvent, twice: bool) {
        let at = self.hit(m.column, m.row);
        if self.overlay.is_some() {
            match at {
                Some((_, Hit::PickItem(i))) => {
                    let mut trigger = true;
                    match &mut self.overlay {
                        Some(Overlay::Picker(p)) => p.sel = i,
                        Some(Overlay::Menu { sel, .. } | Overlay::Cheaper { sel }) => *sel = i,
                        Some(Overlay::ScriptJobs(s)) => s.sel = i,
                        // Single-click selects a setting so its description can be read first;
                        // clicking the already-selected row (or double-clicking) toggles/edits it.
                        Some(Overlay::Settings(d)) => {
                            d.filtering = false;
                            if i != 0 {
                                d.preview_theme = false;
                            }
                            if d.sel != i && !twice {
                                d.sel = i;
                                d.edit = None;
                                trigger = false;
                            } else {
                                d.sel = i;
                                d.edit = None;
                            }
                        }
                        _ => {}
                    }
                    if trigger {
                        self.overlay_key(KeyEvent::from(K::Enter));
                    }
                }
                Some((_, Hit::Press(k, mods))) => self.overlay_key(KeyEvent::new(k, mods)),
                Some((_, Hit::Format(i))) => {
                    if let Some(Overlay::Export { format, .. }) = &self.overlay {
                        for _ in 0..(i + 3 - *format) % 3 {
                            self.overlay_key(KeyEvent::from(K::Tab));
                        }
                    } else if let Some(Overlay::SaveTable(s)) = &mut self.overlay {
                        s.disp = crate::bq::client::WriteDisposition::ALL[i % 3];
                        s.armed = false;
                        s.note = None;
                    }
                }
                Some((_, Hit::Role(i))) => self.versus_role(i, None),
                Some((_, Hit::Rows(want))) => {
                    match &mut self.overlay {
                        Some(Overlay::Export { all, .. }) => *all = want,
                        Some(Overlay::Scope(s)) => {
                            // The second click on a choice takes it.
                            if s.all == want {
                                return self.accept_scope();
                            }
                            (s.all, s.go, s.armed) = (want, false, false);
                        }
                        _ => {}
                    }
                }
                Some((_, Hit::AiSetupProvider(idx))) => {
                    let active_prov = self.ai.client.provider();
                    let cfg_model = self.cfg.ai.ask_model.clone();
                    if let Some(Overlay::AiSetup(st)) = &mut self.overlay {
                        st.sel = idx;
                        st.focus = super::ai_dash::AiSetupFocus::Providers;
                        st.test_state = super::ai_dash::AiTestState::Idle;
                        st.sync_model_for(&cfg_model, &self.ai.detected, &self.ai.models, active_prov);
                    } else if let Some(Overlay::Setup(st)) = &mut self.overlay {
                        st.ai_touched = true;
                        st.ai_auto_note = None;
                        st.ai.sel = idx;
                        st.ai.test_state = super::ai_dash::AiTestState::Idle;
                        st.ai.sync_model_for(&cfg_model, &self.ai.detected, &self.ai.models, active_prov);
                    }
                }
                Some((_, Hit::AiSetupModel(idx))) => {
                    let active_prov = self.ai.client.provider();
                    if let Some(Overlay::AiSetup(st)) = &mut self.overlay {
                        let models = st.models_for(&self.ai.detected, &self.ai.models, active_prov);
                        if let Some(m) = models.get(idx) {
                            st.model_idx = idx;
                            st.focus = super::ai_dash::AiSetupFocus::Model;
                            st.editing_model = false;
                            st.test_state = super::ai_dash::AiTestState::Idle;
                            st.custom_model = Input::new(m.clone());
                        }
                    } else if let Some(Overlay::Setup(st)) = &mut self.overlay {
                        let models = st.ai.models_for(&self.ai.detected, &self.ai.models, active_prov);
                        if let Some(m) = models.get(idx) {
                            st.ai_touched = true;
                            st.ai.model_idx = idx;
                            st.ai.editing_model = false;
                            st.ai.custom_model = Input::new(m.clone());
                        }
                    }
                }
                Some((_, Hit::AiSetupEffort(idx))) => {
                    if let Some(Overlay::AiSetup(st)) = &mut self.overlay {
                        st.effort_idx = idx.min(crate::ai::ALL_EFFORTS.len() - 1);
                        st.focus = super::ai_dash::AiSetupFocus::Effort;
                        st.test_state = super::ai_dash::AiTestState::Idle;
                    } else if let Some(Overlay::Setup(st)) = &mut self.overlay {
                        st.ai_touched = true;
                        st.ai.effort_idx = idx.min(crate::ai::ALL_EFFORTS.len() - 1);
                    }
                }
                Some((_, Hit::AiSetupGhost)) => {
                    if let Some(Overlay::AiSetup(st)) = &mut self.overlay {
                        st.ghost = !st.ghost;
                    } else if let Some(Overlay::Setup(st)) = &mut self.overlay {
                        st.ai_touched = true;
                        st.ai.ghost = !st.ai.ghost;
                    }
                }
                Some((_, Hit::AiSetupSignIn)) => {
                    if let Some(Overlay::AiSetup(st)) = &self.overlay
                        && let Some(p) = st.provider()
                    {
                        self.start_ai_login(p);
                    } else if let Some(Overlay::Setup(st)) = &self.overlay
                        && let Some(p) = st.ai.provider()
                    {
                        self.start_ai_login(p);
                    }
                }
                Some((_, Hit::AiSetupTest)) => self.ai_setup_test(),
                Some((_, Hit::SetupStep(i))) => {
                    if let Some(Overlay::Setup(mut st)) = self.overlay.take() {
                        st.editing_project = false;
                        st.ai.editing_model = false;
                        st.step = super::setup::SetupStep::from_index(i);
                        self.sync_setup_preview(&st);
                        self.overlay = Some(Overlay::Setup(st));
                    }
                }
                Some((_, Hit::SetupGcloudLogin)) => self.start_gcloud_login(),
                Some((_, Hit::SetupSandbox)) => {
                    if let Some(Overlay::Setup(st)) = self.overlay.take() {
                        self.skip_setup(*st, true);
                    }
                }
                Some((_, Hit::SetupProject)) => {
                    if let Some(Overlay::Setup(st)) = &mut self.overlay {
                        st.editing_project = true;
                    }
                }
                Some((_, Hit::SetupReadOnly)) => {
                    if let Some(Overlay::Setup(st)) = &mut self.overlay {
                        st.read_only_guard = !st.read_only_guard;
                    }
                }
                Some((_, Hit::SetupConfirm(i))) => {
                    if let Some(Overlay::Setup(st)) = &mut self.overlay {
                        st.confirm_idx = i.min(super::setup::CONFIRM_PRESETS.len() - 1);
                    }
                }
                Some((_, Hit::SetupAiData)) => {
                    if let Some(Overlay::Setup(st)) = &mut self.overlay {
                        st.ai_touched = true;
                        st.read_results = !st.read_results;
                    }
                }
                Some((_, Hit::SetupBudget(i))) => {
                    if let Some(Overlay::Setup(st)) = &mut self.overlay {
                        st.ai_touched = true;
                        st.budget_gb = super::setup::BUDGETS.get(i).copied().unwrap_or(1.0);
                    }
                }
                Some((_, Hit::SetupTheme(i))) => {
                    if let Some(Overlay::Setup(mut st)) = self.overlay.take() {
                        st.theme_idx = i.min(crate::ui::theme::NAMES.len() - 1);
                        self.sync_setup_preview(&st);
                        self.overlay = Some(Overlay::Setup(st));
                    }
                }
                Some((_, Hit::SetupVim(v))) => {
                    if let Some(Overlay::Setup(st)) = &mut self.overlay {
                        st.vim = v;
                    }
                }
                Some((_, Hit::SetupNext)) => {
                    if let Some(Overlay::Setup(mut st)) = self.overlay.take() {
                        if let Some(next) = st.step.next() {
                            st.step = next;
                            self.sync_setup_preview(&st);
                            self.overlay = Some(Overlay::Setup(st));
                        } else {
                            self.finish_setup(*st);
                        }
                    }
                }
                Some((_, Hit::SetupBack)) => {
                    if let Some(Overlay::Setup(mut st)) = self.overlay.take() {
                        if let Some(prev) = st.step.prev() {
                            st.step = prev;
                            self.sync_setup_preview(&st);
                        }
                        self.overlay = Some(Overlay::Setup(st));
                    }
                }
                Some((_, Hit::SetupSkip)) => {
                    if let Some(Overlay::Setup(st)) = self.overlay.take() {
                        self.skip_setup(*st, false);
                    }
                }
                Some((_, Hit::CopyAsItem(idx))) => {
                    if let Some(fmt) = super::facet::COPY_AS_FORMATS.get(idx) {
                        self.overlay = None;
                        self.copy_rows(fmt.0);
                    }
                }
                Some((_, Hit::FacetItem(idx))) => {
                    if let Some(Overlay::Facet(st)) = &mut self.overlay
                        && idx < st.view.len()
                    {
                        st.sel = idx;
                        st.toggle(idx);
                    }
                }
                Some((_, Hit::FacetAll)) => {
                    if let Some(Overlay::Facet(st)) = &mut self.overlay {
                        st.select_visible(true);
                    }
                }
                Some((_, Hit::FacetNone)) => {
                    if let Some(Overlay::Facet(st)) = &mut self.overlay {
                        st.select_visible(false);
                    }
                }
                Some((_, Hit::CellRow(idx))) => {
                    if let Some(Overlay::Cell(cv)) = &mut self.overlay
                        && idx < cv.view.len()
                    {
                        cv.sel = idx;
                        if twice && let Some(e) = cv.selected() {
                            let expr = e.sql_expr.clone();
                            crate::util::copy(&expr);
                            self.toast(Tone::Good, format!("Copied SQL: {}", crate::util::one_line(&expr, 54)));
                        }
                    }
                }
                Some((_, Hit::CellCopySql)) => {
                    if let Some(Overlay::Cell(cv)) = &self.overlay
                        && let Some(e) = cv.selected()
                    {
                        let expr = e.sql_expr.clone();
                        crate::util::copy(&expr);
                        self.toast(Tone::Good, format!("Copied SQL: {}", crate::util::one_line(&expr, 54)));
                    }
                }
                Some((_, Hit::CellCopyVal)) => {
                    if let Some(Overlay::Cell(cv)) = &self.overlay
                        && let Some(e) = cv.selected()
                    {
                        let val = e.raw_value.clone();
                        crate::util::copy(&val);
                        self.toast(Tone::Good, format!("Copied value: {}", crate::util::one_line(&val, 48)));
                    }
                }
                Some((_, Hit::CellCopyAll)) => {
                    if let Some(Overlay::Cell(cv)) = &self.overlay {
                        let txt = cv.text.clone();
                        crate::util::copy(&txt);
                        self.toast(Tone::Good, "Copied");
                    }
                }
                Some((_, Hit::CellSearch)) => {
                    if let Some(Overlay::Cell(cv)) = &mut self.overlay
                        && cv.has_tree()
                    {
                        cv.searching = !cv.searching;
                    }
                }
                Some((r, Hit::TextInput(geo))) => {
                    if b == MouseButton::Left {
                        self.place_input_cursor(r, geo, m, m.modifiers.contains(M::SHIFT));
                        if twice && let Some(inp) = self.input_for_geo(geo) {
                            let w = inp.word_at(inp.cur);
                            inp.go(w.start, false);
                            inp.go(w.end, true);
                        }
                        self.pointer.drag = Some(Drag::Input(r, geo));
                    }
                }
                Some((_, Hit::PasteChip(idx))) => {
                    if let Some(att) = self.active_paste_attachment(idx).cloned() {
                        let text = if att.is_sql {
                            crate::sql::format::format(&att.content)
                        } else {
                            att.content.clone()
                        };
                        crate::util::copy(&text);
                        self.toast(Tone::Good, format!("Copied {} ({} lines)", att.token, att.lines));
                    }
                }
                Some((_, Hit::CopyText(s))) => {
                    crate::util::copy(&s);
                    self.toast(Tone::Good, format!("Copied {}", crate::util::one_line(&s, 48)));
                }
                Some((_, Hit::DashFilterRow(idx))) => {
                    let mut submit = false;
                    if let Some(Overlay::DashFilter(df)) = &mut self.overlay {
                        match df.mode {
                            super::dashboard::FilterMode::Date => {
                                df.sel = idx.min(crate::dashboard::DATE_PRESETS.len());
                                df.editing = false;
                                submit = true;
                            }
                            super::dashboard::FilterMode::Param(_) => {
                                if idx < df.choices.len() {
                                    df.sel = idx;
                                    df.editing = false;
                                    submit = true;
                                }
                            }
                            super::dashboard::FilterMode::AddNew => {
                                df.new_field = idx.min(2);
                                if idx == 1 {
                                    df.new_ty = (df.new_ty + 1) % 4;
                                }
                            }
                        }
                    }
                    if submit {
                        self.overlay_key(KeyEvent::from(K::Enter));
                    }
                }
                Some((_, Hit::StudioRow(idx))) => {
                    let mut send: Option<K> = None;
                    if let Some(Overlay::WidgetStudio(s)) = &mut self.overlay {
                        s.focus = super::dashboard::StudioFocus::Controls;
                        s.editing_text = false;
                        let rows = s.control_rows();
                        let idx = idx.min(rows.len().saturating_sub(1));
                        let already = s.ctrl_sel == idx;
                        let row_name = rows.get(idx).copied().unwrap_or("");
                        s.ctrl_sel = idx;
                        match row_name {
                            "title" => s.editing_text = true,
                            "dashboard" if already && s.dash_choices.get(s.dash_sel).is_some_and(|c| c.0.is_none()) => {
                                s.editing_text = true;
                            }
                            _ => send = Some(K::Right),
                        }
                    }
                    if let Some(k) = send {
                        self.overlay_key(KeyEvent::from(k));
                    }
                }
                Some((r, Hit::AiDashWidget(idx))) => {
                    if let Some(Overlay::AiDash(st)) = &mut self.overlay
                        && let Some(bp) = &mut st.blueprint
                        && idx < bp.widgets.len()
                    {
                        if st.sel == idx || twice || m.column < r.x + 5 {
                            bp.widgets[idx].enabled = !bp.widgets[idx].enabled;
                        }
                        st.sel = idx;
                    }
                }
                Some((_, Hit::ToggleThinking)) => {
                    if let Some(Overlay::AiDash(st)) = &mut self.overlay {
                        st.show_thinking = !st.show_thinking;
                    }
                }
                Some((_, Hit::Card)) => {}
                // Clicking beside a dialog closes it, like everywhere else.
                _ => {
                    self.overlay_key(KeyEvent::from(K::Esc));
                    if b == MouseButton::Right {
                        self.press(b, m, false);
                    }
                }
            }
            return;
        }
        let Some((r, h)) = at else { return };
        if b == MouseButton::Middle {
            if let Hit::Tab(i) = h {
                self.switch(i);
                self.close_tab();
            }
            return;
        }
        let right = b == MouseButton::Right;
        match h {
            Hit::Tab(i) => {
                self.switch(i);
                if right {
                    return self.open_tab_menu(i, (m.column, m.row + 1));
                }
                return;
            }
            Hit::CloseTab(i) => {
                if i < self.tabs.len() {
                    let prev = self.active;
                    self.active = i;
                    self.close_tab();
                    if prev != i && prev < self.tabs.len() {
                        let next = if prev > i { prev - 1 } else { prev };
                        self.switch(next);
                    }
                }
                return;
            }
            Hit::Toast => {
                self.toast = None;
                return;
            }
            Hit::CopyText(s) => {
                crate::util::copy(&s);
                self.toast(Tone::Good, format!("Copied {}", crate::util::one_line(&s, 48)));
                return;
            }
            Hit::JumpToOffset(off) => {
                self.focus = Focus::Editor;
                if let Some(q) = self.q() {
                    let mut p = off.min(q.ed.text().len());
                    while p > 0 && !q.ed.text().is_char_boundary(p) {
                        p -= 1;
                    }
                    q.ed.cur = p;
                    q.popup = None;
                }
                return;
            }
            Hit::TableCol(idx, name) => {
                self.focus = Focus::Results;
                if let TabKind::Table(t) = &mut self.tab().kind {
                    t.sel = idx;
                }
                if right {
                    let items = vec![
                        MenuItem { label: format!("Copy column `{name}`"), key: 'y', what: MenuDo::CopyStr(name.clone()) },
                        MenuItem { label: "Query this table".into(), key: 's', what: MenuDo::Key('s') },
                        MenuItem { label: "Filter columns…".into(), key: '/', what: MenuDo::Key('/') },
                        MenuItem { label: "Copy table name".into(), key: 't', what: MenuDo::Key('y') },
                    ];
                    self.overlay = Some(Overlay::Menu { x: m.column, y: m.row + 1, items, sel: 0 });
                    return;
                }
                if twice {
                    crate::util::copy(&name);
                    self.toast(Tone::Good, format!("Copied column {name}"));
                }
                return;
            }
            Hit::NewTab => return self.act(Action::NewTab),
            Hit::Project => return self.act(Action::Projects),
            Hit::Do(Action::Menu) => return self.open_menu(Some((m.column, m.row + 1))),
            Hit::PaneMenu(f) => {
                self.focus = f;
                return self.open_menu(Some((m.column, m.row + 1)));
            }
            Hit::PaneKey(f, c) => {
                self.focus = f;
                return self.pane_key(KeyEvent::from(K::Char(c)));
            }
            Hit::ZoomPane(f) => {
                if self.layout.zoom && self.focus == f {
                    self.layout.zoom = false;
                } else {
                    self.focus = f;
                    self.layout.zoom = true;
                }
                return;
            }
            Hit::PaneHeader(f) => {
                if twice && !right {
                    if self.layout.zoom && self.focus == f {
                        self.layout.zoom = false;
                    } else {
                        self.focus = f;
                        self.layout.zoom = true;
                    }
                    return;
                }
                self.focus = f;
                if !right {
                    return;
                }
            }
            Hit::TutPrev => return self.tutorial_prev(),
            Hit::TutNext => return self.tutorial_next(),
            Hit::TutSkip => return self.finish_tutorial(false),
            Hit::AiBadge => return self.open_ai_provider_picker(),
            Hit::AskSelection => {
                let selected = self.q().and_then(|q| {
                    let sel = q.ed.selection()?;
                    let text = q.ed.text().get(sel)?.trim().to_string();
                    (!text.is_empty()).then_some(text)
                });
                if let Some(sel_sql) = selected {
                    if let Some(q) = self.q() {
                        q.ed.anchor = None;
                        if q.ed.vim.on {
                            q.ed.vim.mode = crate::editor::vim::Mode::Normal;
                        }
                    }
                    if !self.need_ai(Action::Ask) {
                        return;
                    }
                    self.open_ai_pane();
                    if let Some(q) = self.q() {
                        q.ai_thread.input = super::overlay::Input::default();
                        q.ai_thread.input.paste_multiline(&sel_sql);
                        q.ai_thread.input.key(KeyEvent::from(K::Char(' ')));
                        q.ai_thread.typing = true;
                    }
                }
                return;
            }
            Hit::ToggleThinking => {
                let tab = self.tab().id;
                if let Some(w) = self.ai.work.as_mut().filter(|w| w.tab == tab) {
                    w.show_thinking = !w.show_thinking;
                } else {
                    self.act(Action::ShowThought);
                }
                return;
            }
            Hit::BottomTab(view) => {
                if view == BottomView::Ai && !self.need_ai(Action::Ask) {
                    return;
                }
                self.set_bottom_view(view);
                return;
            }
            Hit::AiChatInput => {
                self.focus = Focus::Results;
                if let Some(q) = self.q() {
                    q.bottom = BottomView::Ai;
                    q.ai_thread.typing = true;
                    q.ai_thread.scroll_up = 0;
                    q.ai_thread.input.clear_selection();
                    q.ai_thread.transcript_sel = None;
                }
                return;
            }
            Hit::AiTranscript { top } => {
                self.focus = Focus::Results;
                if !right && let Some(q) = self.q() {
                    q.bottom = BottomView::Ai;
                    q.ai_thread.input.clear_selection();
                    let row = top + m.row.saturating_sub(r.y) as usize;
                    let col = m.column.saturating_sub(r.x) as usize;
                    if twice {
                        let end_col = q.ai_thread.transcript_lines.get(row).map_or(col, |s| s.trim_end().chars().count());
                        q.ai_thread.transcript_sel = Some(((row, 0), (row, end_col)));
                    } else if m.modifiers.contains(M::SHIFT)
                        && let Some((anc, _)) = q.ai_thread.transcript_sel
                    {
                        q.ai_thread.transcript_sel = Some((anc, (row, col)));
                    } else {
                        q.ai_thread.transcript_sel = Some(((row, col), (row, col)));
                    }
                    self.pointer.drag = Some(Drag::Transcript(r, top));
                }
                return;
            }
            Hit::TextInput(geo) => {
                if matches!(geo, TextInputGeo::Multiline { target: TextInputTarget::AiChat, .. }) {
                    self.focus = Focus::Results;
                    if let Some(q) = self.q() {
                        q.bottom = BottomView::Ai;
                        q.ai_thread.typing = true;
                        q.ai_thread.scroll_up = 0;
                    }
                }
                if !right {
                    self.place_input_cursor(r, geo, m, m.modifiers.contains(M::SHIFT));
                    if twice && let Some(inp) = self.input_for_geo(geo) {
                        let w = inp.word_at(inp.cur);
                        inp.go(w.start, false);
                        inp.go(w.end, true);
                    }
                    self.pointer.drag = Some(Drag::Input(r, geo));
                }
                return;
            }
            Hit::AiThreadClear => {
                self.request_clear_ai_thread();
                return;
            }
            Hit::AiAutoApply => {
                if let Some(q) = self.q() {
                    q.ai_thread.auto_apply = !q.ai_thread.auto_apply;
                    let on = q.ai_thread.auto_apply;
                    self.queue_save();
                    self.toast(Tone::Info, if on { "Auto-apply SQL: ON (1-click Revert always available)" } else { "Preview mode: click Apply or press a to apply SQL" });
                }
                return;
            }
            Hit::AiData => return self.toggle_ai_data(),
            Hit::AiAllow(a) => return self.answer_ai(a),
            Hit::AiAct(turn, i) => return self.open_ai_act(turn, i),
            Hit::AiTurnSteps(idx) => {
                if let Some(t) = self.q().and_then(|q| q.ai_thread.turns.get_mut(idx)) {
                    t.show_steps = !t.show_steps;
                }
                return;
            }
            Hit::AiChatSend => {
                self.focus = Focus::Results;
                self.ai_chat_key(KeyEvent::from(K::Enter));
                return;
            }
            Hit::AiStarter(prompt) => {
                self.ask_thread(prompt, prompt);
                return;
            }
            Hit::AiTurnThought(idx) => {
                if let Some(q) = self.q()
                    && let Some(t) = q.ai_thread.turns.get_mut(idx)
                {
                    t.show_thought = !t.show_thought;
                    q.ai_thread.sel = Some(idx);
                }
                return;
            }
            Hit::AiTurnSql(idx) => {
                if let Some(q) = self.q()
                    && let Some(t) = q.ai_thread.turns.get_mut(idx)
                {
                    t.show_sql = !t.show_sql;
                    q.ai_thread.sel = Some(idx);
                }
                return;
            }
            Hit::AiTurnApply(idx) => {
                self.apply_turn_sql(idx);
                return;
            }
            Hit::AiTurnRevert(idx) => {
                self.revert_turn_sql(idx);
                return;
            }
            Hit::AiTurnVerify(idx) => {
                self.verify_turn_sql(idx);
                return;
            }
            Hit::PasteChip(idx) => {
                if let Some(att) = self.active_paste_attachment(idx).cloned() {
                    let text = if att.is_sql { crate::sql::format::format(&att.content) } else { att.content.clone() };
                    crate::util::copy(&text);
                    self.toast(Tone::Good, format!("Copied {} ({} lines)", att.token, att.lines));
                }
                return;
            }
            Hit::Do(a) => return self.act(a),
            Hit::SchemaTable(key) => {
                if !self.layout.collapsed_tables.remove(&key) {
                    self.layout.collapsed_tables.insert(key);
                }
                return;
            }
            Hit::Insert(r, s) => return self.insert_column(&r, &s),
            Hit::Recent(i) => return self.open_history(i, false),
            Hit::Used(r) => return self.open_table(r, TablePage::Schema),
            Hit::Outside => return self.focus_main(),
            Hit::Press(k, mods) => return self.key(KeyEvent::new(k, mods)),
            Hit::Explorer(i) => {
                self.focus = Focus::Explorer;
                self.explorer.sel = i;
                self.timers.peek_at = Some(Instant::now());
                if !right {
                    // Folders open on one click, tables on two.
                    let table = matches!(self.explorer.nodes.get(i), Some(Node::Table(..)));
                    if table == twice {
                        self.explorer_open();
                    }
                    return;
                }
            }
            Hit::ExplorerPane => self.focus = Focus::Explorer,
            Hit::ResultsPane => self.focus = Focus::Results,
            Hit::ExplorerEdge => return self.pointer.drag = Some(Drag::Explorer),
            Hit::Splitter => return self.pointer.drag = Some(Drag::Split),
            Hit::Bar(p) => {
                self.pointer.drag = Some(Drag::Bar(r, p));
                return self.dragged(m);
            }
            Hit::EditorPane => {
                self.focus = Focus::Editor;
                if right && self.q().is_some_and(|q| q.ed.selection().is_some()) {
                    return self.open_menu(Some((m.column, m.row)));
                }
                self.place_cursor(r, m, false);
                if twice && let Some(q) = self.q() {
                    let w = q.ed.word_at(q.ed.cur);
                    q.ed.go(w.start, false);
                    q.ed.go(w.end, true);
                }
                self.pointer.drag = Some(Drag::Text(r));
            }
            Hit::GridCell(row, col) => {
                self.focus = Focus::Results;
                if let Some(g) = self.grid() {
                    let s = g.top();
                    if m.modifiers.contains(M::SHIFT) {
                        s.visual.get_or_insert(s.row);
                    } else if !right {
                        s.visual = None;
                    }
                    (s.row, s.col) = (row, col);
                    s.extend_visual();
                    if twice {
                        return self.grid_enter();
                    }
                }
            }
            Hit::Point(i) => {
                self.focus = Focus::Results;
                if let Some(g) = self.grid() {
                    g.top().row = i;
                    if twice {
                        return self.grid_enter();
                    }
                }
            }
            Hit::HeadEdge(col) => {
                if let Some(g) = self.grid() {
                    let s = g.top();
                    let i = s.visible()[col];
                    if twice {
                        s.col = col;
                        return s.toggle_width();
                    }
                    let w = s.cols[i].width;
                    self.pointer.drag = Some(Drag::Column(col, m.column, w));
                }
                return;
            }
            Hit::GridHead(col) => {
                self.focus = Focus::Results;
                let Some(g) = self.grid() else { return };
                let s = g.top();
                s.col = col;
                if !right {
                    // Ascending, descending, off. With a key held down the others stay.
                    let on = s.sorts.iter().find(|k| Some(k.0) == s.src()).filter(|_| s.sorts.len() == 1 || !m.modifiers.is_empty());
                    let k = K::Char(if on.is_some() { 'S' } else { 's' });
                    // As keys, so that they wait while many rows are being sorted.
                    return self.key(KeyEvent::new(k, if m.modifiers.is_empty() { M::NONE } else { M::ALT }));
                }
            }
            Hit::Filter(i) => return self.drop_filter(i),
            Hit::ProfileBin(col, bin_idx) => {
                self.focus = Focus::Results;
                if right {
                    return;
                }
                let filter_spec = self
                    .grid()
                    .and_then(|g| g.profile.as_ref())
                    .and_then(|(_, p)| p.bin_filters.get(bin_idx))
                    .and_then(|opt| opt.clone());
                if let Some(spec) = filter_spec {
                    use crate::grid::ops::ProfileBinFilter;
                    use crate::grid::sheet::{Filter, Op};
                    let fmt_num = |v: f64| {
                        let r = (v * 1000.0).round() / 1000.0;
                        if (r - r.round()).abs() < 1e-9 {
                            format!("{}", r.round() as i64)
                        } else {
                            format!("{r}")
                        }
                    };
                    let filters = match spec {
                        ProfileBinFilter::Equals(val) => vec![Filter { col, op: Op::Eq, val }],
                        ProfileBinFilter::Range { lo, hi, inclusive_hi } => vec![
                            Filter { col, op: Op::Ge, val: fmt_num(lo) },
                            Filter { col, op: if inclusive_hi { Op::Le } else { Op::Lt }, val: fmt_num(hi) },
                        ],
                    };
                    self.slice(super::slice::Slice::Filter(filters));
                }
                return;
            }
            Hit::Changes(w) => {
                self.focus = Focus::Results;
                let sorted = self.grid().is_some_and(|g| !g.top().sorts.is_empty());
                self.arrange(sorted, move |s| s.only_change(w));
                return;
            }
            Hit::Filters => return self.filter_menu(Some((m.column, m.row + 1))),
            Hit::Job(i) => {
                self.focus = Focus::Results;
                if let TabKind::Jobs(j) = &mut self.tab().kind {
                    j.sel = i;
                    j.scroll = 0;
                }
                self.timers.detail_at = Some(Instant::now());
                if twice {
                    return self.key(KeyEvent::from(K::Enter));
                }
            }
            Hit::TablePage(p) => {
                self.focus = Focus::Results;
                return self.set_page(p);
            }
            Hit::DashRefresh => return self.dash_refresh(None),
            Hit::DashDate => return self.open_dash_filter(super::dashboard::FilterMode::Date),
            Hit::DashFilter(i) => return self.open_dash_filter(super::dashboard::FilterMode::Param(i)),
            Hit::DashAddFilter => return self.open_dash_filter(super::dashboard::FilterMode::AddNew),
            Hit::DashCardAct(i, act) => {
                self.focus = Focus::Results;
                if let Some(d) = self.active_dash() {
                    d.sel = i;
                }
                match act {
                    DashCardAct::MoveLeft => self.dash_move_widget(i, -1),
                    DashCardAct::MoveRight => self.dash_move_widget(i, 1),
                    DashCardAct::Refresh => self.dash_refresh(Some(i)),
                    DashCardAct::Edit => self.open_widget_studio(Some(i)),
                    DashCardAct::Zoom => self.dash_zoom(i),
                }
                return;
            }
            Hit::QueryParam(name) => {
                self.open_params_overlay(Some(&name));
                return;
            }
            Hit::DashCrossFilter(wi, col, val) => {
                self.focus = Focus::Results;
                if !right {
                    self.dash_cross_filter(wi, &col, &val);
                }
                return;
            }
            Hit::DashWidget(i) => {
                self.focus = Focus::Results;
                if let Some(d) = self.active_dash() {
                    d.sel = i;
                }
                if twice && !right {
                    return self.dash_zoom(i);
                }
                if !right {
                    return;
                }
            }
            Hit::PickItem(_)
            | Hit::Leader(_)
            | Hit::Role(_)
            | Hit::Card
            | Hit::Format(_)
            | Hit::Rows(_)
            | Hit::AiSetupProvider(_)
            | Hit::AiSetupModel(_)
            | Hit::AiSetupEffort(_)
            | Hit::AiSetupGhost
            | Hit::AiSetupSignIn
            | Hit::AiSetupTest
            | Hit::SetupStep(_)
            | Hit::SetupGcloudLogin
            | Hit::SetupSandbox
            | Hit::SetupProject
            | Hit::SetupReadOnly
            | Hit::SetupConfirm(_)
            | Hit::SetupAiData
            | Hit::SetupBudget(_)
            | Hit::SetupTheme(_)
            | Hit::SetupVim(_)
            | Hit::SetupNext
            | Hit::SetupBack
            | Hit::SetupSkip
            | Hit::DashFilterRow(_)
            | Hit::StudioRow(_)
            | Hit::AiDashWidget(_)
            | Hit::CopyAsItem(_)
            | Hit::FacetItem(_)
            | Hit::FacetAll
            | Hit::FacetNone
            | Hit::CellRow(_)
            | Hit::CellCopySql
            | Hit::CellCopyVal
            | Hit::CellCopyAll
            | Hit::CellSearch => {}
        }
        if right {
            self.open_menu(Some((m.column, m.row)));
        }
    }

    fn dragged(&mut self, m: MouseEvent) {
        match self.pointer.drag {
            Some(Drag::Split) => {
                let h = self.layout.area.height.saturating_sub(2).max(1);
                self.layout.split = (m.row.saturating_sub(1) * 100 / h).clamp(12, 88);
                self.layout.split_set = true;
            }
            Some(Drag::Explorer) => self.layout.explorer_w = Some(m.column.saturating_sub(self.layout.area.x).clamp(18, (self.layout.area.width / 2).max(18))),
            Some(Drag::Column(col, x0, w)) => {
                if let Some(g) = self.grid() {
                    let s = g.top();
                    if let Some(&i) = s.visible().get(col) {
                        s.cols[i].width = (w as i32 + m.column as i32 - x0 as i32).clamp(3, 300) as u16;
                        s.cols[i].base = s.cols[i].width;
                    }
                }
            }
            Some(Drag::Text(r)) => {
                let m = MouseEvent { column: m.column.clamp(r.x, r.right() - 1), row: m.row.clamp(r.y, r.bottom() - 1), ..m };
                self.place_cursor(r, m, true);
            }
            Some(Drag::Input(r, geo)) => {
                let m = MouseEvent {
                    column: m.column.clamp(r.x, r.right()),
                    row: m.row.clamp(r.y, r.bottom().saturating_sub(1)),
                    ..m
                };
                self.place_input_cursor(r, geo, m, true);
            }
            Some(Drag::Transcript(r, top)) => {
                if let Some(q) = self.q()
                    && let Some((anc, _)) = q.ai_thread.transcript_sel
                {
                    let row = top + m.row.clamp(r.y, r.bottom().saturating_sub(1)).saturating_sub(r.y) as usize;
                    let col = m.column.clamp(r.x, r.right()).saturating_sub(r.x) as usize;
                    q.ai_thread.transcript_sel = Some((anc, (row, col)));
                }
            }
            Some(Drag::Bar(r, p)) => {
                let at = |n: usize| (m.row.saturating_sub(r.y) as usize).min(r.height as usize - 1) * n.saturating_sub(1) / (r.height as usize - 1).max(1);
                match p {
                    Pane::Explorer => self.explorer.sel = at(self.explorer.nodes.len()),
                    Pane::Editor => {
                        if let Some(q) = self.q() {
                            let l = at(q.ed.line_count());
                            let p = q.ed.line(l).start;
                            q.ed.go(p, false);
                        }
                    }
                    Pane::Grid => {
                        if let Some(g) = self.grid() {
                            let s = g.top();
                            s.row = at(s.rows.len());
                            self.maybe_more();
                        }
                    }
                }
            }
            None => {}
        }
    }

    fn place_cursor(&mut self, r: Rect, m: MouseEvent, select: bool) {
        let Some(q) = self.q() else { return };
        let p = q.ed.at_cell((m.row - r.y) as usize, (m.column - r.x) as usize);
        q.ed.go(p, select);
        q.popup = None;
        q.ghost = None;
    }

    fn input_for_geo(&mut self, geo: TextInputGeo) -> Option<&mut Input> {
        match geo {
            TextInputGeo::Multiline { target: TextInputTarget::AiChat, .. } => self.q().map(|q| &mut q.ai_thread.input),
            TextInputGeo::Multiline { target: TextInputTarget::Overlay, .. } | TextInputGeo::Single { .. } => {
                self.overlay.as_mut().and_then(|o| o.active_input_mut())
            }
        }
    }

    fn place_input_cursor(&mut self, r: Rect, geo: TextInputGeo, m: MouseEvent, select: bool) {
        let Some(inp) = self.input_for_geo(geo) else { return };
        let col = m.column.saturating_sub(r.x) as usize;
        let pos = match geo {
            TextInputGeo::Multiline { wrap_w, skip_rows, .. } => {
                let row = m.row.saturating_sub(r.y) as usize;
                inp.byte_at_cell(wrap_w, skip_rows, row, col)
            }
            TextInputGeo::Single { skip_cols } => inp.byte_at_single_cell(skip_cols, col),
        };
        inp.go(pos, select);
    }

    /// Actions for the focused item. `at` is the pointer; without it the menu
    /// opens beside the cursor.
    pub fn open_menu(&mut self, at: Option<(u16, u16)>) {
        use MenuDo::{Act, Key};
        let mut v: Vec<(&'static str, char, MenuDo)> = vec![];
        let sel = self.explorer.sel;
        let mut want = None;
        match (self.focus, &self.tabs[self.active].kind) {
            (Focus::Explorer, _) => {
                want = Some(Hit::Explorer(sel));
                match self.explorer.nodes.get(sel) {
                    Some(Node::Table(..)) => {
                        v.extend([("Open", 'l', Key('l')), ("Preview rows (free)", 'p', Key('p')), ("Query recent rows", 's', Key('s'))]);
                        v.extend([("Insert name into query", 't', Key('t')), ("Copy name", 'y', Key('y'))]);
                    }
                    Some(_) => v.extend([("Expand or collapse", 'l', Key('l')), ("Use this project", 'u', Key('u')), ("Copy name", 'y', Key('y'))]),
                    None => {}
                }
                v.push(("Open in web console", 'o', Act(Action::WebConsole)));
                v.push(("Refresh", 'r', Key('r')));
            }
            (Focus::Editor, TabKind::Query(_)) => v.extend([
                ("Run", 'r', Act(Action::Run)),
                ("Format SQL", 'f', Act(Action::Format)),
                ("Save query…", 's', Act(Action::Save)),
                ("Search history…", 'h', Act(Action::History)),
                ("Expand *", 'e', Act(Action::ExpandStar)),
                ("Peek at table", 'k', Act(Action::Peek)),
                ("Open table", 'd', Act(Action::OpenTableAtCursor)),
                ("Compare with another query…", 'c', Act(Action::Versus)),
                ("Pin to dashboard…", 'p', Act(Action::PinToDashboard)),
                ("Ask AI to write SQL", 'a', Act(Action::Ask)),
                ("Explain with AI", 'x', Act(Action::Explain)),
                ("Copy query", 'y', Act(Action::CopySql)),
                ("Open in web console", 'o', Act(Action::WebConsole)),
            ]),
            (_, TabKind::Jobs(j)) => {
                want = Some(Hit::Job(j.sel));
                v.extend([("Open query in a new tab", 'l', MenuDo::Key('\n')), ("Copy query", 'y', Key('y')), ("Copy job ID", 'i', Key('i'))]);
                v.push(("Open in web console", 'o', Act(Action::WebConsole)));
                if j.current().is_some_and(|j| j.running()) {
                    v.push(("Cancel job", 'x', Key('x')));
                }
            }
            _ => {
                if self.browsed().is_some() {
                    v.extend([("Open table", 'l', MenuDo::Key('\n')), ("Open in web console", 'o', Act(Action::WebConsole))]);
                }
                if let TabKind::Dashboard(d) = &self.tabs[self.active].kind
                    && d.zoomed.is_none()
                {
                    let sel_sql = d.def.widgets.get(d.sel).map(|w| w.sql.clone()).filter(|s| !s.trim().is_empty());
                    let sel_err = d.widgets.get(d.sel).and_then(|w| w.error.clone());
                    v.extend([
                        ("Zoom / inspect widget", 'l', MenuDo::Key('\n')),
                        ("Edit in Widget Studio…", 'e', Key('e')),
                        ("Refresh this widget", 'R', Key('R')),
                        ("Refresh all widgets", 'r', Key('r')),
                        ("Cycle view (Tile/Chart/Table)", 'v', Key('v')),
                        ("Toggle Half / Full width", 'w', Key('w')),
                        ("Add widget…", '+', Key('+')),
                        ("Add widgets with AI…", 'a', Key('a')),
                        ("Move widget left", 'H', Key('H')),
                        ("Move widget right", 'L', Key('L')),
                        ("Copy Markdown snapshot", 'M', Act(Action::DashCopyMarkdown)),
                        ("Filters…", 'f', Key('f')),
                    ]);
                    if let Some(sql) = sel_sql {
                        v.push(("Copy widget SQL", 'y', MenuDo::CopyStr(sql)));
                    }
                    if let Some(err) = sel_err {
                        v.push(("Copy widget error", 'E', MenuDo::CopyStr(err)));
                    }
                    v.push(("Remove widget", 'd', Key('d')));
                } else if self.grid().is_some_and(|g| g.top().chart.is_some()) {
                    let row = self.grid().map_or(0, |g| g.top().row);
                    want = Some(Hit::Point(row));
                    v.extend([
                        ("Rows behind this point", 'l', MenuDo::Key('\n')),
                        ("Next measure", 'm', Key('m')),
                        ("Sum, average, lowest, highest", 'a', Key('a')),
                        ("Along another column", 'x', Key('x')),
                        ("Split by a column", 's', Key('s')),
                        ("Line or bars", 't', Key('t')),
                        ("Show the numbers", 'v', Key('v')),
                        ("Copy value", 'y', Key('y')),
                        ("Export…", 'e', Key('e')),
                        ("Back", 'q', Key('q')),
                    ]);
                } else if let Some(g) = self.grid() {
                    let s = g.top();
                    want = Some(Hit::GridCell(s.row, s.col));
                    v.extend([
                        ("Keep only this value", '=', Key('=')),
                        ("Exclude this value", '-', Key('-')),
                        ("Filter values (checkboxes)…", 'I', Act(Action::FacetFilter)),
                        ("Filter column…", 'f', Key('f')),
                        ("Sort ascending", 's', Key('s')),
                        ("Sort descending", 'S', Key('S')),
                        ("Draw a chart", 't', Key('t')),
                        ("Count values (frequency)", 'F', Key('F')),
                        ("Group by pinned / column", 'A', Key('A')),
                        ("Describe all columns", 'D', Act(Action::Describe)),
                        ("Column profile panel", 'i', Act(Action::Profile)),
                        ("Compare with last result", 'C', Act(Action::Compare)),
                        ("Pin column", 'P', Key('P')),
                        ("Hide column", 'x', Key('x')),
                        ("View row vertically", 'v', Key('v')),
                        ("Copy cell", 'y', Key('y')),
                        ("Copy rows as… (Markdown/IN/CSV/JSON)", 'Y', Act(Action::CopyAs)),
                        ("Export CSV / Parquet / JSON…", 'e', Key('e')),
                        ("Save to BigQuery table…", 'W', Act(Action::SaveTable)),
                        ("Pin to dashboard…", 'p', Act(Action::PinToDashboard)),
                    ]);
                } else {
                    if let TabKind::Query(q) = &self.tabs[self.active].kind
                        && let RunState::Failed(err) = &q.state
                    {
                        if self.cfg.ai.enabled {
                            v.push(("Fix error with AI", 'F', Act(Action::Fix)));
                        }
                        v.push(("Copy error message", 'y', MenuDo::CopyStr(err.clone())));
                    }
                    v.push(("Open in web console", 'o', Act(Action::WebConsole)));
                }
            }
        }
        let (x, y) = at.unwrap_or_else(|| {
            let near = self.pointer.hits.iter().find(|h| Some(&h.1) == want.as_ref()).map(|h| (h.0.x + h.0.width.min(12), h.0.y + 1));
            near.unwrap_or((self.layout.area.width / 3, self.layout.area.height / 3))
        });
        let items = v.into_iter().map(|(label, key, what)| MenuItem { label: label.into(), key, what }).collect();
        self.overlay = Some(Overlay::Menu { x, y, items, sel: 0 });
    }

    /// Every filter of the grid in full; choosing one removes it.
    pub(super) fn filter_menu(&mut self, at: Option<(u16, u16)>) {
        let (x, y) = at.unwrap_or((self.layout.area.width / 3, self.layout.area.height / 3));
        let Some(g) = self.grid() else { return };
        let s = g.top();
        let items: Vec<MenuItem> = (0..s.filters.len().min(35)).map(|i| MenuItem { label: format!("× {}", s.filter_label(i, 200)), key: char::from_digit(i as u32 + 1, 36).unwrap_or(' '), what: MenuDo::Drop(i) }).collect();
        if items.is_empty() {
            return self.toast(Tone::Info, "No filters to remove");
        }
        self.overlay = Some(Overlay::Menu { x, y, items, sel: 0 });
    }

    /// Context menu for a tab in the top tab bar.
    fn open_tab_menu(&mut self, i: usize, at: (u16, u16)) {
        let mut items = vec![
            MenuItem { label: "Rename tab…".into(), key: 'r', what: MenuDo::Act(Action::RenameTab) },
        ];
        if matches!(self.tabs.get(i).map(|t| &t.kind), Some(TabKind::Query(_))) {
            items.push(MenuItem { label: "Duplicate tab".into(), key: 'd', what: MenuDo::DuplicateTab(i) });
        }
        items.push(MenuItem { label: "Close tab".into(), key: 'c', what: MenuDo::CloseTab(i) });
        if self.tabs.len() > 1 {
            items.push(MenuItem { label: "Close other tabs".into(), key: 'o', what: MenuDo::CloseOtherTabs(i) });
        }
        self.overlay = Some(Overlay::Menu { x: at.0, y: at.1, items, sel: 0 });
    }

    pub(super) fn menu_do(&mut self, d: MenuDo) {
        match d {
            MenuDo::Act(a) => self.act(a),
            MenuDo::Drop(i) => self.drop_filter(i),
            MenuDo::Key('\n') => self.pane_key(KeyEvent::from(K::Enter)),
            MenuDo::Key(c) => self.pane_key(KeyEvent::from(K::Char(c))),
            MenuDo::CopyStr(s) => {
                crate::util::copy(&s);
                self.toast(Tone::Good, format!("Copied {}", crate::util::one_line(&s, 48)));
            }
            MenuDo::DuplicateTab(i) => {
                if let Some(t) = self.tabs.get(i)
                    && let TabKind::Query(q) = &t.kind
                {
                    let sql = q.ed.text().to_string();
                    let title = format!("{} copy", t.title);
                    self.new_query(&sql, Some(title));
                }
            }
            MenuDo::CloseTab(i) => {
                if i < self.tabs.len() {
                    self.switch(i);
                    self.close_tab();
                }
            }
            MenuDo::CloseOtherTabs(keep) => {
                if keep < self.tabs.len() {
                    let keep_id = self.tabs[keep].id;
                    self.tabs.retain(|t| t.id == keep_id);
                    self.active = 0;
                    self.queue_save();
                }
            }
        }
    }
}
