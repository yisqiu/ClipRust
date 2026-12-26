use crate::config::Language;
use eframe::egui::{self, Button, Context, Id, ScrollArea, TextEdit};

const PAGE_BYTES: usize = 8 * 1024;
const SCROLL_ID: &str = "cliprust-preview-scroll";

pub(super) struct FullPreview {
    text: String,
    // Byte offsets plus a final sentinel. Never clone the full clip for layout.
    offsets: Vec<usize>,
    page: usize,
    reset_view: bool,
    copied: Option<bool>,
}

impl FullPreview {
    pub(super) fn new(text: String) -> Self {
        let mut offsets = Vec::with_capacity(text.len().div_ceil(PAGE_BYTES) + 1);
        offsets.push(0);
        let mut start = 0;
        while text.len() - start > PAGE_BYTES {
            let mut end = start + PAGE_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            if text.as_bytes()[end - 1..=end] == *b"\r\n" {
                end -= 1;
            }
            offsets.push(end);
            start = end;
        }
        offsets.push(text.len());
        Self {
            text,
            offsets,
            page: 0,
            reset_view: true,
            copied: None,
        }
    }

    fn pages(&self) -> usize {
        self.offsets.len() - 1
    }

    fn current(&self) -> &str {
        &self.text[self.offsets[self.page]..self.offsets[self.page + 1]]
    }

    fn go_to(&mut self, page: usize) {
        self.page = page;
        self.reset_view = true;
        self.copied = None;
    }

    pub(super) fn render(&mut self, ctx: &Context, language: Language) -> bool {
        let zh = language == Language::Chinese;
        let mut open = true;
        egui::Window::new(if zh { "全文预览" } else { "Full text" })
            .open(&mut open)
            .default_width(320.0)
            .max_height((ctx.content_rect().height() - 70.0).max(100.0))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let pages = self.pages();
                    if pages > 1 {
                        let prev = Button::new(if zh { "上一页" } else { "Prev" });
                        let next = Button::new(if zh { "下一页" } else { "Next" });
                        if ui.add_enabled(self.page > 0, prev).clicked() {
                            self.go_to(self.page - 1);
                        }
                        if ui.add_enabled(self.page + 1 < pages, next).clicked() {
                            self.go_to(self.page + 1);
                        }
                        ui.label(format!("{} / {pages}", self.page + 1));
                    }
                    let label = match (zh, self.copied) {
                        (true, None) => "复制全部",
                        (true, Some(true)) => "已复制",
                        (true, Some(false)) => "复制失败",
                        (false, None) => "Copy all",
                        (false, Some(true)) => "Copied",
                        (false, Some(false)) => "Copy failed",
                    };
                    if ui.button(label).clicked() {
                        self.copied = Some(crate::paste::copy(&self.text).is_ok());
                    }
                });

                // Reuse the same two widget IDs across pages; reset selection,
                // undo history and kinetic scrolling when the text changes.
                let editor = Id::new("cliprust-preview-text");
                if self.reset_view {
                    let scroll = ui.make_persistent_id(Id::new(SCROLL_ID));
                    egui::scroll_area::State::default().store(ctx, scroll);
                    TextEdit::store_state(ctx, editor, Default::default());
                    self.reset_view = false;
                }
                ScrollArea::vertical().id_salt(SCROLL_ID).show(ui, |ui| {
                    let mut page = self.current();
                    ui.add(
                        TextEdit::multiline(&mut page)
                            .id(editor)
                            .cursor_at_end(false)
                            .desired_width(f32::INFINITY),
                    );
                });
            });
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_exact_size_clips_have_no_extra_page() {
        for size in [
            0,
            1,
            PAGE_BYTES - 1,
            PAGE_BYTES,
            PAGE_BYTES + 1,
            2 * PAGE_BYTES,
        ] {
            let preview = FullPreview::new("x".repeat(size));
            assert_eq!(preview.pages(), size.div_ceil(PAGE_BYTES).max(1));
            assert_eq!(preview.current().len(), size.min(PAGE_BYTES));
        }
    }

    #[test]
    fn page_edges_preserve_utf8_and_windows_newlines() {
        for token in ["\r\n", "é", "中", "🚀"] {
            for split in 1..token.len() {
                let prefix = "x".repeat(PAGE_BYTES - split);
                let mut preview = FullPreview::new(format!("{prefix}{token}tail"));
                assert_eq!(preview.current(), prefix);
                preview.go_to(1);
                assert_eq!(preview.current(), format!("{token}tail"));
            }
        }
    }

    #[test]
    fn all_pages_join_to_the_original_clip() {
        let text = "ClipRust\t剪贴板 👩‍💻\r\n".repeat(10_000);
        let mut preview = FullPreview::new(text.clone());
        let mut joined = String::new();
        for index in 0..preview.pages() {
            preview.go_to(index);
            assert!((1..=PAGE_BYTES).contains(&preview.current().len()));
            joined.push_str(preview.current());
        }
        assert_eq!(joined, text);
        preview.go_to(0);
        assert!(text.starts_with(preview.current()));
    }
}
