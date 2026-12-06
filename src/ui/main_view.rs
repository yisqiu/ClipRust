use crate::config::{Config, Store, Window};
use crate::monitor::Monitor;
use eframe::egui::{CentralPanel, Context};

pub struct MainView {
    store: Store,
    config: Config,
    current_window: Window,
    _monitor: Option<Monitor>,
}

impl MainView {
    pub fn new(store: Store, config: Config, monitor: Option<Monitor>) -> Self {
        let current_window = config.window;
        Self {
            store,
            config,
            current_window,
            _monitor: monitor,
        }
    }
}

impl eframe::App for MainView {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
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
                .filter(|rect| rect.width() >= 320.0 && rect.height() >= 300.0)
            {
                self.current_window.width = rect.width();
                self.current_window.height = rect.height();
            }
            if let Some(rect) = window
                .outer_rect
                .filter(|rect| rect.min.x > -32_000.0 && rect.min.y > -32_000.0)
            {
                self.current_window.x = Some(rect.min.x);
                self.current_window.y = Some(rect.min.y);
            }
        });
        CentralPanel::default().show(ctx, |_| {});
    }

    fn on_exit(&mut self) {
        if self.current_window == self.config.window {
            return;
        }
        self.config.window = self.current_window;
        if let Err(error) = self.store.save(self.config.clone()) {
            tracing::error!(%error, "could not save window geometry");
        }
    }
}
