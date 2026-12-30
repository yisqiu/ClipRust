use super::{
    preview::FullPreview,
    settings::{Decision, Draft},
};
use crate::runtime::{RunningConfig, SharedConfig};
use crate::tray::{Action as TrayAction, Tray};
use crate::{
    config::{Config, Language, Store, Window},
    db::{CleanupWorker, Database, Filter, RowLite},
    history::{Change, Feed, Page},
    hotkey::{Action as HotkeyAction, Hotkeys, Invocation, Shortcut},
    monitor::Monitor,
    paste,
    search::{Query, Search},
    system_settings,
    theme::{self, ACCENT, Palette, icons},
};
use eframe::egui::{
    self, Align, Align2, Button, CentralPanel, Context, FontId, Frame, Id, Key, Label, Layout,
    Modifiers, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, TopBottomPanel, Ui,
    ViewportCommand, pos2, vec2,
};
use std::{
    collections::HashMap,
    ops::Range,
    sync::mpsc::Receiver,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ROW: f32 = 31.0;
const DEBOUNCE: Duration = Duration::from_millis(150);
const SEARCH: &str = "cliprust-search";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Command {
    Search,
    Previous,
    Next,
    Enter,
    Hide,
    Delete,
    Favorite,
    Pin,
}
#[derive(Clone, Copy)]
enum RowAction {
    Copy,
    Preview,
    Insert,
    Enter,
    Favorite,
    Pin,
    Delete,
}

pub struct MainView {
    running: SharedConfig,
    config: Config,
    current_window: Window,

    cleanup: Option<CleanupWorker>,
    cleanup_on_first_frame: bool,
    hotkeys: Option<Hotkeys>,
    shortcut: Option<Shortcut>,
    plain_shortcut: Option<Shortcut>,
    settings: Option<Draft>,
    tray: Option<Tray>,
    was_focused: bool,
    frame_installed: bool,
    db: Database,
    recent: Page,
    alternative: Option<Page>,
    total: usize,
    feed: Feed,
    changes: Receiver<Change>,
    query_generation: u64,
    native_visible: bool,
    search: Option<Search>,
    search_ctx: Context,
    search_generation: u64,
    search_pending: bool,
    revision: u64,
    displayed: (String, Filter),
    perf_trace: bool,
    filter: Filter,
    search_visible: bool,
    query: String,
    effective_query: String,
    debounce: Option<Instant>,
    selected: Option<i64>,
    visible: Range<usize>,
    scroll_next: Option<f32>,
    hover_text: Option<(i64, String)>,
    full_preview: Option<FullPreview>,
    target: Option<paste::Target>,
    relative: RelativeTimes,
    trace_frames: bool,
    paste_warning: Option<paste::PasteWarning>,
    status: Option<String>,
}

impl MainView {
    pub fn new(
        store: Store,
        config: Config,
        db: Database,
        target: Option<paste::Target>,
    ) -> crate::config::Result<Self> {
        let current_window = config.window;
        let recent = Page::load(&db, "", Filter::All)?;
        let total = db.count()?;
        let selected = recent.rows().first().map(|row| row.id);
        let (feed, changes) = Feed::channel();
        tracing::info!(
            total,
            cached = recent.rows().len(),
            capacity = recent.capacity(),
            "history cache initialized"
        );
        Ok(Self {
            running: RunningConfig::new(store, config.clone(), feed.clone()),
            config,
            current_window,
            cleanup: None,
            cleanup_on_first_frame: true,
            hotkeys: None,
            shortcut: None,
            plain_shortcut: None,
            settings: None,
            tray: None,
            was_focused: false,
            frame_installed: false,
            db,
            recent,
            alternative: None,
            total,
            feed,
            changes,
            query_generation: 0,
            native_visible: false,
            search: None,
            search_ctx: Context::default(),
            search_generation: 0,
            search_pending: false,
            revision: 0,
            displayed: (String::new(), Filter::All),
            perf_trace: std::env::var_os("CLIPRUST_PERF_TRACE").is_some_and(|v| v == "1"),
            filter: Filter::All,
            search_visible: false,
            query: String::new(),
            effective_query: String::new(),
            debounce: None,
            selected,
            visible: 0..0,
            scroll_next: None,
            hover_text: None,
            full_preview: None,
            target,
            relative: RelativeTimes::default(),
            trace_frames: std::env::var_os("CLIPRUST_PERF_FRAMES").is_some_and(|v| v == "1"),
            paste_warning: target.and_then(paste::Target::warning),
            status: None,
        })
    }

    pub fn attach_system(&mut self, ctx: &Context) -> crate::config::Result<()> {
        self.search_ctx = ctx.clone();
        self.restart_monitor(ctx)?;
        crate::instance::set_dismiss_outside(self.config.hide_on_blur);
        let hotkeys = Hotkeys::start(ctx.clone())?;
        let requested = Shortcut::parse(&self.config.hotkey);
        match hotkeys.configure(HotkeyAction::Show, requested) {
            Ok(()) => self.shortcut = requested,
            Err(error) => {
                tracing::warn!(%error, "startup hotkey unavailable");
                self.status = Some(
                    self.tr(
                        "唤出快捷键被占用，请在设置中更换",
                        "Show shortcut unavailable; change it in Settings",
                    )
                    .into(),
                );
            }
        }
        let plain = Shortcut::parse(&self.config.plain_paste_hotkey);
        match hotkeys.configure(HotkeyAction::PlainPaste, plain) {
            Ok(()) => self.plain_shortcut = plain,
            Err(error) => {
                tracing::warn!(%error, "startup plain-paste shortcut unavailable");
                self.status = Some(
                    self.tr(
                        "纯文本粘贴快捷键被占用，请在设置中更换",
                        "Plain-text paste shortcut unavailable; change it in Settings",
                    )
                    .into(),
                );
            }
        }
        self.hotkeys = Some(hotkeys);
        self.tray = Some(Tray::start(
            &self.config,
            ctx.clone(),
            self.running.clone(),
        )?);
        Ok(())
    }

    fn tray_actions(&mut self, ctx: &Context) {
        let actions = self.tray.as_ref().map(Tray::actions).unwrap_or_default();
        for action in actions {
            match action {
                TrayAction::Show(target) => {
                    self.target = target;
                    self.show_passive(ctx);
                }
                TrayAction::Settings => {
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    self.open_settings();
                }
                TrayAction::MonitorChanged(listening) => {
                    self.config.listen_enabled = listening;
                    if let Some(draft) = &mut self.settings {
                        draft.config.listen_enabled = listening;
                    }
                }
                TrayAction::Quit => ctx.send_viewport_cmd(ViewportCommand::Close),
            }
        }
    }

    fn show_passive(&mut self, ctx: &Context) {
        self.paste_warning = self.target.and_then(paste::Target::warning);
        // A fast re-open can arrive before egui observes the hidden frame.
        self.reset_history_filter();
        self.clear_previews();
        self.select_after_search(true);
        // Win32 shows the HWND immediately; keep winit's visibility state in sync.
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
    }

    fn handle_blur(&mut self, ctx: &Context) {
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(false);
        if self.was_focused
            && !focused
            && self.config.hide_on_blur
            && !crate::instance::is_pinned()
            && self.settings.is_none()
        {
            crate::diagnostics::event("window_hidden_focus_lost");
            self.finish_history_session();
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
        self.was_focused = focused;
    }

    fn open_settings(&mut self) {
        crate::instance::activate_for_input();
        self.settings = Some(Draft::new(self.config.clone()));
    }

    fn settings_view(&mut self, ctx: &Context) {
        let Some(draft) = self.settings.as_mut() else {
            return;
        };
        match draft.render(ctx, self.config.language) {
            Some(Decision::Close) => self.settings = None,
            Some(Decision::Reset) => {
                let mut defaults = self
                    .running
                    .lock()
                    .expect("config mutex poisoned")
                    .store
                    .defaults();
                defaults.window = self.current_window;
                self.settings = Some(Draft::new(defaults));
            }
            Some(Decision::Save) => {
                if let Some(next) = draft.validated() {
                    match self.apply_config(ctx, next) {
                        Ok(()) => self.settings = None,
                        Err(error) => {
                            if let Some(draft) = self.settings.as_mut() {
                                draft.error = Some(error);
                            }
                        }
                    }
                }
            }
            None => {}
        }
    }

    fn apply_config(&mut self, ctx: &Context, mut next: Config) -> Result<(), String> {
        let old = self.config.clone();
        let storage_changed = old.storage_dir != next.storage_dir;
        next.window = self.current_window;
        let previous_shortcuts = [self.shortcut, self.plain_shortcut];
        for (action, registered, binding) in [
            (HotkeyAction::Show, self.shortcut, &next.hotkey),
            (
                HotkeyAction::PlainPaste,
                self.plain_shortcut,
                &next.plain_paste_hotkey,
            ),
        ] {
            let requested = Shortcut::parse(binding);
            if registered != requested
                && let Err(error) = self.set_shortcut(action, requested)
            {
                self.restore_shortcuts(previous_shortcuts);
                return Err(format!(
                    "{}: {binding}: {error}",
                    self.tr(
                        "快捷键不可用，请选择其他组合",
                        "Shortcut unavailable. Choose a different combination"
                    )
                ));
            }
        }
        let autostart_changed = old.autostart != next.autostart;
        if autostart_changed && let Err(error) = system_settings::set_autostart(next.autostart) {
            self.restore_shortcuts(previous_shortcuts);
            return Err(format!(
                "{}: {error}",
                self.tr("开机自启更新失败", "Unable to update launch at sign-in")
            ));
        }
        // Drain pending writes before copying a database to another directory.
        let shared = self.running.clone();
        let mut running = shared.lock().expect("config mutex poisoned");
        let restart_monitor = storage_changed
            || old.listen_enabled != next.listen_enabled
            || old.ignore_blank != next.ignore_blank
            || old.max_text_kb != next.max_text_kb
            || next.listen_enabled != running.monitor.is_some();
        let restart_cleanup = storage_changed
            || self.cleanup.is_none()
            || old.retention_days != next.retention_days
            || old.max_items != next.max_items;
        if storage_changed {
            running.monitor = None;
            self.cleanup = None;
        }
        let prepared = running.store.save_prepared(next.clone(), |directory| {
            if !storage_changed {
                return Ok(None);
            }
            let db = Database::open(directory)?;
            let recent = Page::load(&db, "", Filter::All)?;
            let total = db.count()?;
            Ok(Some((db, recent, total)))
        });
        let prepared = match prepared {
            Ok(value) => value,
            Err(error) => {
                drop(running);
                self.restore_shortcuts(previous_shortcuts);
                if autostart_changed
                    && let Err(rollback) = system_settings::set_autostart(old.autostart)
                {
                    tracing::error!(%rollback,"could not restore autostart");
                }
                if storage_changed && let Err(restart) = self.restart_services(ctx, true, true) {
                    tracing::error!(%restart,"could not restart previous services");
                }
                return Err(format!(
                    "{}: {error}",
                    self.tr("设置未保存", "Settings were not saved")
                ));
            }
        };
        if restart_monitor {
            running.monitor = None;
        }
        running.config = next.clone();
        drop(running);
        self.config = next;
        crate::instance::set_dismiss_outside(self.config.hide_on_blur);
        if old.show_title_bar != self.config.show_title_bar {
            super::window_frame::set_title_bar(self.config.show_title_bar);
            ctx.send_viewport_cmd(ViewportCommand::Decorations(self.config.show_title_bar));
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        }
        if let Some(tray) = &self.tray {
            tray.sync(&self.config);
        }
        theme::apply(ctx, self.config.theme);
        if let Some((db, recent, total)) = prepared {
            self.clear_previews();
            self.search = None;
            self.db = db;
            while self.changes.try_recv().is_ok() {}
            self.alternative = None;
            self.recent = recent;
            self.total = total;
            self.refresh(true);
        }
        self.restart_services(ctx, restart_monitor, restart_cleanup)
            .map_err(|error| {
                format!(
                    "{}: {error}",
                    self.tr(
                        "设置已保存，部分服务启动失败",
                        "Saved, but a background service could not start"
                    )
                )
            })?;
        self.status = Some(self.tr("设置已保存", "Settings saved").into());
        Ok(())
    }

    fn restart_services(
        &mut self,
        ctx: &Context,
        monitor: bool,
        cleanup: bool,
    ) -> crate::config::Result<()> {
        let listener = if monitor {
            self.restart_monitor(ctx)
        } else {
            Ok(())
        };
        if cleanup {
            self.cleanup = None;
            self.start_cleanup(ctx)?;
            self.cleanup_on_first_frame = false;
        }
        listener
    }

    fn start_cleanup(&mut self, ctx: &Context) -> std::io::Result<()> {
        self.cleanup = Some(CleanupWorker::start(
            self.config.storage_dir.clone(),
            self.config.retention_days,
            self.config.max_items,
            self.feed.clone(),
            ctx.clone(),
        )?);
        Ok(())
    }

    fn restart_monitor(&mut self, ctx: &Context) -> crate::config::Result<()> {
        let monitor = Monitor::start(&self.config, ctx.clone(), self.feed.clone())?;
        self.running.lock().expect("config mutex poisoned").monitor = monitor;
        Ok(())
    }

    fn set_shortcut(
        &mut self,
        action: HotkeyAction,
        next: Option<Shortcut>,
    ) -> std::io::Result<()> {
        let keys = self
            .hotkeys
            .as_ref()
            .ok_or_else(|| std::io::Error::other("Shortcut service unavailable"))?;
        keys.configure(action, next)?;
        match action {
            HotkeyAction::Show => self.shortcut = next,
            HotkeyAction::PlainPaste => self.plain_shortcut = next,
        }
        Ok(())
    }

    fn restore_shortcuts(&mut self, previous: [Option<Shortcut>; 2]) {
        for (action, current, old) in [
            (HotkeyAction::Show, self.shortcut, previous[0]),
            (HotkeyAction::PlainPaste, self.plain_shortcut, previous[1]),
        ] {
            if current != old
                && let Err(error) = self.set_shortcut(action, old)
            {
                tracing::error!(%error, "could not restore global shortcut");
            }
        }
    }

    fn tr<'a>(&self, zh: &'a str, en: &'a str) -> &'a str {
        tr(self.config.language, zh, en)
    }

    fn rows(&self) -> &[RowLite] {
        self.alternative.as_ref().unwrap_or(&self.recent).rows()
    }

    fn refresh(&mut self, reset: bool) {
        self.search_generation = self.search_generation.wrapping_add(1);
        self.search_pending = false;
        if self.effective_query.is_empty() && self.filter == Filter::All {
            self.alternative = None;
            self.displayed = (String::new(), Filter::All);
            self.query_generation = self.feed.watch("");
            self.select_after_search(reset);
        } else {
            self.request_search(None, reset);
        }
    }

    fn select_after_search(&mut self, reset: bool) {
        if reset {
            self.selected = self.rows().first().map(|row| row.id);
            self.scroll_next = Some(0.0);
        } else {
            self.ensure_selection(0);
        }
    }

    fn search_error(&mut self, error: impl std::fmt::Display) {
        tracing::error!(%error, "history query failed");
        self.status = Some(self.tr("读取历史失败", "Unable to load history").into());
    }

    fn request_search(&mut self, after: Option<crate::db::Cursor>, reset: bool) {
        if self.search.is_none() {
            match Search::start(self.search_ctx.clone()) {
                Ok(worker) => self.search = Some(worker),
                Err(error) => {
                    self.search_error(error);
                    return;
                }
            }
        }
        self.search_pending = self.search.as_ref().unwrap().submit(Query {
            generation: self.search_generation,
            revision: self.revision,
            directory: self.config.storage_dir.clone(),
            text: self.effective_query.clone(),
            filter: self.filter,
            after,
            reset,
            submitted: Instant::now(),
        });
        if !self.search_pending {
            self.search_error("search worker stopped");
        }
    }

    fn receive_search(&mut self) {
        while let Some(reply) = self
            .search
            .as_ref()
            .and_then(|worker| worker.replies.try_recv().ok())
        {
            let query = reply.query;
            if query.generation != self.search_generation {
                continue;
            }
            self.search_pending = false;
            if query.revision != self.revision {
                let after = if query.after.is_some() {
                    let Some(cursor) = self.alternative.as_ref().and_then(Page::next_cursor) else {
                        continue;
                    };
                    Some(cursor)
                } else {
                    None
                };
                self.request_search(after, query.reset);
                continue;
            }
            match reply.rows {
                Ok(rows) => {
                    if self.perf_trace {
                        tracing::info!(
                            elapsed_ms = query.submitted.elapsed().as_secs_f64() * 1000.0,
                            found = rows.len(),
                            continuation = query.after.is_some(),
                            "background search applied"
                        );
                    }
                    if query.after.is_some() {
                        if let Some(page) = &mut self.alternative {
                            page.append(rows);
                        }
                    } else {
                        self.alternative = Some(Page::from_batch(rows));
                        self.query_generation = self.feed.watch(&query.text);
                        self.displayed = (query.text, query.filter);
                        self.select_after_search(query.reset);
                    }
                }
                Err(error) => self.search_error(error),
            }
        }
    }

    fn ensure_selection(&mut self, old_index: usize) {
        if self.selected_index().is_none() {
            self.selected = self
                .rows()
                .get(old_index.min(self.rows().len().saturating_sub(1)))
                .map(|row| row.id);
        }
    }

    fn next_page(&mut self) {
        if self.search_pending || self.debounce.is_some() {
            return;
        }
        if let Some(page) = &self.alternative {
            if self.displayed.0 == self.effective_query
                && self.displayed.1 == self.filter
                && let Some(cursor) = page.next_cursor()
            {
                self.request_search(Some(cursor), false);
            }
        } else if self.effective_query.is_empty()
            && self.filter == Filter::All
            && let Err(error) = self.recent.more(&self.db, "", Filter::All)
        {
            self.search_error(error);
        }
    }

    fn clear_previews(&mut self) {
        self.full_preview = None;
        self.hover_text = None;
    }

    fn finish_history_session(&mut self) {
        self.clear_previews();
        self.reset_history_filter();
        if let Some(search) = &self.search {
            search.release_reader();
        }
        let before = self.recent.capacity();
        self.recent.shrink_to_head();
        self.select_after_search(true);
        if self.recent.capacity() < before {
            tracing::info!(
                before,
                after = self.recent.capacity(),
                cached = self.recent.rows().len(),
                "history cache trimmed"
            );
        }
    }

    fn upsert_cache(&mut self, row: RowLite, new_match: bool) {
        if self.alternative.is_none() {
            self.recent.upsert(row);
            return;
        }
        self.recent.upsert(row.clone());
        if let Some(page) = self.alternative.as_mut() {
            let fits_filter = match self.displayed.1 {
                Filter::All => true,
                Filter::Favorites => row.favorite(),
                Filter::Pinned => row.pinned(),
            };
            let fits_query = self.displayed.0.is_empty()
                || new_match
                || page.rows().iter().any(|old| old.id == row.id);
            if fits_filter && fits_query {
                page.upsert(row);
            } else {
                page.remove(row.id);
            }
        }
    }

    fn receive_changes(&mut self) {
        let Ok(mut change) = self.changes.try_recv() else {
            return;
        };
        let selects_before = self.db.select_count();
        let old_index = self.selected_index().unwrap_or_default();
        let mut captures = 0;
        let mut removed = 0;
        loop {
            match change {
                Change::Captured {
                    value,
                    matching_query,
                } => {
                    self.total = self.total.saturating_add(usize::from(value.inserted));
                    self.upsert_cache(value.row, matching_query == Some(self.query_generation));
                    captures += 1;
                }
                Change::Removed(ids) => {
                    self.total = self.total.saturating_sub(ids.len());
                    self.recent.prune(&ids);
                    if let Some(page) = &mut self.alternative {
                        page.prune(&ids);
                    }
                    removed += ids.len();
                }
            }
            match self.changes.try_recv() {
                Ok(next) => change = next,
                Err(_) => break,
            }
        }
        if captures > 0 || removed > 0 {
            self.revision = self.revision.wrapping_add(1);
            tracing::debug!(
                captures,
                removed,
                total = self.total,
                cached = self.recent.rows().len(),
                "history writes applied without queries"
            );
            if self.perf_trace {
                tracing::info!(
                    captures,
                    removed,
                    total = self.total,
                    cached = self.recent.rows().len(),
                    select_delta = self.db.select_count() - selects_before,
                    "history event sample"
                );
            }
            self.ensure_selection(old_index);
        }
    }
    fn selected_index(&self) -> Option<usize> {
        let id = self.selected?;
        self.rows().iter().position(|row| row.id == id)
    }

    fn move_selection(&mut self, down: bool) {
        if self.rows().is_empty() {
            return;
        }
        let selected = self.selected_index();
        if down && selected == self.rows().len().checked_sub(1) {
            self.next_page();
        }
        let next = match selected {
            Some(i) if down => (i + 1).min(self.rows().len() - 1),
            Some(i) => i.saturating_sub(1),
            None => 0,
        };
        self.selected = Some(self.rows()[next].id);
        if !self.visible.contains(&next) {
            let first = if next >= self.visible.end {
                next.saturating_sub(self.visible.len().saturating_sub(2))
            } else {
                next
            };
            self.scroll_next = Some(first as f32 * ROW);
        }
    }

    fn execute(&mut self, id: i64, action: RowAction) {
        let feed = self.feed.clone();
        let _order = feed.write_order();
        self.receive_changes();
        let Some(mut row) = self.rows().iter().find(|row| row.id == id).cloned() else {
            return;
        };
        let old_index = self.selected_index().unwrap_or_default();
        self.status = None;
        let result = (|| -> crate::config::Result<()> {
            match action {
                RowAction::Favorite => {
                    let value = !row.favorite();
                    self.db.set_favorite(id, value)?;
                    row.set_favorite(value);
                    self.upsert_cache(row, true);
                }
                RowAction::Pin => {
                    let value = !row.pinned();
                    self.db.set_pinned(id, value)?;
                    row.set_pinned(value);
                    self.upsert_cache(row, true);
                }
                RowAction::Delete => {
                    if self.db.delete(id)? {
                        self.total = self.total.saturating_sub(1);
                    }
                    self.recent.remove(id);
                    if let Some(page) = &mut self.alternative {
                        page.remove(id);
                    }
                }
                RowAction::Preview => {
                    self.full_preview = self.db.content(id)?.map(FullPreview::new)
                }
                RowAction::Copy | RowAction::Insert | RowAction::Enter => {
                    if let Some(stamp) = self.reuse(id, action)? {
                        row.last_used_at = stamp;
                        self.upsert_cache(row, true);
                    }
                }
            }
            Ok(())
        })();
        if !matches!(action, RowAction::Preview) {
            self.revision = self.revision.wrapping_add(1);
        }
        if let Err(error) = result {
            tracing::error!(%error, "history action failed");
            self.status = Some(
                self.tr("操作失败，请重试", "Action failed. Try again.")
                    .into(),
            );
        }
        self.ensure_selection(old_index);
    }

    fn reuse(&mut self, id: i64, action: RowAction) -> crate::config::Result<Option<i64>> {
        let trigger = match action {
            RowAction::Insert => "click",
            RowAction::Enter => "enter",
            _ => "copy",
        };
        crate::diagnostics::event(&format!("history_paste trigger={trigger} result=request"));
        let Some(text) = self
            .db
            .content(id)
            .inspect_err(|_| crate::diagnostics::event("history_paste result=read_error"))?
        else {
            crate::diagnostics::event("history_paste result=missing");
            return Ok(None);
        };
        let write = paste::copy(&text)
            .inspect_err(|_| crate::diagnostics::event("history_paste result=copy_error"))?;
        drop(text);
        let stamp = self
            .db
            .touch(id)
            .inspect_err(|_| crate::diagnostics::event("history_paste result=touch_error"))?;
        if !matches!(action, RowAction::Copy) && self.config.auto_paste {
            let pinned = crate::instance::is_pinned();
            let target = if pinned {
                paste::previous_window().or(self.target)
            } else {
                self.target
            };
            let queued =
                paste::HistoryJob::begin(target, pinned, write, trigger).is_some_and(|job| {
                    let ok = self.hotkeys.as_ref().is_some_and(|h| h.submit(job));
                    if !ok {
                        crate::diagnostics::event("history_paste result=worker_unavailable");
                        if !pinned {
                            crate::instance::reveal_own_window();
                        }
                    }
                    ok
                });
            if !queued {
                self.status = Some(
                    self.tr(
                        "自动粘贴已取消，请确认目标后重试",
                        "Paste cancelled. Check the target and try again.",
                    )
                    .into(),
                );
            } else if !pinned {
                self.finish_history_session();
            }
        } else {
            crate::diagnostics::event(&format!("history_paste trigger={trigger} result=copy_only"));
            self.status = Some(self.tr("已复制", "Copied").into());
        }
        Ok(Some(stamp))
    }
    fn open_search(&mut self, ctx: &Context) {
        self.search_visible = true;
        crate::hotkey::arm_search(false);
        ctx.memory_mut(|mem| mem.request_focus(Id::new(SEARCH)));
    }

    fn reset_history_filter(&mut self) {
        if self.filter != Filter::All || self.search_visible {
            self.filter = Filter::All;
            self.close_search();
        }
    }

    fn close_search(&mut self) {
        self.search_visible = false;
        self.debounce = None;
        self.query.clear();
        self.effective_query.clear();
        self.refresh(true);
    }

    fn rows_current(&self) -> bool {
        self.debounce.is_none()
            && self.displayed.0 == self.effective_query
            && self.displayed.1 == self.filter
    }

    fn commands(&mut self, ctx: &Context) {
        let editing = self.search_visible && ctx.memory(|mem| mem.has_focus(Id::new(SEARCH)));
        let editing_this_frame = editing
            && ctx.input(|input| {
                input.events.iter().any(|event| match event {
                    egui::Event::Text(text)
                    | egui::Event::Paste(text)
                    | egui::Event::Ime(egui::ImeEvent::Commit(text)) => !text.is_empty(),
                    egui::Event::Cut
                    | egui::Event::Key {
                        key: Key::Backspace | Key::Delete,
                        pressed: true,
                        ..
                    } => true,
                    _ => false,
                })
            });
        for command in keys_with_search_focus(ctx, editing) {
            match command {
                Command::Search => {
                    crate::instance::activate_for_input();
                    self.open_search(ctx);
                }
                Command::Previous => self.move_selection(false),
                Command::Next => self.move_selection(true),
                Command::Hide => {
                    crate::diagnostics::event("window_hidden_escape");
                    self.close_history(ctx);
                }
                command => {
                    if !editing_this_frame
                        && self.rows_current()
                        && let Some(id) = self.selected
                    {
                        self.execute(
                            id,
                            match command {
                                Command::Enter => RowAction::Enter,
                                Command::Delete => RowAction::Delete,
                                Command::Favorite => RowAction::Favorite,
                                Command::Pin => RowAction::Pin,
                                _ => unreachable!(),
                            },
                        );
                    }
                }
            }
        }
    }

    fn close_history(&mut self, ctx: &Context) {
        crate::hotkey::arm_search(false);
        self.finish_history_session();
        crate::instance::set_pinned(false);
        crate::instance::hide_own_window();
        self.settings = None;
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
    }
    fn render(&mut self, ctx: &Context) {
        let p = Palette::new(self.config.theme);
        let mut focus_keyword = false;
        let toolbar = TopBottomPanel::top("history-toolbar")
            .frame(
                Frame::new()
                    .fill(p.chrome)
                    .inner_margin(egui::Margin::symmetric(11, 5))
                    .stroke(Stroke::new(1.0_f32, p.border)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for (filter, label) in [
                        (Filter::All, self.tr("全部", "All")),
                        (Filter::Favorites, self.tr("收藏", "Favorites")),
                        (Filter::Pinned, self.tr("置顶", "Pinned")),
                    ] {
                        if ui
                            .add(
                                Button::selectable(
                                    self.filter == filter,
                                    RichText::new(label).size(13.0),
                                )
                                .min_size(vec2(0.0, 26.0)),
                            )
                            .clicked()
                        {
                            self.filter = filter;
                            self.refresh(true);
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if toolbar_icon(
                            ui,
                            "\u{e711}",
                            self.tr("关闭窗口（继续监听）", "Close window (keep monitoring)"),
                            false,
                            true,
                        )
                        .clicked()
                        {
                            crate::diagnostics::event("window_hidden_close_button");
                            self.close_history(ctx);
                        }
                        let pinned = crate::instance::is_pinned();
                        if toolbar_icon(
                            ui,
                            "\u{e718}",
                            if pinned {
                                self.tr("取消固定窗口", "Unpin window")
                            } else {
                                self.tr("固定窗口，不随失焦收起", "Pin window; keep it open")
                            },
                            pinned,
                            true,
                        )
                        .clicked()
                        {
                            crate::instance::set_pinned(!pinned);
                            crate::diagnostics::event(if pinned {
                                "window_unpinned"
                            } else {
                                "window_pinned"
                            });
                        }
                        if toolbar_icon(ui, "\u{e713}", self.tr("设置", "Settings"), false, true)
                            .clicked()
                        {
                            self.open_settings();
                        }
                        let label = self.tr("搜索剪贴板", "Search clipboard");
                        let search_button =
                            toolbar_icon(ui, "\u{e721}", label, self.search_visible, true);
                        #[cfg(test)]
                        ctx.data_mut(|d| {
                            d.insert_temp(Id::new("btn-test"), search_button.rect.center())
                        });
                        if search_button.clicked() {
                            focus_keyword = true;
                            crate::instance::activate_for_input();
                            self.open_search(ctx);
                        }
                        let status = if !self.rows_current()
                            && (self.search_pending || self.debounce.is_some())
                        {
                            Some(self.tr("正在搜索…", "Searching…"))
                        } else {
                            self.status.as_deref()
                        };
                        if let Some(status) = status {
                            ui.add(
                                Label::new(RichText::new(status).size(12.0).color(p.muted))
                                    .truncate(),
                            );
                        }
                    });
                });
            });
        if ctx.input(|input| {
            input.pointer.secondary_clicked()
                && input
                    .pointer
                    .interact_pos()
                    .is_some_and(|pos| toolbar.response.rect.contains(pos))
        }) {
            super::window_frame::toggle_width(crate::instance::own_window());
        }
        if self.config.auto_paste
            && !crate::instance::is_pinned()
            && let Some(warning) = self.paste_warning
        {
            TopBottomPanel::bottom("paste-rights").show(ctx, |ui| {
                let message = match warning {
                    paste::PasteWarning::Elevated => self.tr(
                        "目标以管理员身份运行，建议复制后手动 Ctrl+V",
                        "Elevated target. Copy and press Ctrl+V manually.",
                    ),
                    paste::PasteWarning::AccessDenied => self.tr(
                        "目标权限受限，未上屏时请手动 Ctrl+V",
                        "Target access restricted. If needed, press Ctrl+V manually.",
                    ),
                };
                ui.colored_label(crate::theme::ACCENT, message);
                if ui
                    .small_button(self.tr("重启为管理员模式…", "Restart as administrator…"))
                    .on_hover_text(self.tr(
                        "仅本次运行，授权后请重新选择条目",
                        "This session only. Select the item again after approval.",
                    ))
                    .clicked()
                {
                    crate::admin::request();
                }
            });
        }
        if self.search_visible {
            TopBottomPanel::bottom("history-search")
                .frame(
                    Frame::new()
                        .fill(p.chrome)
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .stroke(Stroke::new(1.0_f32, p.border)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        let hint = self.tr("搜索剪贴板", "Search clipboard");
                        let response = ui.add_sized(
                            [(ui.available_width() - 34.0).max(1.0), 30.0],
                            TextEdit::singleline(&mut self.query)
                                .id(Id::new(SEARCH))
                                .hint_text(hint)
                                .font(FontId::proportional(14.0)),
                        );
                        // A toolbar click is an outside click to TextEdit. Restore focus after it processes the pointer.
                        if focus_keyword {
                            response.request_focus();
                            ctx.request_repaint();
                        }
                        if response.clicked() && crate::instance::is_passive() {
                            crate::instance::activate_for_input();
                            response.request_focus();
                        }
                        if response.changed() {
                            if self.perf_trace {
                                tracing::info!(
                                    input_bytes = self.query.len(),
                                    egui_dt_ms = ctx.input(|input| input.stable_dt) * 1000.0,
                                    pending = self.search_pending,
                                    "search input frame"
                                );
                            }
                            self.search_generation = self.search_generation.wrapping_add(1);
                            self.search_pending = false;
                            self.debounce = Some(Instant::now() + DEBOUNCE);
                        }
                        if toolbar_icon(
                            ui,
                            "\u{e894}",
                            self.tr("清空搜索", "Clear search"),
                            false,
                            !self.query.is_empty(),
                        )
                        .clicked()
                        {
                            self.query.clear();
                            self.effective_query.clear();
                            self.debounce = None;
                            self.refresh(true);
                            response.request_focus();
                        }
                    });
                });
        }
        CentralPanel::default()
            .frame(Frame::new().fill(p.surface).inner_margin(egui::Margin {
                left: 6,
                right: 6,
                top: 3,
                bottom: 4,
            }))
            .show(ctx, |ui| {
                if self.rows().is_empty() {
                    self.next_page();
                }
                if self.rows().is_empty() {
                    ui.centered_and_justified(|ui| {
                        let message = if !self.displayed.0.is_empty() {
                            self.tr("没有匹配的记录", "No matching clips")
                        } else if self.displayed.1 == Filter::Favorites {
                            self.tr("暂无收藏", "No favorites yet")
                        } else if self.displayed.1 == Filter::Pinned {
                            self.tr("暂无置顶记录", "No pinned clips")
                        } else if self.config.listen_enabled {
                            self.tr(
                                "复制文本后，记录会显示在这里",
                                "Copied text will appear here",
                            )
                        } else {
                            self.tr("剪贴板监听已暂停", "Clipboard monitoring is paused")
                        };
                        ui.label(RichText::new(message).color(p.muted));
                    });
                    return;
                }
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut area = ScrollArea::vertical()
                    .id_salt("history-rows")
                    .auto_shrink([false, false]);
                if let Some(offset) = self.scroll_next.take() {
                    area = area.vertical_scroll_offset(offset);
                }
                let mut action = None;
                let mut hovered = None;
                let gutter_extra = index_gutter_extra(self.total);
                let rows = self.alternative.as_ref().unwrap_or(&self.recent).rows();
                let list = area.show_rows(ui, ROW, rows.len(), |ui, range| {
                    self.visible = range.clone();
                    self.relative.begin(self.config.language);
                    // Keep adjacent rows warm without scanning every row for every label.
                    if self.relative.labels.len() > range.len().saturating_mul(2) {
                        self.relative.labels.clear();
                    }
                    for index in range {
                        let row = &rows[index];
                        let chosen = self.selected == Some(row.id);
                        let (hover, event) = render_row(
                            ui,
                            row,
                            index,
                            gutter_extra,
                            chosen,
                            &p,
                            (self.config.language, self.relative.label(row)),
                        );
                        if let Some(rect) = hover {
                            hovered = Some((row.id, rect));
                        }
                        if let Some(event) = event {
                            action = Some((row.id, event));
                        }
                    }
                });
                if let Some((id, rect)) = hovered
                    && action.is_none()
                    && self.full_preview.is_none()
                    && !egui::Popup::is_any_open(ctx)
                {
                    if self
                        .hover_text
                        .as_ref()
                        .is_none_or(|(cached, _)| *cached != id)
                    {
                        self.hover_text = self
                            .db
                            .hover_content(id)
                            .ok()
                            .flatten()
                            .map(|text| (id, hover_snippet(text)));
                    }
                    if let Some((_, text)) = &self.hover_text {
                        paint_hover_preview(ctx, rect, list.inner_rect, text, &p);
                    }
                } else {
                    self.hover_text = None;
                }
                if self.rows_current()
                    && let Some((id, action)) = action
                {
                    self.selected = Some(id);
                    self.execute(id, action);
                }
                if self.visible.end.saturating_add(10) >= self.rows().len() {
                    self.next_page();
                }
            });
        let stroke = Stroke::new(1.0_f32, p.border);
        let screen = ctx.content_rect();
        ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            Id::new("window-edge"),
        ))
        .rect_stroke(screen, 0.0, stroke, StrokeKind::Inside);
        self.render_full_preview(ctx);
    }

    fn render_full_preview(&mut self, ctx: &Context) {
        if let Some(preview) = &mut self.full_preview
            && !preview.render(ctx, self.config.language)
        {
            self.full_preview = None;
        }
    }
    fn remember_window(&mut self, ctx: &Context) {
        ctx.input(|input| {
            let window = input.viewport();
            if window.minimized == Some(true)
                || window.maximized == Some(true)
                || window.fullscreen == Some(true)
            {
                return;
            }
            if let Some(rect) = window
                .inner_rect
                .filter(|r| r.width() >= 320.0 && r.height() >= 300.0)
            {
                self.current_window.width = rect.width();
                self.current_window.height = rect.height();
            }
            if let Some(rect) = window
                .outer_rect
                .filter(|r| r.min.x > -32000.0 && r.min.y > -32000.0)
            {
                self.current_window.x = Some(rect.min.x);
                self.current_window.y = Some(rect.min.y);
            }
        });
    }
}

impl eframe::App for MainView {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        if !self.frame_installed {
            self.frame_installed = super::window_frame::install(self.config.show_title_bar);
        }
        self.remember_window(ctx);
        let previously_visible = self.native_visible;
        self.tray_actions(ctx);
        let mut opening_key = None;
        while let Some(invocation) = self.hotkeys.as_ref().and_then(Hotkeys::next_invocation) {
            match invocation {
                Invocation::Show(target) => {
                    // A focus-lost event from the preceding search/settings frame
                    // must not dismiss a newly summoned non-activating popup.
                    self.was_focused = false;
                    self.target = target;
                    self.show_passive(ctx);
                }
                Invocation::Search(key) => {
                    if self.settings.is_none()
                        && self.full_preview.is_none()
                        && crate::instance::activate_for_search(key.owner)
                    {
                        self.open_search(ctx);
                        opening_key = Some(key);
                    } else {
                        key.replay(false);
                    }
                }
                Invocation::Hide if !crate::instance::is_pinned() => self.close_history(ctx),
                Invocation::Hide => {}
            }
        }
        self.handle_blur(ctx);
        let visible = crate::instance::is_own_window_visible();
        if self.native_visible && !visible {
            self.finish_history_session();
        }
        self.native_visible = visible;
        let mut retry = None;
        {
            let feed = self.feed.clone();
            if let Some(_order) = feed.try_write_order() {
                self.receive_changes();
                self.receive_search();
            } else if visible {
                retry = Some(Instant::now() + Duration::from_millis(8));
            }
        }
        if visible && !previously_visible && !self.search_visible && self.filter == Filter::All {
            self.select_after_search(true);
        }
        if self.trace_frames {
            tracing::info!(visible, "P4 UI update");
        }
        if !visible {
            crate::hotkey::arm_search(false);
            super::window_frame::schedule_repaint(None);
            return;
        }
        if self.settings.is_some() {
            crate::hotkey::arm_search(false);
            self.settings_view(ctx);
            super::window_frame::schedule_repaint(retry);
            return;
        }
        let now = Instant::now();
        if let Some(deadline) = self.debounce
            && now >= deadline
        {
            self.debounce = None;
            self.effective_query = self.query.clone();
            if self.perf_trace {
                tracing::info!(
                    overdue_ms = now.duration_since(deadline).as_secs_f64() * 1000.0,
                    "search debounce dispatched"
                );
            }
            self.refresh(true);
        }
        if self.full_preview.is_some()
            && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
        {
            self.full_preview = None;
        } else if self.full_preview.is_none() {
            if self.search_visible
                && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
            {
                self.close_search();
                ctx.memory_mut(|mem| mem.surrender_focus(Id::new(SEARCH)));
            } else {
                if !self.search_visible
                    && ctx.input(|input| {
                        input.events.iter().any(|event| {
                    matches!(event, egui::Event::Text(text) if !text.trim().is_empty())
                })
                    })
                {
                    self.open_search(ctx);
                }
                self.commands(ctx);
            }
        }
        self.render(ctx);
        if let Some(key) = opening_key {
            key.replay(true);
        }
        crate::hotkey::arm_search(
            !self.search_visible
                && self.settings.is_none()
                && self.full_preview.is_none()
                && crate::instance::is_passive(),
        );
        if std::mem::take(&mut self.cleanup_on_first_frame)
            && let Err(error) = self.start_cleanup(ctx)
        {
            tracing::error!(%error, "could not start background cleanup");
        }
        let relative = if self.rows().is_empty() {
            None
        } else {
            self.relative.refreshed.map(|at| at + RelativeTimes::PERIOD)
        };
        let deadline = [relative, self.debounce, retry].into_iter().flatten().min();
        if crate::instance::is_own_window_visible() {
            super::window_frame::schedule_repaint(deadline);
        }
    }

    fn on_exit(&mut self, #[cfg(feature = "renderer-glow")] _gl: Option<&eframe::glow::Context>) {
        crate::diagnostics::event("window_exit_callback");
        let mut running = self.running.lock().expect("config mutex poisoned");
        let mut latest = running.config.clone();
        if self.current_window == latest.window {
            return;
        }
        latest.window = self.current_window;
        if let Err(error) = running.store.save(latest) {
            tracing::error!(%error,"could not save window geometry");
        }
    }
}

#[cfg(test)]
fn keys(ctx: &Context) -> Vec<Command> {
    keys_with_search_focus(ctx, false)
}

fn keys_with_search_focus(ctx: &Context, editing: bool) -> Vec<Command> {
    ctx.input_mut(|input| {
        [
            (Modifiers::CTRL, Key::F, Command::Search),
            (Modifiers::NONE, Key::ArrowUp, Command::Previous),
            (Modifiers::NONE, Key::ArrowDown, Command::Next),
            (Modifiers::NONE, Key::Enter, Command::Enter),
            (Modifiers::NONE, Key::Escape, Command::Hide),
            (Modifiers::NONE, Key::Delete, Command::Delete),
            (Modifiers::CTRL, Key::D, Command::Favorite),
            (Modifiers::CTRL, Key::P, Command::Pin),
        ]
        .into_iter()
        .filter_map(|(modifiers, key, command)| {
            if editing && command == Command::Delete {
                return None;
            }
            input.consume_key(modifiers, key).then_some(command)
        })
        .collect()
    })
}

fn toolbar_icon(
    ui: &mut Ui,
    glyph: &str,
    label: &str,
    selected: bool,
    enabled: bool,
) -> egui::Response {
    let button = Button::new(RichText::new(glyph).font(FontId::new(14.0, icons())))
        .min_size(vec2(26.0, 26.0))
        .selected(selected)
        .frame(selected);
    let response = ui.add_enabled(enabled, button);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    response.on_hover_text(label)
}

fn index_gutter_extra(total: usize) -> f32 {
    // Reserve extra space only once, for the longest index in the list.
    total.max(1).ilog10().saturating_sub(2) as f32 * 6.5
}

fn render_row(
    ui: &mut Ui,
    row: &RowLite,
    index: usize,
    gutter_extra: f32,
    selected: bool,
    p: &Palette,
    (language, time): (Language, &str),
) -> (Option<Rect>, Option<RowAction>) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
    let state = ui.interact(rect, Id::new(("clip", row.id)), Sense::click());
    let mut action = state
        .clicked_by(egui::PointerButton::Primary)
        .then_some(RowAction::Insert);
    state.context_menu(|ui| {
        let favorite = if row.favorite() {
            tr(language, "取消收藏", "Remove favorite")
        } else {
            tr(language, "收藏", "Favorite")
        };
        let pin = if row.pinned() {
            tr(language, "取消置顶", "Unpin record")
        } else {
            tr(language, "置顶记录", "Pin record")
        };
        for (label, command) in [
            (tr(language, "复制", "Copy"), RowAction::Copy),
            (favorite, RowAction::Favorite),
            (pin, RowAction::Pin),
            (
                tr(language, "查看全文", "View full text"),
                RowAction::Preview,
            ),
            (tr(language, "删除", "Delete"), RowAction::Delete),
        ] {
            if ui.button(label).clicked() {
                action = Some(command);
                ui.close();
            }
        }
    });
    let hovered = state.hovered() && !state.context_menu_opened();
    let painter = ui.painter();
    if selected || hovered {
        painter.rect_filled(
            rect.shrink2(vec2(1.0, 1.0)),
            5,
            if selected { p.selected } else { p.hover },
        );
    }
    if selected {
        let stripe = Rect::from_min_size(
            pos2(rect.left() + 1.0, rect.top() + 7.0),
            vec2(3.0, ROW - 14.0),
        );
        painter.rect_filled(stripe, 1, ACCENT);
    }
    painter.hline(
        (rect.left() + 8.0)..=(rect.right() - 8.0),
        rect.bottom() - 0.5,
        Stroke::new(1.0_f32, p.border),
    );
    painter.text(
        pos2(rect.left() + 7.0, rect.center().y),
        Align2::LEFT_CENTER,
        index + 1,
        FontId::monospace(10.0),
        p.muted,
    );
    let badge = Rect::from_center_size(
        pos2(rect.left() + 36.0 + gutter_extra, rect.center().y),
        vec2(21.0, 20.0),
    );
    painter.rect_filled(badge, 4, p.hover);
    let symbol = if row.pinned() {
        "\u{e718}"
    } else if row.favorite() {
        "\u{e735}"
    } else {
        "\u{e8a5}"
    };
    painter.text(
        badge.center(),
        Align2::CENTER_CENTER,
        symbol,
        FontId::new(11.0, icons()),
        if row.pinned() || row.favorite() {
            ACCENT
        } else {
            p.muted
        },
    );
    let left = rect.left() + 52.0 + gutter_extra;
    let tail = if hovered { 0.0 } else { 84.0 };
    let content = Rect::from_min_max(
        pos2(left, rect.top() + 1.0),
        pos2(
            (rect.right() - tail - 8.0).max(left + 1.0),
            rect.bottom() - 1.0,
        ),
    );
    let galley = egui::WidgetText::from(RichText::new(row.preview.as_ref()).size(14.0))
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Truncate),
            content.width(),
            FontId::proportional(14.0),
        );
    painter.with_clip_rect(content).galley(
        pos2(content.left(), content.center().y - galley.size().y * 0.5),
        galley,
        p.ink,
    );
    if !hovered {
        painter.text(
            pos2(rect.right() - 8.0, rect.center().y),
            Align2::RIGHT_CENTER,
            time,
            FontId::proportional(11.0),
            p.muted,
        );
    }
    (hovered.then_some(content), action)
}

fn hover_snippet(mut text: String) -> String {
    let end = text.floor_char_boundary(8192);
    if end < text.len() {
        text.truncate(end);
        text.push('…');
    }
    if text.contains('\r') {
        text = text.replace("\r\n", "\n").replace('\r', "\n");
    }
    text
}

fn wrap_hover_text(
    painter: &egui::Painter,
    text: &str,
    width: f32,
    rows: usize,
    color: egui::Color32,
) -> std::sync::Arc<egui::Galley> {
    // Shape only as much text as the hover card could show. The context menu opens
    // the original without this bound, including for very large clipboard entries.
    let mut job =
        egui::text::LayoutJob::simple(text.to_owned(), FontId::proportional(14.0), color, width);
    job.wrap.max_rows = rows;
    painter.layout_job(job)
}

fn paint_hover_preview(ctx: &Context, rect: Rect, viewport: Rect, text: &str, p: &Palette) {
    let painter = ctx
        .layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            Id::new("history-hover-preview"),
        ))
        .with_clip_rect(viewport);
    let below = viewport.bottom() - rect.top();
    let above = rect.bottom() - viewport.top();
    let line = ctx.fonts_mut(|f| f.row_height(&FontId::proportional(14.0)));
    let max_rows = ((above.max(below) - 8.0) / line).floor().max(1.0) as usize;
    let galley = wrap_hover_text(&painter, text, rect.width(), max_rows, p.ink);
    let height = galley.size().y;
    let multiline = galley.rows.len() > 1;
    let top = if !multiline {
        rect.center().y - height * 0.5
    } else if height + 8.0 <= below || below >= above {
        rect.top() + 4.0
    } else {
        rect.bottom() - height - 4.0
    };
    let card = if multiline {
        Rect::from_min_max(
            pos2(rect.left() - 4.0, top - 4.0),
            pos2(rect.right() + 4.0, top + height + 4.0),
        )
    } else {
        rect
    };
    painter.rect_filled(card, if multiline { 4.0 } else { 0.0 }, p.hover);
    if multiline {
        painter.rect_stroke(
            card,
            4.0,
            Stroke::new(1.0_f32, p.border),
            StrokeKind::Inside,
        );
    }
    painter.galley(pos2(rect.left(), top), galley, p.ink);
}

#[derive(Default)]
struct RelativeTimes {
    labels: HashMap<i64, (i64, String)>,
    refreshed: Option<Instant>,
    language: Option<Language>,
    now: i64,
}

impl RelativeTimes {
    const PERIOD: Duration = Duration::from_secs(60);

    fn begin(&mut self, language: Language) {
        if self.language == Some(language) && self.remaining() != Duration::ZERO {
            return;
        }
        self.labels.clear();
        self.language = Some(language);
        self.refreshed = Some(Instant::now());
        self.now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
    }

    fn remaining(&self) -> Duration {
        self.refreshed.map_or(Duration::ZERO, |at| {
            Self::PERIOD.saturating_sub(at.elapsed())
        })
    }

    fn label(&mut self, row: &RowLite) -> &str {
        let stamp = row.last_used_at;
        let lang = self.language.expect("relative time cache initialized");
        let now = self.now;
        let entry = self
            .labels
            .entry(row.id)
            .or_insert_with(|| (stamp, relative_time(stamp, now, lang)));
        if entry.0 != stamp {
            *entry = (stamp, relative_time(stamp, now, lang));
        }
        &entry.1
    }
}

fn relative_time(ms: i64, now: i64, lang: Language) -> String {
    let seconds = now.saturating_sub(ms).max(0) / 1000;
    if seconds < 60 {
        tr(lang, "刚刚", "Now").into()
    } else if seconds < 3600 {
        format!("{}{}", seconds / 60, tr(lang, " 分钟前", "m ago"))
    } else if seconds < 86_400 {
        format!("{}{}", seconds / 3600, tr(lang, " 小时前", "h ago"))
    } else {
        format!("{}{}", seconds / 86_400, tr(lang, " 天前", "d ago"))
    }
}

fn tr<'a>(lang: Language, zh: &'a str, en: &'a str) -> &'a str {
    if lang == Language::Chinese { zh } else { en }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_search_keyboard_shortcut_does_not_modify_old_result() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let id = db.capture("old clipboard result", "fixture").unwrap();
        let config = Config::defaults(dir.path().to_path_buf());
        let mut view = MainView::new(Store::system().unwrap(), config, db, None).unwrap();
        view.search_visible = true;
        view.query = "new query".into();
        view.debounce = Some(Instant::now() + DEBOUNCE);
        let ctx = Context::default();
        let input = egui::RawInput {
            modifiers: Modifiers::CTRL,
            events: vec![egui::Event::Key {
                key: Key::D,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::CTRL,
            }],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| view.commands(ctx));
        assert!(!view.rows()[0].favorite(), "stale result was modified");
        assert!(view.db.content(id).unwrap().is_some());
    }

    #[test]
    fn search_button_focuses_keyword() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let mut v = MainView::new(
            Store::system().unwrap(),
            Config::defaults(dir.path().into()),
            db,
            None,
        )
        .unwrap();
        let ctx = Context::default();
        crate::theme::install_fonts(&ctx);
        let mut frame = |events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(480., 560.))),
                    events,
                    ..Default::default()
                },
                |ctx| v.render(ctx),
            );
        };
        frame(vec![]);
        frame(vec![]);
        let pos = ctx
            .data(|d| d.get_temp::<egui::Pos2>(Id::new("btn-test")))
            .unwrap();
        for pressed in [true, false] {
            frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
        assert!(ctx.memory(|m| m.has_focus(Id::new(SEARCH))));
        frame(vec![egui::Event::Text("关键词abc".into())]);
        assert_eq!(v.query, "关键词abc");
    }

    #[test]
    fn search_edit_and_shortcut_in_one_frame_cannot_target_old_result() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.capture("clipboard result", "fixture").unwrap();
        let config = Config::defaults(dir.path().to_path_buf());
        let mut view = MainView::new(Store::system().unwrap(), config, db, None).unwrap();
        let ctx = Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| view.open_search(ctx));
        let _ = ctx.run(
            egui::RawInput {
                modifiers: Modifiers::CTRL,
                events: vec![
                    egui::Event::Text("new".into()),
                    egui::Event::Key {
                        key: Key::D,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::CTRL,
                    },
                ],
                ..Default::default()
            },
            |ctx| {
                assert!(ctx.memory(|mem| mem.has_focus(Id::new(SEARCH))));
                view.commands(ctx);
            },
        );
        assert!(!view.rows()[0].favorite());
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop; registers only temporary Ctrl+Alt+F23/F24"]
    fn saving_unchanged_config_retries_an_unregistered_shortcut() {
        assert_eq!(
            std::env::var("CLIPRUST_TEST_HOTKEY_RECOVERY").as_deref(),
            Ok("1")
        );
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join("config");
        let data = dir.path().join("db");
        let db = Database::open(&data).unwrap();
        let mut config = Config::defaults(data.clone());
        config.hotkey = "Ctrl+Alt+F23".into();
        config.plain_paste_hotkey = "Ctrl+Alt+F24".into();
        config.listen_enabled = false;
        let store = Store::new(config_dir, data);
        let mut view = MainView::new(store, config.clone(), db, None).unwrap();
        let ctx = Context::default();
        view.hotkeys = Some(Hotkeys::start(ctx.clone()).unwrap());
        // Mimic startup when a binding was configured, but failed to register.
        assert!(view.shortcut.is_none());
        view.apply_config(&ctx, config.clone()).unwrap();
        assert_eq!(view.shortcut, Shortcut::parse(&config.hotkey));
        assert_eq!(
            view.plain_shortcut,
            Shortcut::parse(&config.plain_paste_hotkey)
        );
    }

    #[test]
    #[ignore = "manual per-frame hot-path benchmark"]
    fn idle_update_cost_at_full_page_cache() {
        use std::hint::black_box;

        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let id = db.capture("benchmark row", "fixture").unwrap();
        let config = Config::defaults(dir.path().to_path_buf());
        let mut view = MainView::new(Store::system().unwrap(), config, db, None).unwrap();
        let seed = view.rows()[0].clone();
        for count in [50, 5_000, 100_000] {
            let batch = (0..count as i64)
                .map(|i| {
                    let mut row = seed.clone();
                    row.id = id + count as i64 - 1 - i;
                    row
                })
                .collect();
            view.recent = Page::from_batch(batch);
            view.selected = Some(id);
            let mut samples = Vec::new();
            for i in 0..13 {
                let start = Instant::now();
                for _ in 0..512 {
                    black_box(&mut view).receive_changes();
                }
                if i != 0 {
                    samples.push(start.elapsed().as_secs_f64() * 1e6 / 512.0);
                }
            }
            samples.sort_by(f64::total_cmp);
            assert_eq!(view.selected, Some(id));
            assert_eq!(view.rows().len(), count);
            println!(
                "rows={count} median_us={:.4} min_us={:.4} max_us={:.4}",
                (samples[5] + samples[6]) / 2.0,
                samples[0],
                samples[11]
            );
        }
    }

    #[test]
    fn relative_labels_refresh_on_stamp_language_and_minute() {
        let mut cache = RelativeTimes::default();
        cache.begin(Language::English);
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let mut row = db.capture_row("text", "fixture").unwrap().row;
        row.last_used_at = cache.now - 61_000;
        assert_eq!(cache.label(&row), "1m ago");
        let first = cache.refreshed;
        cache.begin(Language::English);
        assert_eq!(cache.refreshed, first);
        row.last_used_at = cache.now;
        assert_eq!(cache.label(&row), "Now");
        cache.begin(Language::Chinese);
        assert_eq!(cache.label(&row), "刚刚");
        cache.refreshed = Some(Instant::now() - RelativeTimes::PERIOD);
        cache.begin(Language::Chinese);
        assert!(cache.labels.is_empty());
        assert!(cache.remaining() > Duration::from_secs(59));
    }

    fn await_search(view: &mut MainView) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while view.search_pending && Instant::now() < deadline {
            view.receive_changes();
            view.receive_search();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!view.search_pending, "search reply timed out");
    }

    #[test]
    fn search_preserves_old_rows_discards_stale_replies_and_paginates() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        for i in 0..120 {
            db.capture(&format!("new result {i}"), "fixture").unwrap();
        }
        let old = db.capture("old result", "fixture").unwrap();
        let config = Config::defaults(dir.path().to_path_buf());
        let mut view = MainView::new(Store::system().unwrap(), config, db, None).unwrap();
        view.effective_query = "old".into();
        view.refresh(true);
        await_search(&mut view);
        assert_eq!(view.rows()[0].id, old);
        view.effective_query = "obsolete".into();
        view.refresh(true);
        view.effective_query = "new".into();
        view.refresh(true);
        assert_eq!(view.rows()[0].id, old);
        await_search(&mut view);
        assert_eq!(view.rows().len(), 50);
        assert!(view.rows().iter().all(|row| row.preview.starts_with("new")));
        view.next_page();
        assert_eq!(view.rows().len(), 50);
        await_search(&mut view);
        view.next_page();
        await_search(&mut view);
        assert_eq!(view.rows().len(), 120);
        assert!(
            view.rows()
                .windows(2)
                .all(|pair| pair[0].cursor() > pair[1].cursor())
        );
        assert_eq!(view.db.select_count(), 2);
    }

    #[test]
    #[ignore = "requires the independent 100000-row performance fixture"]
    fn p3_input_frames_while_search_is_pending() {
        let directory = std::path::PathBuf::from(std::env::var_os("CLIPRUST_P3_FIXTURE").unwrap());
        let db = Database::open_read_only(&directory).unwrap();
        let config = Config::defaults(directory);
        let mut view = MainView::new(Store::system().unwrap(), config, db, None).unwrap();
        assert_eq!(view.total, 100_000);
        let first = view.rows()[0].id;
        let ctx = Context::default();
        crate::theme::install_fonts(&ctx);
        let input = |events| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 560.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run(input(vec![]), |ctx| {
            view.open_search(ctx);
            view.render(ctx);
        });
        let mut max_ms = 0_f64;
        for letter in "search follows typing".chars() {
            view.effective_query = "P1NeedleNoMatch".into();
            view.refresh(true);
            assert!(view.search_pending);
            let start = Instant::now();
            let _ = ctx.run(input(vec![egui::Event::Text(letter.to_string())]), |ctx| {
                view.render(ctx)
            });
            max_ms = max_ms.max(start.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(view.rows()[0].id, first);
        }
        assert_eq!(view.query, "search follows typing");
        println!(
            "P3 input: {} frames on {} clips; max egui render {:.2} ms, old rows retained",
            view.query.len(),
            view.total,
            max_ms
        );
        assert!(max_ms < 50.0, "input frame exceeded 50 ms");
    }

    #[test]
    fn closing_history_releases_preview_and_reopening_selects_first_row() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let first = db.capture("first", "fixture").unwrap();
        let newest = db.capture("second", "fixture").unwrap();
        let cfg = Config::defaults(dir.path().to_path_buf());
        let mut view = MainView::new(Store::system().unwrap(), cfg, db, None).unwrap();
        view.selected = Some(first);
        view.execute(first, RowAction::Preview);
        view.hover_text = Some((first, "fixture".into()));
        assert!(view.full_preview.is_some());
        view.finish_history_session();
        assert!(view.full_preview.is_none() && view.hover_text.is_none());
        view.show_passive(&Context::default());
        assert_eq!(view.selected, Some(newest));
        assert_eq!(view.scroll_next, Some(0.0));
    }

    #[test]
    fn reopening_favorites_or_pinned_restores_cached_history() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let favorite = db.capture("favorite", "fixture").unwrap();
        let pinned = db.capture("pinned", "fixture").unwrap();
        db.capture("ordinary", "fixture").unwrap();
        db.set_favorite(favorite, true).unwrap();
        db.set_pinned(pinned, true).unwrap();
        let config = Config::defaults(dir.path().to_path_buf());
        let mut view = MainView::new(Store::system().unwrap(), config, db, None).unwrap();
        let ctx = Context::default();
        let reads = view.db.select_count();
        for (filter, expected) in [(Filter::Favorites, favorite), (Filter::Pinned, pinned)] {
            view.filter = filter;
            view.refresh(true);
            await_search(&mut view);
            assert_eq!(view.rows().len(), 1);
            assert_eq!(view.selected, Some(expected));
            view.finish_history_session();
            view.show_passive(&ctx);
            assert_eq!(view.filter, Filter::All);
            assert!(view.rows_current() && view.alternative.is_none());
            assert_eq!(view.rows().len(), 3);
            assert_eq!(view.selected, Some(pinned));
            assert_eq!(view.scroll_next, Some(0.0));
        }
        assert_eq!(view.db.select_count(), reads);
    }

    #[test]
    fn quick_reopen_invalidates_pending_filter_but_closing_search_keeps_tab() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.capture("ordinary", "fixture").unwrap();
        let config = Config::defaults(dir.path().to_path_buf());
        let mut view = MainView::new(Store::system().unwrap(), config, db, None).unwrap();
        view.filter = Filter::Favorites;
        view.search_visible = true;
        view.close_search();
        assert_eq!(view.filter, Filter::Favorites);
        assert!(view.search_pending);
        let generation = view.search_generation;
        view.search_visible = true;
        view.query = "x".into();
        view.debounce = Some(Instant::now());
        view.show_passive(&Context::default());
        assert_ne!(view.search_generation, generation);
        assert!(!view.search_pending && !view.search_visible);
        assert!(view.rows_current() && view.query.is_empty());
        assert_eq!(view.filter, Filter::All);
        assert_eq!(view.rows().len(), 1);
    }

    #[test]
    fn returning_to_all_keeps_the_hot_cache_and_local_actions_skip_reads() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        for i in 0..125 {
            db.capture(&format!("Fixture record {i}"), "fixture")
                .unwrap();
        }
        let config = Config::defaults(dir.path().to_path_buf());
        let mut view = MainView::new(Store::system().unwrap(), config, db, None).unwrap();
        let id = view.rows()[0].id;
        let first = view.db.select_count();
        assert_eq!(first, 2);
        view.execute(id, RowAction::Favorite);
        view.execute(id, RowAction::Pin);
        assert_eq!(view.db.select_count(), first);
        view.filter = Filter::Favorites;
        view.refresh(true);
        await_search(&mut view);
        assert!(view.alternative.is_some());
        assert_eq!(view.rows().len(), 1);
        assert_eq!(view.rows()[0].id, id);
        assert_eq!(view.db.select_count(), first);
        view.filter = Filter::All;
        view.refresh(true);
        assert!(view.alternative.is_none());
        assert_eq!(view.rows().len(), crate::db::PAGE_SIZE);
        assert_eq!(view.rows()[0].id, id);
        view.execute(id, RowAction::Delete);
        assert_eq!(view.db.select_count(), first);
        assert_eq!(view.total, 124);
        assert!(view.rows().iter().all(|row| row.id != id));
    }

    #[test]
    fn new_search_result_matches_the_full_clip_before_preview_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let config = Config::defaults(dir.path().to_path_buf());
        let mut view = MainView::new(Store::system().unwrap(), config, db, None).unwrap();
        view.effective_query = "needle%_".into();
        view.refresh(true);
        await_search(&mut view);
        let before = view.db.select_count();
        let raw = format!("{}Needle%_", "x".repeat(420));
        let capture = view.db.capture_row(&raw, "fixture").unwrap();
        assert!(!capture.row.preview.contains("Needle"));
        assert!(view.feed.captured(capture, &raw));
        view.receive_changes();
        assert_eq!(view.rows().len(), 1);
        assert_eq!(view.db.select_count(), before);
    }
    #[test]
    #[ignore = "requires isolated Windows clipboard and monitor"]
    fn twenty_external_copies_change_the_hot_page_without_a_read_query() {
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        let fixture = tempfile::tempdir().unwrap();
        let db = Database::open(fixture.path()).unwrap();
        for i in 0..75 {
            db.capture(&format!("Original {i}"), "fixture").unwrap();
        }
        let config = Config::defaults(fixture.path().to_path_buf());
        let mut view = MainView::new(Store::system().unwrap(), config.clone(), db, None).unwrap();
        let _monitor = Monitor::start(&config, Context::default(), view.feed.clone())
            .unwrap()
            .unwrap();
        let before = view.db.select_count();
        for i in 1..=20 {
            // A distinct process is essential: the monitor excludes self-owned text.
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "paste::tests::external_copy_child"])
                .env(
                    "CLIPRUST_COPY_FIXTURE_TEXT",
                    format!("P2 original Clipboard copy {i:02}"),
                )
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "external fixture write {i} failed: {}",
                String::from_utf8_lossy(&child.stderr)
            );
            let deadline = Instant::now() + Duration::from_secs(2);
            while view.total < 75 + i && Instant::now() < deadline {
                view.receive_changes();
                std::thread::sleep(Duration::from_millis(4));
            }
            assert_eq!(view.total, 75 + i);
        }
        assert_eq!(view.db.select_count(), before);
        assert_eq!(view.db.count().unwrap(), 95);
        assert_eq!(view.rows().len(), crate::db::PAGE_SIZE);
        assert_eq!(
            view.rows()[0].preview.as_ref(),
            "P2 original Clipboard copy 20"
        );
        println!(
            "P2: 20 real clipboard notifications, 20 new rows, 0 extra SELECTs, cached={}",
            view.rows().len()
        );
    }
    #[test]
    fn all_shortcuts_dispatch() {
        let ctx = Context::default();
        for (key, modifiers, expected) in [
            (Key::F, Modifiers::CTRL, Command::Search),
            (Key::ArrowUp, Modifiers::NONE, Command::Previous),
            (Key::ArrowDown, Modifiers::NONE, Command::Next),
            (Key::Enter, Modifiers::NONE, Command::Enter),
            (Key::Escape, Modifiers::NONE, Command::Hide),
            (Key::Delete, Modifiers::NONE, Command::Delete),
            (Key::D, Modifiers::CTRL, Command::Favorite),
            (Key::P, Modifiers::CTRL, Command::Pin),
        ] {
            let input = egui::RawInput {
                modifiers,
                events: vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }],
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| assert_eq!(keys(ctx), [expected]));
        }
    }

    #[test]
    #[ignore = "requires the isolated clipboard fixture"]
    fn enter_with_auto_paste_off_copies_full_unicode() {
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        let fixture = tempfile::tempdir().unwrap();
        let db = Database::open(fixture.path()).unwrap();
        let text = "第一行 😀\r\nSecond line";
        let id = db.capture(text, "fixture").unwrap();
        let mut config = Config::defaults(fixture.path().to_path_buf());
        config.auto_paste = false;
        let mut view = MainView::new(Store::system().unwrap(), config, db, None).unwrap();
        let ctx = Context::default();
        let before = view.rows()[0].last_used_at;
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| view.commands(ctx));
        assert_eq!(view.status.as_deref(), Some("已复制"));
        assert_eq!(view.db.content(id).unwrap().as_deref(), Some(text));
        assert!(view.rows()[0].last_used_at > before);
        paste::tests::assert_clipboard(text);
    }

    #[test]
    fn left_click_pastes_and_right_click_only_opens_menu() {
        let (action, menu) = click_row(pos2(120.0, 20.0), egui::PointerButton::Primary);
        assert!(matches!(action, Some(RowAction::Insert)));
        assert!(!menu);
        let (action, menu) = click_row(pos2(120.0, 20.0), egui::PointerButton::Secondary);
        assert!(action.is_none());
        assert!(menu);
    }
    #[test]
    #[ignore = "requires the isolated clipboard fixture"]
    fn single_click_copies_full_unicode_when_auto_paste_is_off() {
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        let fixture = tempfile::tempdir().unwrap();
        let db = Database::open(fixture.path()).unwrap();
        let text = "点一次 😀\r\n完整记录";
        let id = db.capture(text, "fixture").unwrap();
        let mut cfg = Config::defaults(fixture.path().to_path_buf());
        cfg.auto_paste = false;
        let mut view = MainView::new(Store::system().unwrap(), cfg, db, None).unwrap();
        let action = click_row(pos2(120.0, 20.0), egui::PointerButton::Primary)
            .0
            .unwrap();
        view.execute(id, action);
        assert_eq!(view.status.as_deref(), Some("已复制"));
        paste::tests::assert_clipboard(text);
    }

    #[test]
    fn hovering_a_row_does_not_move_the_next_row() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.capture("A fixed row", "WeChat.exe").unwrap();
        let rows = db.page("", Filter::All, None).unwrap();
        let ctx = Context::default();
        crate::theme::install_fonts(&ctx);
        let mut positions = Vec::new();
        for pos in [pos2(120.0, 90.0), pos2(120.0, 20.0), pos2(120.0, 90.0)] {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 560.0))),
                    events: vec![egui::Event::PointerMoved(pos)],
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        render_row(
                            ui,
                            &rows[0],
                            0,
                            0.0,
                            false,
                            &Palette::new(crate::config::Theme::Dark),
                            (Language::Chinese, "刚刚"),
                        );
                        positions.push(ui.next_widget_position().y);
                    });
                },
            );
        }
        assert!(
            positions.windows(2).all(|pair| pair[0] == pair[1]),
            "{positions:?}"
        );
    }
    #[test]
    fn hover_preview_wraps_full_text_and_keeps_line_breaks() {
        let ctx = Context::default();
        crate::theme::install_fonts(&ctx);
        let text = "First line that must wrap at this width.\r\n下一行 🙂";
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let painter = ctx.layer_painter(egui::LayerId::background());
            let galley = wrap_hover_text(
                &painter,
                &hover_snippet(text.into()),
                130.0,
                20,
                egui::Color32::WHITE,
            );
            assert_eq!(
                galley.job.text,
                "First line that must wrap at this width.\n下一行 🙂"
            );
            assert!(galley.rows.len() >= 3);
            assert!(!galley.elided);
        });
    }
    #[test]
    fn compact_index_gutter_keeps_room_for_larger_history() {
        assert_eq!(index_gutter_extra(0), 0.0);
        assert_eq!(index_gutter_extra(999), 0.0);
        assert_eq!(index_gutter_extra(1_000), 6.5);
        assert_eq!(index_gutter_extra(100_000), 19.5);
    }
    fn click_row(pos: egui::Pos2, button: egui::PointerButton) -> (Option<RowAction>, bool) {
        let fixture = tempfile::tempdir().unwrap();
        let db = Database::open(fixture.path()).unwrap();
        db.capture("click me", "fixture").unwrap();
        let cfg = Config::defaults(fixture.path().to_path_buf());
        let view = MainView::new(Store::system().unwrap(), cfg, db, None).unwrap();
        let ctx = Context::default();
        crate::theme::install_fonts(&ctx);
        let mut action = None;
        let click = |pressed| egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for events in [
            vec![],
            vec![egui::Event::PointerMoved(pos)],
            vec![click(true)],
            vec![click(false)],
        ] {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 560.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        action = render_row(
                            ui,
                            &view.rows()[0],
                            0,
                            0.0,
                            false,
                            &Palette::new(view.config.theme),
                            (view.config.language, "Now"),
                        )
                        .1;
                    });
                },
            );
        }
        (action, egui::Popup::is_any_open(&ctx))
    }
    #[test]
    fn render_5000_rows_builds_only_visible_rows() {
        let fixture = tempfile::tempdir().unwrap();
        let db = Database::open(fixture.path()).unwrap();
        for index in 0..5000 {
            db.capture(&format!("Synthetic record {index:04}"), "fixture")
                .unwrap();
        }
        let config = Config::defaults(fixture.path().to_path_buf());
        let mut view = MainView::new(Store::system().unwrap(), config, db, None).unwrap();
        let ctx = Context::default();
        crate::theme::install_fonts(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 560.0))),
            ..Default::default()
        };
        let _ = ctx.run(frame(), |ctx| view.render(ctx));
        assert_eq!(view.rows().len(), crate::db::PAGE_SIZE);
        assert_eq!(view.visible.start, 0);
        assert!(view.visible.len() < 20);
        view.scroll_next = Some(ROW * 49.0);
        let _ = ctx.run(frame(), |ctx| view.render(ctx));
        assert!(view.visible.start > 30 && view.visible.len() < 20);
        assert_eq!(view.rows().len(), 100);
    }
}
