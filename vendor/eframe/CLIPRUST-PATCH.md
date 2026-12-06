# ClipRust vendor note

Upstream: published eframe 0.33.3 (emilk/egui), MIT OR Apache-2.0.
Only the Windows idle control-flow decision in src/native/run.rs is changed:
a window redraw is delivered as a native event, and Windows can suppress it
for a hidden HWND. Waiting when no repaint deadline remains avoids an
unbounded CPU spin, without adding a polling timer.
