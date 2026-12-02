//! Annotation editor window: tools, canvas, and export.

use eframe::egui::{self, ColorImage, Pos2, Rect, Sense, TextureHandle, TextureOptions, Vec2};
use image::RgbaImage;
use image::imageops;

use anyhow::{Context, Result};

use crate::export::copy_to_clipboard;

use std::sync::{Arc, Mutex};
use std::time::Duration;

mod draw;
mod export;
mod types;

use self::draw::bake_strokes;
use self::export::save_to_file;
use self::types::{DrawTool, Stroke};

pub use self::types::ToolPalette;

/// How long a transient status-bar message stays visible, in seconds.
const STATUS_TIMEOUT_SECS: f64 = 3.0;

/// Crops an RgbaImage to the given egui::Rect region.
/// Coordinates are clamped to image bounds. Returns a 0×0 image if the
/// region does not intersect the image.
pub fn crop_image(image: &RgbaImage, region: &Rect) -> RgbaImage {
    let img_w = image.width();
    let img_h = image.height();

    let x = (region.min.x as i32).max(0).min(img_w as i32) as u32;
    let y = (region.min.y as i32).max(0).min(img_h as i32) as u32;

    let max_x = (region.max.x as i32).max(0).min(img_w as i32) as u32;
    let max_y = (region.max.y as i32).max(0).min(img_h as i32) as u32;

    let w = max_x.saturating_sub(x);
    let h = max_y.saturating_sub(y);

    if w == 0 || h == 0 {
        return RgbaImage::new(0, 0);
    }

    imageops::crop_imm(image, x, y, w, h).to_image()
}

/// Outcome of a completed editor session.
#[derive(PartialEq, Eq, Debug)]
pub enum EditorOutcome {
    /// Session ended normally (Escape / Q / window close).
    Closed,
    /// User clicked "New": the app should return to the capture/sniper state.
    /// `delay` is how long to wait before grabbing the next screenshot.
    NewCapture { delay: Duration },
}

/// State the editor hands back to [`run_editor`] when its window closes.
struct EditorExit {
    palette: ToolPalette,
    next_capture: Option<Duration>,
}

/// Runs the main editor window with toolbar and central canvas.
/// `auto_save_msg` is shown in the status bar on launch if set.
/// `palette` carries the user's tool colors in and the possibly
/// updated palette back out, so choices survive "New" re-captures.
pub fn run_editor(
    image: RgbaImage,
    auto_save_msg: Option<String>,
    palette: ToolPalette,
) -> Result<(EditorOutcome, ToolPalette)> {
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size(Vec2::new(960.0, 720.0)),
        ..Default::default()
    };

    let exit = Arc::new(Mutex::new(EditorExit {
        palette,
        next_capture: None,
    }));
    let exit_clone = exit.clone();

    eframe::run_native(
        "rgrim-editor",
        native_options,
        Box::new(move |cc| {
            init_editor_style(&cc.egui_ctx);
            Ok(Box::new(EditorApp::new(
                &cc.egui_ctx,
                image,
                auto_save_msg,
                palette,
                exit_clone,
            )))
        }),
    )
    .context("Editor failed")?;

    let exit = exit.lock().unwrap();
    match exit.next_capture {
        Some(delay) => Ok((EditorOutcome::NewCapture { delay }, exit.palette)),
        None => Ok((EditorOutcome::Closed, exit.palette)),
    }
}

/// Applies the editor window's dark visuals and font scale. Runs once per
/// window, before the app is constructed.
fn init_editor_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_corner_radius = egui::CornerRadius::from(8);
    ctx.set_visuals(visuals);
    crate::style::apply_font_scale(ctx, 1.2);
}

/// Annotation editor window: pen/highlighter toolbar over the crop
/// preview, with copy/save export.
///
/// Launched via [`run_editor`]; not meant to be constructed directly.
pub(crate) struct EditorApp {
    texture: TextureHandle,
    original_image: RgbaImage,
    active_tool: Option<DrawTool>,
    strokes: Vec<Stroke>,
    current_stroke: Option<Stroke>,
    status_message: Option<String>,
    /// Absolute `input.time` at which `status_message` clears.
    /// `None` means the message is sticky (e.g. the launch auto-save note)
    /// or there is no message at all.
    status_expires_at: Option<f64>,
    palette: ToolPalette,
    exit: Arc<Mutex<EditorExit>>,
}

impl EditorApp {
    /// Uploads `img` as the canvas texture, seeds the status bar with
    /// `status_msg` (if any) as a sticky message, and keeps `exit` as
    /// the one place results are handed back to [`run_editor`].
    fn new(
        ctx: &egui::Context,
        img: RgbaImage,
        status_msg: Option<String>,
        palette: ToolPalette,
        exit: Arc<Mutex<EditorExit>>,
    ) -> Self {
        let size = [img.width() as usize, img.height() as usize];
        let color_image = ColorImage::from_rgba_unmultiplied(size, img.as_raw());
        let texture = ctx.load_texture("editor_image", color_image, TextureOptions::default());
        let status_message = status_msg;

        Self {
            texture,
            original_image: img,
            active_tool: None,
            strokes: Vec::new(),
            current_stroke: None,
            status_message,
            status_expires_at: None,
            palette,
            exit,
        }
    }

    fn set_status(&mut self, ctx: &egui::Context, msg: String) {
        self.status_message = Some(msg);
        self.status_expires_at = Some(ctx.input(|i| i.time) + STATUS_TIMEOUT_SECS);
    }

    fn request_new_capture(&self, ctx: &egui::Context, delay: Duration) {
        self.exit.lock().unwrap().next_capture = Some(delay);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn toggle_tool(&mut self, tool: DrawTool) {
        self.active_tool = if self.active_tool == Some(tool) {
            None
        } else {
            Some(tool)
        };
    }

    fn bake_and_export(&self) -> RgbaImage {
        bake_strokes(&self.original_image, &self.strokes)
    }
}

impl eframe::App for EditorApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        if ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Q)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        if let Some(expires) = self.status_expires_at
            && ctx.input(|i| i.time) > expires
        {
            self.status_message = None;
            self.status_expires_at = None;
        }

        egui::Panel::top("toolbar")
            .frame(
                egui::Frame::new()
                    .inner_margin(8.0)
                    .fill(ctx.style_of(ctx.theme()).visuals.window_fill()),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    let mut palette = self.palette;

                    let new_btn = ui.add_sized([72.0, 34.0], egui::Button::new("New"));
                    if new_btn.clicked() {
                        self.request_new_capture(&ctx, Duration::ZERO);
                        return;
                    }

                    let new_3s_btn = ui.add_sized([72.0, 34.0], egui::Button::new("In 3 s"));
                    if new_3s_btn.clicked() {
                        self.request_new_capture(&ctx, Duration::from_secs(3));
                        return;
                    }

                    let new_5s_btn = ui.add_sized([72.0, 34.0], egui::Button::new("In 5 s"));
                    if new_5s_btn.clicked() {
                        self.request_new_capture(&ctx, Duration::from_secs(5));
                        return;
                    }

                    let pen_btn = ui.add_sized(
                        [72.0, 34.0],
                        egui::Button::selectable(self.active_tool == Some(DrawTool::Pen), "Pen"),
                    );
                    if pen_btn.clicked() {
                        self.toggle_tool(DrawTool::Pen);
                    }
                    egui::color_picker::color_edit_button_srgba(
                        ui,
                        palette.color_mut(DrawTool::Pen),
                        egui::color_picker::Alpha::Opaque,
                    );

                    let hl_btn = ui.add_sized(
                        [104.0, 34.0],
                        egui::Button::selectable(
                            self.active_tool == Some(DrawTool::Highlighter),
                            "Highlighter",
                        ),
                    );
                    if hl_btn.clicked() {
                        self.toggle_tool(DrawTool::Highlighter);
                    }
                    egui::color_picker::color_edit_button_srgba(
                        ui,
                        palette.color_mut(DrawTool::Highlighter),
                        egui::color_picker::Alpha::Opaque,
                    );
                    if palette != self.palette {
                        self.palette = palette;
                        self.exit.lock().unwrap().palette = palette;
                    }

                    let clear_btn = ui.add_sized([72.0, 34.0], egui::Button::new("Clear"));
                    if clear_btn.clicked() {
                        self.strokes.clear();
                        self.current_stroke = None;
                    }

                    ui.separator();

                    let copy_btn = ui.add_sized([78.0, 34.0], egui::Button::new("Copy"));
                    if copy_btn.clicked() {
                        let baked = self.bake_and_export();
                        match copy_to_clipboard(&baked) {
                            Ok(()) => self.set_status(&ctx, "Copied to clipboard!".into()),
                            Err(e) => self.set_status(&ctx, format!("Copy failed: {}", e)),
                        }
                    }

                    let save_btn = ui.add_sized([78.0, 34.0], egui::Button::new("Save"));
                    if save_btn.clicked() {
                        let baked = self.bake_and_export();
                        match save_to_file(&baked) {
                            Ok(path) => self.set_status(&ctx, format!("Saved to {}", path)),
                            Err(e) => self.set_status(&ctx, format!("Save failed: {}", e)),
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(format!("v{}", crate::VERSION))
                                .weak()
                                .small(),
                        );
                    });
                });
            });

        if let Some(msg) = &self.status_message {
            egui::Panel::bottom("status_bar")
                .frame(
                    egui::Frame::new()
                        .inner_margin(6.0)
                        .fill(egui::Color32::from_rgb(0, 120, 255)),
                )
                .show(ui, |ui| {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            egui::RichText::new(msg)
                                .color(egui::Color32::WHITE)
                                .strong(),
                        );
                    });
                });
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(egui::Color32::from_rgb(20, 20, 22)))
            .show(ui, |ui| {
                let available = ui.available_size();
                let img_size = self.texture.size_vec2();
                if !(img_size.x > 0.0 && img_size.y > 0.0 && available.x > 0.0 && available.y > 0.0)
                {
                    return;
                }
                let scale = (available.x / img_size.x)
                    .min(available.y / img_size.y)
                    .min(1.0);
                let scaled = img_size * scale;
                let image_rect = Rect::from_center_size(ui.clip_rect().center(), scaled);

                ui.painter().image(
                    self.texture.id(),
                    image_rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    egui::Color32::WHITE,
                );

                for stroke in &self.strokes {
                    paint_stroke(ui, stroke, image_rect);
                }
                if let Some(stroke) = &self.current_stroke {
                    paint_stroke(ui, stroke, image_rect);
                }

                if let Some(tool) = self.active_tool {
                    let response =
                        ui.interact(image_rect, ui.next_auto_id(), Sense::click_and_drag());

                    if response.drag_started()
                        && let Some(pos) = response.interact_pointer_pos()
                    {
                        let normalized = screen_to_image(pos, image_rect);
                        let color = tool.stroke_color(self.palette.color(tool));
                        let thickness = tool.thickness();
                        self.current_stroke = Some(Stroke {
                            points: vec![normalized],
                            color,
                            thickness,
                        });
                    }

                    if response.dragged()
                        && let Some(stroke) = &mut self.current_stroke
                        && let Some(pos) = response.interact_pointer_pos()
                    {
                        let normalized = screen_to_image(pos, image_rect);
                        stroke.points.push(normalized);
                    }

                    let was_dragging = self.current_stroke.is_some();
                    if was_dragging
                        && !response.dragged()
                        && !response.is_pointer_button_down_on()
                        && let Some(stroke) = self.current_stroke.take()
                        && !stroke.points.is_empty()
                    {
                        self.strokes.push(stroke);
                    }
                }
            });
    }
}

fn screen_to_image(screen_pos: Pos2, image_rect: Rect) -> Pos2 {
    // A collapsed canvas would divide by zero; callers bail out first, but
    // keep the mapping finite regardless (NaN survives `.clamp()`).
    let size = image_rect.size().max(Vec2::splat(1.0));
    Pos2::new(
        ((screen_pos.x - image_rect.min.x) / size.x).clamp(0.0, 1.0),
        ((screen_pos.y - image_rect.min.y) / size.y).clamp(0.0, 1.0),
    )
}

fn paint_stroke(ui: &mut egui::Ui, stroke: &Stroke, image_rect: Rect) {
    if stroke.points.len() == 1 {
        let p = stroke.points[0];
        let center = Pos2::new(
            image_rect.min.x + p.x * image_rect.width(),
            image_rect.min.y + p.y * image_rect.height(),
        );
        ui.painter()
            .circle_filled(center, (stroke.thickness / 2.0).ceil(), stroke.color);
        return;
    }

    let mut points = stroke.points.iter().map(|p| {
        Pos2::new(
            image_rect.min.x + p.x * image_rect.width(),
            image_rect.min.y + p.y * image_rect.height(),
        )
    });

    let Some(mut p1) = points.next() else {
        return;
    };
    let egui_stroke = egui::Stroke::new(stroke.thickness, stroke.color);

    for p2 in points {
        ui.painter().line_segment([p1, p2], egui_stroke);
        p1 = p2;
    }
}

#[cfg(test)]
mod tests {
    use super::screen_to_image;
    use eframe::egui::{Pos2, Rect};

    fn rect(min: Pos2, max: Pos2) -> Rect {
        Rect::from_min_max(min, max)
    }

    #[test]
    fn maps_corners_and_center_of_the_canvas() {
        let r = rect(Pos2::new(10.0, 20.0), Pos2::new(110.0, 120.0));

        assert_eq!(
            screen_to_image(Pos2::new(60.0, 70.0), r),
            Pos2::new(0.5, 0.5)
        );
        assert_eq!(screen_to_image(Pos2::new(10.0, 20.0), r), Pos2::ZERO);
        assert_eq!(
            screen_to_image(Pos2::new(110.0, 120.0), r),
            Pos2::new(1.0, 1.0)
        );
    }

    #[test]
    fn clamps_points_outside_the_canvas() {
        let r = rect(Pos2::new(0.0, 0.0), Pos2::new(100.0, 100.0));

        assert_eq!(
            screen_to_image(Pos2::new(-50.0, 150.0), r),
            Pos2::new(0.0, 1.0)
        );
    }

    #[test]
    fn collapsed_canvas_stays_finite() {
        let r = rect(Pos2::new(5.0, 5.0), Pos2::new(5.0, 5.0));

        let p = screen_to_image(Pos2::new(5.0, 5.0), r);

        assert!(p.x.is_finite() && p.y.is_finite(), "{p:?}");
        assert!((0.0..=1.0).contains(&p.x));
        assert!((0.0..=1.0).contains(&p.y));
    }
}
