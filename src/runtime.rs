use crate::{
    config::{Config, Result, Store},
    history::Feed,
    monitor::Monitor,
};
use eframe::egui::Context;
use std::sync::{Arc, Mutex};

pub type SharedConfig = Arc<Mutex<RunningConfig>>;

pub struct RunningConfig {
    pub store: Store,
    pub config: Config,
    pub monitor: Option<Monitor>,
    pub changes: Feed,
}

impl RunningConfig {
    pub fn new(store: Store, config: Config, changes: Feed) -> SharedConfig {
        Arc::new(Mutex::new(Self {
            store,
            config,
            monitor: None,
            changes,
        }))
    }

    // Run on the tray thread: a hidden window does not receive repaint callbacks reliably.
    pub fn toggle_monitor(&mut self, ctx: &Context) -> Result<bool> {
        let old = self.config.clone();
        let mut next = old.clone();
        next.listen_enabled = !old.listen_enabled;
        if next.listen_enabled {
            let monitor = Monitor::start(&next, ctx.clone(), self.changes.clone())?;
            self.store.save(next.clone())?;
            self.monitor = monitor;
        } else {
            self.store.save(next.clone())?;
            self.monitor = None;
            tracing::info!("clipboard listener paused from the notification area");
        }
        self.config = next;
        Ok(self.config.listen_enabled)
    }
}
