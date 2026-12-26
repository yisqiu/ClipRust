use crate::{
    config::{Config, Language, Theme},
    hotkey::Shortcut,
    system_settings,
    theme::{ACCENT, Palette},
};
use eframe::egui::{
    self, Align, Button, Context, Frame, Grid, Key, Layout, RichText, ScrollArea, TextEdit,
    TopBottomPanel, Ui,
};
use std::path::PathBuf;

pub struct Draft {
    pub config: Config,
    pub path: String,
    numbers: [String; 3],
    recording: Option<bool>, // true selects the plain-paste binding
    pub error: Option<String>,
}

#[derive(Clone, Copy)]
pub enum Decision {
    Save,
    Reset,
    Close,
}

impl Draft {
    pub fn new(config: Config) -> Self {
        let path = config.storage_dir.to_string_lossy().into_owned();
        let numbers = [
            config.retention_days.to_string(),
            config.max_items.to_string(),
            config.max_text_kb.to_string(),
        ];
        Self {
            config,
            path,
            numbers,
            recording: None,
            error: None,
        }
    }
    pub fn validated(&self) -> Option<Config> {
        let mut cfg = self.config.clone();
        cfg.storage_dir = PathBuf::from(self.path.trim());
        if !cfg.storage_dir.is_absolute()
            || self.recording.is_some()
            || Shortcut::parse(&cfg.hotkey).is_none()
            || Shortcut::parse(&cfg.plain_paste_hotkey).is_none()
            || Shortcut::parse(&cfg.hotkey) == Shortcut::parse(&cfg.plain_paste_hotkey)
        {
            return None;
        }
        cfg.hotkey = cfg.hotkey.trim().to_owned();
        cfg.plain_paste_hotkey = cfg.plain_paste_hotkey.trim().to_owned();
        cfg.retention_days = integer(&self.numbers[0], 0, 3650)?;
        cfg.max_items = integer(&self.numbers[1], 100, 100_000)?;
        cfg.max_text_kb = integer(&self.numbers[2], 1, 10_240)?;
        Some(cfg)
    }

    pub fn render(&mut self, ctx: &Context, language: Language) -> Option<Decision> {
        let zh = language == Language::Chinese;
        let tr = |zh_text, en| if zh { zh_text } else { en };
        let mut action = None;
        if let Some(plain) = self.recording {
            ctx.input_mut(|input| {
                if input.consume_key(egui::Modifiers::NONE, Key::Escape) {
                    self.recording = None;
                    return;
                }

                if let Some((key, modifiers, index)) =
                    input
                        .events
                        .iter()
                        .enumerate()
                        .find_map(|(i, event)| match event {
                            egui::Event::Key {
                                key,
                                pressed: true,
                                repeat: false,
                                modifiers,
                                ..
                            } => Some((*key, *modifiers, i)),
                            _ => None,
                        })
                {
                    let mut parts = Vec::new();
                    if modifiers.ctrl {
                        parts.push("Ctrl");
                    }
                    if modifiers.alt {
                        parts.push("Alt");
                    }
                    if modifiers.shift {
                        parts.push("Shift");
                    }
                    if modifiers.mac_cmd || modifiers.command && !modifiers.ctrl {
                        parts.push("Win");
                    }
                    parts.push(key.name());
                    let candidate = parts.join("+");
                    if Shortcut::parse(&candidate).is_some() {
                        self.error = None;
                        if plain {
                            self.config.plain_paste_hotkey = candidate;
                        } else {
                            self.config.hotkey = candidate;
                        }
                        input.events.remove(index);
                        self.recording = None;
                    } else if candidate.eq_ignore_ascii_case("Ctrl+V") {
                        self.error = Some(
                            tr(
                                "Ctrl+V 已保留给系统粘贴，请选择其他组合",
                                "Ctrl+V is reserved for paste. Choose another shortcut.",
                            )
                            .into(),
                        );
                        input.events.remove(index);
                    }
                }
            });
        } else if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            return Some(Decision::Close);
        }

        let palette = Palette::new(self.config.theme);
        let band = Frame::new()
            .fill(palette.chrome)
            .inner_margin(egui::Margin::symmetric(12, 6));
        let header = TopBottomPanel::top("settings-head")
            .frame(band)
            .show(ctx, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .button("×")
                        .on_hover_text(tr("关闭设置", "Close settings"))
                        .clicked()
                    {
                        action = Some(Decision::Close);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.heading(tr("设置", "Settings"));
                        ui.weak(concat!("v", env!("CARGO_PKG_VERSION")));
                    });
                });
            });
        if ctx.input(|input| {
            input.pointer.secondary_clicked()
                && input
                    .pointer
                    .interact_pos()
                    .is_some_and(|pos| header.response.rect.contains(pos))
        }) {
            super::window_frame::toggle_width(crate::instance::own_window());
        }
        TopBottomPanel::bottom("settings-actions")
            .frame(band)
            .show(ctx, |ui| {
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.horizontal(|ui| {
                    let valid = self.validated().is_some();
                    let save = Button::new(
                        RichText::new(tr("保存设置", "Save settings"))
                            .color(egui::Color32::from_rgb(17, 17, 19)),
                    )
                    .fill(ACCENT);
                    if ui.add_enabled(valid, save).clicked() {
                        action = Some(Decision::Save);
                    }
                    if ui.button(tr("恢复默认", "Restore defaults")).clicked() {
                        action = Some(Decision::Reset);
                    }
                });
            });
        egui::CentralPanel::default()
            .frame(Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::same(12)))
            .show(ctx, |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.strong(tr("存储", "Storage"));
                        ui.add_space(4.0);
                        let path_label = ui.label(tr("存储路径", "Storage location"));
                        ui.horizontal(|ui| {
                            let edit = TextEdit::singleline(&mut self.path).id_salt("storage_path");
                            ui.add_sized([(ui.available_width() - 75.0).max(100.0), 24.0], edit)
                                .labelled_by(path_label.id);
                            if ui.button(tr("浏览", "Browse")).clicked()
                                && let Some(path) = system_settings::browse_folder(tr(
                                    "选择剪贴板数据库目录",
                                    "Choose a clipboard database directory",
                                ))
                            {
                                self.path = path.to_string_lossy().into_owned();
                            }
                        });
                        if !PathBuf::from(self.path.trim()).is_absolute() {
                            ui.colored_label(
                                ui.visuals().error_fg_color,
                                tr("请输入绝对路径", "Enter an absolute path"),
                            );
                        }
                        Grid::new("storage-numbers")
                            .num_columns(2)
                            .min_col_width(113.0)
                            .spacing([12.0, 5.0])
                            .show(ui, |ui| {
                                number_field(
                                    ui,
                                    tr("保存天数（0 = 长期）", "Days (0 = no expiry)"),
                                    "days",
                                    &mut self.numbers[0],
                                    0,
                                    3650,
                                );
                                number_field(
                                    ui,
                                    tr("最大条数", "Maximum records"),
                                    "items",
                                    &mut self.numbers[1],
                                    100,
                                    100_000,
                                );
                                number_field(
                                    ui,
                                    tr("单条上限 (KB)", "Per text (KB)"),
                                    "max_kb",
                                    &mut self.numbers[2],
                                    1,
                                    10_240,
                                );
                            });
                        ui.separator();
                        ui.strong(tr("行为", "Behavior"));
                        Grid::new("behavior-controls")
                            .num_columns(2)
                            .min_col_width(113.0)
                            .spacing([12.0, 4.0])
                            .show(ui, |ui| {
                                toggle(
                                    ui,
                                    tr("监听剪贴板", "Monitor clipboard"),
                                    &mut self.config.listen_enabled,
                                    zh,
                                );
                                toggle(
                                    ui,
                                    tr("忽略空白", "Ignore whitespace"),
                                    &mut self.config.ignore_blank,
                                    zh,
                                );
                                toggle(
                                    ui,
                                    tr("开机自启", "Launch at sign-in"),
                                    &mut self.config.autostart,
                                    zh,
                                );
                                toggle(
                                    ui,
                                    tr("自动粘贴", "Paste automatically"),
                                    &mut self.config.auto_paste,
                                    zh,
                                );
                                toggle(
                                    ui,
                                    tr("失焦隐藏", "Hide on focus loss"),
                                    &mut self.config.hide_on_blur,
                                    zh,
                                );
                                for (plain, label, binding) in [
                                    (
                                        false,
                                        tr("唤出快捷键", "Show shortcut"),
                                        &mut self.config.hotkey,
                                    ),
                                    (
                                        true,
                                        tr("纯文本粘贴快捷键", "Paste as plain text"),
                                        &mut self.config.plain_paste_hotkey,
                                    ),
                                ] {
                                    let label_id = ui.label(label).id;
                                    ui.horizontal(|ui| {
                                        let edit = TextEdit::singleline(binding)
                                            .desired_width(110.0)
                                            .hint_text("Alt+V");
                                        if ui.add(edit).labelled_by(label_id).changed() {
                                            self.recording = None;
                                            self.error = None;
                                        }
                                        let text = if self.recording == Some(plain) {
                                            tr("按键 / 取消", "Press / Cancel")
                                        } else {
                                            tr("录制", "Record")
                                        };
                                        if ui.button(text).clicked() {
                                            self.recording = if self.recording == Some(plain) {
                                                None
                                            } else {
                                                Some(plain)
                                            };
                                            self.error = None;
                                        }
                                    });
                                    if Shortcut::parse(binding).is_none() {
                                        ui.end_row();
                                        ui.label("");
                                        ui.label(
                                            if binding.trim().eq_ignore_ascii_case("Ctrl+V") {
                                                tr(
                                                    "Ctrl+V 已保留给系统粘贴",
                                                    "Ctrl+V is reserved for paste",
                                                )
                                            } else {
                                                tr(
                                                    "例如 Alt+V 或 Win+V",
                                                    "Examples: Alt+V or Win+V",
                                                )
                                            },
                                        );
                                    }
                                    ui.end_row();
                                }
                                if Shortcut::parse(&self.config.hotkey)
                                    == Shortcut::parse(&self.config.plain_paste_hotkey)
                                {
                                    ui.label(tr("两个快捷键不能相同", "Choose distinct shortcuts"));
                                    ui.end_row();
                                }
                            });
                        ui.separator();
                        ui.strong(tr("外观", "Appearance"));
                        Grid::new("appearance-controls")
                            .num_columns(2)
                            .min_col_width(113.0)
                            .spacing([12.0, 4.0])
                            .show(ui, |ui| {
                                toggle(
                                    ui,
                                    tr("显示标题栏", "Show title bar"),
                                    &mut self.config.show_title_bar,
                                    zh,
                                );
                                ui.label(tr("主题模式", "Theme"));
                                ui.horizontal(|ui| {
                                    ui.selectable_value(
                                        &mut self.config.theme,
                                        Theme::Dark,
                                        tr("深色", "Dark"),
                                    );
                                    ui.selectable_value(
                                        &mut self.config.theme,
                                        Theme::Light,
                                        tr("浅色", "Light"),
                                    );
                                });
                                ui.end_row();
                                ui.label(tr("界面语言", "Language"));
                                ui.horizontal(|ui| {
                                    ui.selectable_value(
                                        &mut self.config.language,
                                        Language::Chinese,
                                        "中文",
                                    );
                                    ui.selectable_value(
                                        &mut self.config.language,
                                        Language::English,
                                        "English",
                                    );
                                });
                                ui.end_row();
                            });
                    });
            });
        action
    }
}

fn integer(text: &str, min: i64, max: i64) -> Option<i64> {
    text.trim()
        .parse::<i64>()
        .ok()
        .filter(|value| (min..=max).contains(value))
}
fn number_field(ui: &mut Ui, label: &str, id: &str, text: &mut String, min: i64, max: i64) {
    let label = ui.label(label);
    let valid = integer(text, min, max).is_some();
    ui.horizontal(|ui| {
        let mut edit = TextEdit::singleline(text).desired_width(93.0).id_salt(id);
        if !valid {
            edit = edit.text_color(ui.visuals().error_fg_color);
        }
        ui.add(edit).labelled_by(label.id);
        if !valid {
            ui.colored_label(ui.visuals().error_fg_color, format!("{min}–{max}"));
        }
    });
    ui.end_row();
}
fn toggle(ui: &mut Ui, label: &str, value: &mut bool, zh: bool) {
    let label = ui.label(label);
    ui.checkbox(
        value,
        match (*value, zh) {
            (true, true) => "开启",
            (false, true) => "关闭",
            (true, false) => "On",
            (false, false) => "Off",
        },
    )
    .labelled_by(label.id);
    ui.end_row();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zero_retention_is_valid_in_settings() {
        let dir = tempfile::tempdir().unwrap();
        let mut draft = Draft::new(Config::defaults(dir.path().to_path_buf()));
        draft.numbers[0] = "0".into();
        assert_eq!(draft.validated().unwrap().retention_days, 0);
    }

    #[test]
    fn settings_draft_checks_every_numeric_boundary_and_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut draft = Draft::new(Config::defaults(dir.path().to_path_buf()));
        for (index, min, max) in [(0, 0, 3650), (1, 100, 100_000), (2, 1, 10_240)] {
            for (text, ok) in [
                ((min - 1).to_string(), false),
                (min.to_string(), true),
                (max.to_string(), true),
                ((max + 1).to_string(), false),
                ("".into(), false),
            ] {
                draft.numbers[index] = text;
                assert_eq!(draft.validated().is_some(), ok);
            }
            draft.numbers[index] = min.to_string();
        }
        draft.path = "relative".into();
        assert!(draft.validated().is_none());
    }
}
