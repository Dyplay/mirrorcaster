//! The window: an idle screen while nothing is connected, the mirrored picture otherwise.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, FontId, Key, Rect, RichText, Sense, TextureHandle,
    TextureOptions, Vec2, ViewportCommand, WindowLevel, pos2, vec2,
};
use rust_airplay::Renderer;

use crate::receiver::{Receiver, Settings};
use crate::shared::{ReceiverStatus, Shared, lock};

const BACKGROUND: Color32 = Color32::from_rgb(15, 17, 21);
const ACCENT: Color32 = Color32::from_rgb(76, 141, 255);
const TEXT: Color32 = Color32::from_rgb(236, 238, 242);
const MUTED: Color32 = Color32::from_rgb(140, 147, 160);
const GOOD: Color32 = Color32::from_rgb(72, 199, 142);
const BAD: Color32 = Color32::from_rgb(240, 98, 98);

/// The logo, shown on the idle screen. The same file is the window's icon.
const LOGO: &[u8] = include_bytes!("../assets/icon.png");
/// How large the logo is drawn, in points.
const LOGO_SIZE: f32 = 96.0;

/// The size of the window while nothing is being mirrored.
pub const IDLE_SIZE: [f32; 2] = [520.0, 440.0];

/// Owns the running receiver, and restarts it when its name changes.
pub struct Controller {
    settings: Settings,
    renderer: Arc<dyn Renderer>,
    shared: Arc<Shared>,
    receiver: Receiver,
    /// Where the chosen name is kept between runs.
    name_file: PathBuf,
}

impl Controller {
    pub fn start(
        settings: Settings,
        renderer: Arc<dyn Renderer>,
        shared: Arc<Shared>,
        name_file: PathBuf,
    ) -> Self {
        let receiver = Receiver::start(
            settings.clone(),
            Arc::clone(&renderer),
            Arc::clone(&shared),
        );
        Self {
            settings,
            renderer,
            shared,
            receiver,
            name_file,
        }
    }

    pub fn name(&self) -> &str {
        &self.settings.name
    }

    /// Advertises under a new name, and remembers it for the next run.
    pub fn rename(&mut self, name: String) {
        if name == self.settings.name {
            return;
        }
        if let Err(error) = std::fs::write(&self.name_file, &name) {
            log::warn!("cannot save the name: {error}");
        }
        log::info!("renaming the receiver to \"{name}\"");
        // The old receiver has to release its port and its advertisement first.
        self.receiver.stop();
        self.settings.name = name;
        self.receiver = Receiver::start(
            self.settings.clone(),
            Arc::clone(&self.renderer),
            Arc::clone(&self.shared),
        );
    }

    pub fn stop(&mut self) {
        self.receiver.stop();
    }
}

pub struct MirrorApp {
    shared: Arc<Shared>,
    controller: Arc<Mutex<Controller>>,
    logo: Option<TextureHandle>,
    texture: Option<TextureHandle>,
    video_size: [usize; 2],
    was_active: bool,
    fullscreen: bool,
    on_top: bool,
    show_stats: bool,
    /// The text being edited while the receiver is renamed.
    renaming: Option<String>,
    focus_rename: bool,
    stats: Stats,
}

impl MirrorApp {
    pub fn new(
        context: &eframe::CreationContext<'_>,
        shared: Arc<Shared>,
        controller: Arc<Mutex<Controller>>,
    ) -> Self {
        context.egui_ctx.set_theme(egui::ThemePreference::Dark);
        shared.set_ctx(context.egui_ctx.clone());
        let logo = match eframe::icon_data::from_png_bytes(LOGO) {
            Ok(icon) => Some(context.egui_ctx.load_texture(
                "logo",
                ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                ),
                TextureOptions::LINEAR,
            )),
            Err(error) => {
                log::warn!("cannot read the logo: {error}");
                None
            }
        };
        Self {
            shared,
            controller,
            logo,
            texture: None,
            video_size: [0, 0],
            was_active: false,
            fullscreen: false,
            on_top: false,
            show_stats: false,
            renaming: None,
            focus_rename: false,
            stats: Stats::new(),
        }
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, fullscreen: bool) {
        self.fullscreen = fullscreen;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(fullscreen));
    }

    fn set_on_top(&mut self, ctx: &egui::Context, on_top: bool) {
        self.on_top = on_top;
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(if on_top {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        }));
    }

    /// Sizes the window to the picture, as large as fits comfortably on the monitor.
    fn fit_window(&self, ctx: &egui::Context) {
        let [width, height] = self.video_size;
        if width == 0 || height == 0 || self.fullscreen {
            return;
        }
        let (maximized, monitor) =
            ctx.input(|input| (input.viewport().maximized, input.viewport().monitor_size));
        if maximized == Some(true) {
            return;
        }
        let scale = ctx.pixels_per_point().max(0.1);
        let native = vec2(width as f32, height as f32) / scale;
        let limit = monitor.unwrap_or(vec2(1920.0, 1080.0)) * vec2(0.9, 0.82);
        let fit = (limit.x / native.x).min(limit.y / native.y).min(1.0);
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(native * fit));
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (toggle_fullscreen, escape, toggle_top, toggle_stats) = ctx.input(|input| {
            (
                input.key_pressed(Key::F11) || input.key_pressed(Key::F),
                input.key_pressed(Key::Escape),
                input.key_pressed(Key::T),
                input.key_pressed(Key::I),
            )
        });
        if toggle_fullscreen {
            self.set_fullscreen(ctx, !self.fullscreen);
        } else if escape && self.fullscreen {
            self.set_fullscreen(ctx, false);
        }
        if toggle_top {
            self.set_on_top(ctx, !self.on_top);
        }
        if toggle_stats {
            self.show_stats = !self.show_stats;
        }
    }

    fn take_picture(&mut self, ctx: &egui::Context) {
        let Some(picture) = lock(&self.shared.picture).take() else {
            return;
        };
        let size = [picture.width, picture.height];
        let image = egui::ColorImage::new(size, picture.pixels);
        match &mut self.texture {
            Some(texture) => texture.set(image, TextureOptions::LINEAR),
            None => self.texture = Some(ctx.load_texture("mirror", image, TextureOptions::LINEAR)),
        }
        self.stats.shown();
        if size != self.video_size {
            self.video_size = size;
            self.fit_window(ctx);
        }
    }

    fn menu(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut fullscreen = self.fullscreen;
        if ui.checkbox(&mut fullscreen, "Fullscreen  (F11)").clicked() {
            self.set_fullscreen(&ctx, fullscreen);
            ui.close();
        }
        let mut on_top = self.on_top;
        if ui.checkbox(&mut on_top, "Always on top  (T)").clicked() {
            self.set_on_top(&ctx, on_top);
            ui.close();
        }
        if ui.checkbox(&mut self.show_stats, "Statistics  (I)").clicked() {
            ui.close();
        }
        if self.texture.is_some() && ui.button("Fit window to picture").clicked() {
            self.fit_window(&ctx);
            ui.close();
        }
    }

    fn draw_video(&mut self, ui: &mut egui::Ui, texture: &TextureHandle) {
        let area = ui.max_rect();
        let size = texture.resolution_vec2();
        let scale = (area.width() / size.x).min(area.height() / size.y);
        let picture = Rect::from_center_size(area.center(), size * scale);
        ui.painter().image(
            texture.id(),
            picture,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );

        let response = ui.interact(area, ui.scope_id().with("video"), Sense::click());
        if response.double_clicked() {
            let ctx = ui.ctx().clone();
            self.set_fullscreen(&ctx, !self.fullscreen);
        }
        response.context_menu(|ui| self.menu(ui));

        if self.show_stats {
            let text = format!(
                "{}x{}   {:.0} fps",
                self.video_size[0],
                self.video_size[1],
                self.stats.rate()
            );
            let font = FontId::monospace(13.0);
            let galley = ui.painter().layout_no_wrap(text, font, TEXT);
            let origin = area.min + vec2(10.0, 10.0);
            let backdrop = Rect::from_min_size(origin, galley.size()).expand(6.0);
            ui.painter()
                .rect_filled(backdrop, CornerRadius::same(6), Color32::from_black_alpha(170));
            ui.painter().galley(origin, galley, TEXT);
        }
    }

    fn draw_idle(&mut self, ui: &mut egui::Ui) {
        let area = ui.max_rect();
        let response = ui.interact(area, ui.scope_id().with("idle"), Sense::click());
        response.context_menu(|ui| self.menu(ui));

        let name = lock(&self.controller).name().to_owned();
        let status = self.shared.status();
        let audio_only = self.shared.audio_active.load(Ordering::Relaxed);
        let connecting = self.shared.video_active.load(Ordering::Relaxed);

        ui.vertical_centered(|ui| {
            ui.add_space((area.height() * 0.5 - 190.0).max(16.0));

            let (art, _) = ui.allocate_exact_size(Vec2::splat(LOGO_SIZE), Sense::hover());
            if let Some(logo) = &self.logo {
                ui.painter().image(
                    logo.id(),
                    art,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            ui.add_space(26.0);

            ui.label(RichText::new(&name).size(28.0).strong().color(TEXT));
            ui.add_space(6.0);

            let (dot, line) = match &status {
                _ if connecting => (ACCENT, "Connecting…".to_owned()),
                _ if audio_only => (ACCENT, "Playing audio from your device".to_owned()),
                ReceiverStatus::Starting => (MUTED, "Starting…".to_owned()),
                ReceiverStatus::Listening => (GOOD, "Ready to mirror".to_owned()),
                ReceiverStatus::Failed(reason) => (BAD, format!("Could not start: {reason}")),
            };
            ui.label(RichText::new(format!("●  {line}")).size(15.0).color(dot));
            ui.add_space(20.0);

            ui.label(
                RichText::new(
                    "On your iPhone or iPad, open Control Center,\n\
                     tap Screen Mirroring, then choose this computer.",
                )
                .size(14.0)
                .color(MUTED),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new("Both devices have to be on the same network.")
                    .size(12.5)
                    .color(MUTED),
            );
            let addresses = self.shared.addresses();
            if !addresses.is_empty() {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("This computer: {}", addresses.join(", ")))
                        .size(12.5)
                        .color(MUTED),
                );
            }
            ui.add_space(18.0);

            self.draw_rename(ui, &name);
        });
    }

    fn draw_rename(&mut self, ui: &mut egui::Ui, current: &str) {
        let Some(text) = &mut self.renaming else {
            if ui
                .link(RichText::new("Rename this computer…").size(13.0))
                .clicked()
            {
                self.renaming = Some(current.to_owned());
                self.focus_rename = true;
            }
            return;
        };

        let mut save = false;
        let mut cancel = false;
        // A fixed-width row, so `vertical_centered` can centre it.
        ui.allocate_ui_with_layout(
            vec2(330.0, 26.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(text)
                        .desired_width(200.0)
                        .hint_text("Name"),
                );
                if self.focus_rename {
                    edit.request_focus();
                    self.focus_rename = false;
                }
                if edit.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                    save = true;
                }
                if ui.button("Save").clicked() {
                    save = true;
                }
                if ui.button("Cancel").clicked() || ui.input(|input| input.key_pressed(Key::Escape))
                {
                    cancel = true;
                }
            },
        );

        if save {
            let name = text.trim().to_owned();
            self.renaming = None;
            if !name.is_empty() {
                lock(&self.controller).rename(name);
            }
        } else if cancel {
            self.renaming = None;
        }
    }
}

impl eframe::App for MirrorApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let active = self.shared.video_active.load(Ordering::Relaxed);

        self.take_picture(&ctx);
        if !active && self.was_active {
            // The session ended: back to the idle screen and its window size.
            self.texture = None;
            self.video_size = [0, 0];
            if self.fullscreen {
                self.set_fullscreen(&ctx, false);
            }
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::from(IDLE_SIZE)));
        }
        self.was_active = active;
        self.handle_keys(&ctx);

        let showing_video = active && self.texture.is_some();
        let fill = if showing_video {
            Color32::BLACK
        } else {
            BACKGROUND
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(fill))
            .show(ui, |ui| match self.texture.clone() {
                Some(texture) if active => self.draw_video(ui, &texture),
                _ => self.draw_idle(ui),
            });

        if !showing_video {
            // The status line changes without any input, so look again now and then.
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
}

/// Counts pictures shown, for the statistics overlay.
struct Stats {
    since: Instant,
    count: u32,
    rate: f32,
}

impl Stats {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            count: 0,
            rate: 0.0,
        }
    }

    fn shown(&mut self) {
        self.count += 1;
        let elapsed = self.since.elapsed();
        if elapsed >= Duration::from_secs(1) {
            self.rate = self.count as f32 / elapsed.as_secs_f32();
            self.count = 0;
            self.since = Instant::now();
        }
    }

    fn rate(&self) -> f32 {
        // No picture for a while means the rate measured earlier is stale.
        if self.since.elapsed() > Duration::from_secs(2) {
            0.0
        } else {
            self.rate
        }
    }
}
