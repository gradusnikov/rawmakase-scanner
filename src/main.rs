#![cfg_attr(windows, windows_subsystem = "windows")]
mod capture;
mod dng;
#[cfg(all(windows, target_arch = "x86_64"))]
mod plustek;
mod preview;
mod settings;
#[cfg(windows)]
mod wia;

#[cfg(any(test, windows))]
fn is_8300(pnp: &str, name: &str, desc: &str) -> bool {
    let pnp = pnp.to_ascii_lowercase();
    if pnp.contains("vid_") {
        return pnp.contains("vid_07b3&pid_181f");
    }
    [name, desc].iter().any(|s| {
        let id = s.to_ascii_lowercase().replace(' ', "");
        id == "filmscanner(a2k)" || id.contains("opticfilm8300i")
    })
}

#[cfg(any(test, windows))]
fn common_resolutions(xs: &[u32], ys: &[u32]) -> Vec<u32> {
    let ys: std::collections::BTreeSet<_> = ys.iter().copied().collect();
    let mut dpis: Vec<_> = xs
        .iter()
        .copied()
        .filter(|v| (100..=7200).contains(v) && ys.contains(v))
        .collect();
    dpis.sort_unstable();
    dpis.dedup();
    if dpis.len() > 25 {
        let standard = [150, 300, 600, 900, 1200, 1800, 2400, 3600, 7200];
        let endpoints = [dpis[0], dpis[dpis.len() - 1]];
        dpis.retain(|v| standard.contains(v) || endpoints.contains(v));
    }
    dpis
}

use anyhow::{Context, Result};
use capture::{Capabilities, Format, Job, Preset, Progress, ResultFrame};
use eframe::egui::{self, Color32, RichText, Ui, vec2};
use rawmakase_scanner::{Library, Negative, Receipt};
use settings::{Preferences, Settings, settings_path};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::Ordering, mpsc};
use std::time::Duration;

const ACCENT: Color32 = Color32::from_rgb(255, 180, 103);
const MUTED: Color32 = Color32::from_rgb(168, 175, 184);

fn editor_dialog() -> rfd::FileDialog {
    let dialog = rfd::FileDialog::new().set_title("Choose RAWmakase");
    #[cfg(windows)]
    let dialog = dialog.add_filter("RAWmakase", &["exe"]);
    dialog
}

fn open_editor(exe: &Path, path: &Path) -> Result<()> {
    anyhow::ensure!(exe.is_file(), "Choose the RAWmakase executable.");
    std::process::Command::new(exe)
        .arg(path)
        .spawn()
        .context("Cannot start RAWmakase")?;
    Ok(())
}

enum Event {
    Found(Capabilities),
    Scanned(ResultFrame, Option<Result<Library>>),
    Added(String),
}

struct Work {
    rx: mpsc::Receiver<Result<Event>>,
    progress: Arc<Progress>,
    label: String,
}

struct App {
    preferences: Option<Preferences>,
    settings: Settings,
    demo: bool,
    #[cfg(windows)]
    usbscan: bool,
    device: Option<Capabilities>,
    work: Option<Work>,
    close_after_scan: bool,
    status: String,
    error: bool,
    preview: Option<preview::Preview>,
    texture: Option<egui::TextureHandle>,
    caption: String,
    last: Option<(PathBuf, Negative)>,
    importing: bool,
}

impl App {
    fn new(settings: Settings, demo: bool) -> Self {
        #[cfg(windows)]
        let usbscan = settings.use_direct_usb();
        Self {
            preferences: None,
            demo: demo || settings.demo,
            #[cfg(windows)]
            usbscan,
            settings,
            device: None,
            work: None,
            close_after_scan: false,
            status: String::new(),
            error: false,
            preview: None,
            texture: None,
            caption: String::new(),
            last: None,
            importing: false,
        }
    }

    fn start(
        &mut self,
        label: String,
        action: impl FnOnce(Arc<Progress>) -> Result<Event> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let progress = Arc::new(Progress::default());
        let worker_progress = progress.clone();
        self.error = false;
        match std::thread::Builder::new()
            .name("scanner".into())
            .spawn(move || {
                let _ = tx.send(action(worker_progress));
            }) {
            Ok(_) => {
                self.work = Some(Work {
                    rx,
                    progress,
                    label,
                })
            }
            Err(e) => self.fail(e.to_string()),
        }
    }

    fn detect(&mut self) {
        self.device = None;
        self.preview = None;
        self.texture = None;
        self.last = None;
        let demo = self.demo;
        #[cfg(windows)]
        let usbscan = self.usbscan;
        self.start("Checking scanner".into(), move |_| {
            #[cfg(windows)]
            if usbscan && !demo {
                return Ok(Event::Found(capture::probe_direct()?));
            }
            Ok(Event::Found(capture::probe(demo)?))
        });
    }

    fn scan(&mut self, preview: bool) {
        let Some(device) = &self.device else { return };
        let s = &self.settings;
        let (format, bits, dpi) = s.mode(Some(device));
        let job = Job {
            preset: s.preset.for_scan(device, preview, dpi),
            dpi: if preview { device.preview_dpi() } else { dpi },
            bits: if preview && bits != 16 && device.depths.contains(&24) {
                24
            } else {
                bits
            },
            backend: device.backend,
            compress_tiff: s.compress_tiff,
            output: (!preview).then(|| (s.folder.clone(), format)),
        };
        let link = !preview && s.add_to_library;
        let verb = if preview {
            "Previewing"
        } else if job.preset == Preset::Archive {
            "Archive · Keep the holder still"
        } else if job.preset == Preset::Quality {
            "Quality · Keep the holder still"
        } else if format.infrared() {
            "Scanning IR + RGB · Keep the holder still"
        } else {
            "Scanning"
        };
        self.start(format!("{verb} at {} dpi", job.dpi), move |progress| {
            // Bind the catalog before the motor starts. Even a failed
            // connection must not cost the user the scan.
            let library = link.then(Library::connected);
            Ok(Event::Scanned(capture::run(&job, progress)?, library))
        });
    }

    fn add_last(&mut self, library: Result<Library>) {
        let Some((path, film)) = self.last.clone() else {
            return;
        };
        let show = self.settings.auto_open;
        let negative = self.settings.auto_negative.then_some(film);
        self.start("Adding scan to RAWmakase…".into(), move |_| {
            let name = path.file_name().unwrap().to_string_lossy();
            let saved = || format!("Saved {name}. Library import failed");
            let library = library.with_context(saved)?;
            let receipt = library.add(&path, show, negative).with_context(saved)?;
            let action = match receipt {
                Receipt::Added(_) => {
                    return Ok(Event::Added(format!(
                        "{name} in RAWmakase · {}",
                        library.catalog
                    )));
                }
                Receipt::Negative {
                    converting: None, ..
                } => "Imported only · Update RAWmakase for auto inversion",
                Receipt::Negative {
                    converting: Some(0),
                    ..
                } => "In library · No new conversion started",
                Receipt::Negative { .. } => "In library · Negative conversion requested",
            };
            Ok(Event::Added(format!("{name} · {action}")))
        });
        self.importing = self.work.is_some();
    }

    fn fail(&mut self, message: String) {
        self.status = message;
        self.error = true;
    }

    fn open_last(&mut self) {
        if let Some((path, _)) = self.last.as_ref() {
            match open_editor(&self.settings.editor, path) {
                Ok(()) => {
                    self.error = false;
                    self.status = format!(
                        "Sent {} to RAWmakase",
                        path.file_name().unwrap().to_string_lossy()
                    )
                }
                Err(e) => self.fail(format!("Saved {}. {e:#}", path.display())),
            }
        }
    }

    fn refresh_preview(&mut self, ctx: &egui::Context) {
        let Some(preview) = &self.preview else {
            return;
        };
        let pixels = preview.render(self.settings.preview);
        let image = egui::ColorImage::from_rgb(
            [pixels.width() as usize, pixels.height() as usize],
            pixels.as_raw(),
        );
        self.texture = Some(ctx.load_texture("film", image, egui::TextureOptions::LINEAR));
    }

    fn scanning(&self) -> bool {
        self.device.is_some() && self.work.is_some() && !self.importing
    }

    // Handle close in logic, which also runs when the window is hidden.
    // Keep polling on the UI thread until the worker has released the device.
    fn update_work(&mut self, ctx: &egui::Context) {
        let close = ctx.input(|i| i.viewport().close_requested());
        if self.scanning() && (close || ctx.input(|i| i.key_pressed(egui::Key::Escape))) {
            self.close_after_scan |= close;
            if let Some(work) = &self.work {
                work.progress.cancel.store(true, Ordering::Relaxed);
            }
        }
        self.poll(ctx);
        if self.close_after_scan {
            if close && (self.work.is_some() || self.error) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            if self.work.is_none() {
                self.close_after_scan = false;
                // Leave a parking or USB error visible so the user knows
                // the scanner may need a power cycle.
                if !self.error && !close {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(work) = &self.work else { return };
        let result = match work.rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            Err(_) => Err(anyhow::anyhow!("The scanner worker stopped unexpectedly.")),
        };
        self.work = None;
        self.importing = false;
        match result {
            Err(e) if e.is::<capture::Cancelled>() => {
                self.status = "Scan cancelled · No file saved".into();
                self.error = false;
            }
            Err(e) => self.fail(format!("{e:#}")),
            Ok(Event::Added(status)) => self.status = status,
            Ok(Event::Found(device)) => {
                self.status = if self.demo {
                    "Demo uses a test image. No USB access.".into()
                } else if device.direct_usb() {
                    "Experimental USB · Start with a preview.".into()
                } else if !device.depths.contains(&48) {
                    "Ready · WIA offers 24-bit RGB only.".into()
                } else {
                    "Ready · Insert a frame and select Preview.".into()
                };
                self.device = Some(device);
            }
            Ok(Event::Scanned(frame, library)) => {
                let (w, h) = frame.size;
                self.preview = Some(frame.preview);
                self.refresh_preview(ctx);
                self.caption = format!("{w} × {h} px{}", frame.pass_summary);
                if let Some(path) = frame.path {
                    self.status = format!("Saved {}", path.display());
                    let film = if self.settings.mode(self.device.as_ref()).1 == 16 {
                        Negative::Bw
                    } else {
                        Negative::Color
                    };
                    self.last = Some((path, film));
                    if let Some(library) = library {
                        self.add_last(library);
                    } else if self.settings.auto_open {
                        self.open_last();
                    }
                } else {
                    self.status = "Preview only · No file saved".into();
                }
            }
        }
    }

    fn controls(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 8.;
        ui.spacing_mut().interact_size.y = 30.;
        ui.add_enabled_ui(self.work.is_none(), |ui| {
            ui.label(RichText::new("Plustek 8300i").size(21.).strong());
            ui.horizontal(|ui| {
                let switch = ui.checkbox(&mut self.demo, "Demo").changed();
                if switch { self.settings.demo = self.demo; }
                #[cfg(windows)]
                let switch = {
                    let changed = ui.add_enabled(!self.demo, egui::Checkbox::new(&mut self.usbscan, "Direct USB"))
                        .on_hover_text("Use Microsoft USBScan without Plustek ScanAPI or WIA. This choice is saved.")
                        .changed();
                    if changed {
                        self.settings.windows_direct_usb = Some(self.usbscan);
                    }
                    changed || switch
                };
                if ui.button("Refresh").clicked() || switch {
                    self.detect();
                }
            });
            if let Some(device) = &self.device {
                ui.label(RichText::new(&device.name).color(MUTED));
            } else {
                ui.label(RichText::new("Scanner connection").color(MUTED));
            }
            ui.add_space(3.);
            ui.separator();
            let ready = self.device.is_some();
            let s = &mut self.settings;
            let (selected, depth, dpi) = s.mode(self.device.as_ref());
            ui.add_enabled_ui(ready, |ui| {
                ui.label("Format");
                egui::ComboBox::from_id_salt("format")
                    .width(ui.available_width())
                    .selected_text(format_label(selected, depth))
                    .show_ui(ui, |ui| {
                        if let Some(device) = &self.device {
                            for format in [Format::TiffIr, Format::Tiff, Format::DngIr, Format::Dng] {
                                for &bits in &device.depths {
                                    if !device.supports(format, bits) {
                                        continue;
                                    }
                                    if ui
                                        .selectable_label(
                                            (selected, depth) == (format, bits),
                                            format_label(format, bits),
                                        )
                                        .clicked()
                                    {
                                        s.bits = bits;
                                        s.format = format;
                                    }
                                }
                            }
                        }
                    });
                if !selected.dng() {
                    ui.checkbox(&mut s.compress_tiff, "Lossless TIFF compression")
                        .on_hover_text("Deflate compression takes extra time and preserves every sample. Clear for uncompressed TIFF.");
                } else if selected.infrared() {
                    ui.label(RichText::new("IR needs DNG support in RAWmakase.").color(MUTED));
                }
                ui.label("Resolution");
                egui::ComboBox::from_id_salt("resolution")
                    .width(ui.available_width())
                    .selected_text(format!("{dpi} dpi"))
                    .show_ui(ui, |ui| {
                        if let Some(device) = &self.device {
                            for &choice in &device.resolutions {
                                if ui.selectable_label(choice == dpi, format!("{choice} dpi")).clicked() {
                                    s.dpi = choice;
                                }
                            }
                        }
                    });
                if let Some(device) = self.device.as_ref().filter(|d| d.direct_usb()) {
                    let active = s.preset.for_scan(device, false, dpi);
                    ui.horizontal(|ui| {
                        for (choice, label, tip) in [
                            (Preset::Fast, "Fast", "One RGB pass. Previews always use Fast."),
                            (Preset::Quality, "Quality", "Two RGB passes. Boost weaker channels on the second pass and average aligned samples."),
                            (Preset::Archive, "Archive", "Quality plus a 4× exposure for dense film. Requires 1200 or 3600 dpi."),
                        ] {
                            ui.add_enabled_ui(choice.available(dpi), |ui| {
                                let response = ui.selectable_label(active == choice, label)
                                    .on_hover_text(tip).on_disabled_hover_text(tip);
                                if response.clicked() { s.preset = choice; }
                            });
                        }
                    });
                    if active != s.preset {
                        ui.colored_label(MUTED, "Archive needs 1200 or 3600 dpi.");
                    }
                }
            });
            ui.add_space(4.);
            ui.label("Save to");
            let folder = s.folder.to_string_lossy();
            if ui
                .add_sized(
                    [ui.available_width(), 32.],
                    egui::Button::new(folder.as_ref()).truncate(),
                )
                .on_hover_text(folder.as_ref())
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .set_title("Choose scan folder")
                    .pick_folder()
            {
                s.folder = path;
            }
            ui.checkbox(&mut s.add_to_library, "Add to RAWmakase library")
                .on_hover_text("Install the included scanner source in RAWmakase, then enable it for your open catalog.");
            let action = if s.add_to_library { "Show added scan" } else { "Open scans in RAWmakase" };
            ui.checkbox(&mut s.auto_open, action);
            if s.add_to_library {
                ui.checkbox(&mut s.auto_negative, "Invert + level on import")
                    .on_hover_text("Ask RAWmakase to invert and apply Auto Levels to new imports. Requires editor support. Monochrome uses B&W, RGB uses Color. Leave off for slides.");
                match Library::connected() {
                    Ok(target) => ui.colored_label(MUTED, format!("Catalog · {}", target.catalog)),
                    Err(e) => ui.colored_label(ACCENT, e.to_string()),
                };
                ui.ctx().request_repaint_after(Duration::from_secs(2));
            } else {
                let label = if s.editor.is_file() {
                    "Change RAWmakase location…"
                } else {
                    "Locate RAWmakase…"
                };
                if ui
                    .link(label)
                    .on_hover_text(s.editor.display().to_string())
                    .clicked()
                    && let Some(path) = editor_dialog().pick_file()
                {
                    s.editor = path;
                }
            }
            ui.add_space(10.);
            ui.add_enabled_ui(ready, |ui| {
                let preview_label = self
                    .device
                    .as_ref()
                    .map(|d| format!("Preview · {} dpi", d.preview_dpi()))
                    .unwrap_or("Preview".into());
                if ui
                    .add_sized(
                        [ui.available_width(), 36.],
                        egui::Button::new(preview_label),
                    )
                    .clicked()
                {
                    self.scan(true);
                }
                let text = if self.demo {
                    "Save demo frame".to_owned()
                } else if let Some(device) = self.device.as_ref().filter(|d| d.direct_usb()) {
                    let (format, _, dpi) = self.settings.mode(Some(device));
                    let rgb_passes = match self.settings.preset.for_scan(device, false, dpi) {
                        Preset::Fast => 1,
                        Preset::Quality => 2,
                        Preset::Archive => 3,
                    };
                    let count = rgb_passes + u32::from(format.infrared());
                    if count == 1 { "Scan frame".to_owned() } else { format!("Scan frame · {count} passes") }
                } else {
                    "Scan frame".to_owned()
                };
                if ui
                    .add_sized(
                        [ui.available_width(), 40.],
                        egui::Button::new(RichText::new(text).color(Color32::BLACK).strong())
                            .fill(ACCENT),
                    )
                    .clicked()
                {
                    self.scan(false);
                }
            });
        });
    }

    fn draw(&mut self, ui: &mut Ui) {
        egui::Panel::bottom("status")
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .inner_margin(14)
                    .fill(Color32::from_gray(34)),
            )
            .show(ui, |ui| {
                if let Some(prefs) = &mut self.preferences
                    && let Some(message) = &prefs.warning
                {
                    let retry = prefs.unsaved;
                    let clicked = ui
                        .horizontal(|ui| {
                            ui.colored_label(ACCENT, message);
                            ui.button(if retry { "Retry" } else { "Dismiss" }).clicked()
                        })
                        .inner;
                    if clicked {
                        if retry {
                            prefs.save();
                        } else {
                            prefs.warning = None;
                        }
                    }
                }
                if let Some(work) = &self.work {
                    let pct = work.progress.percent.load(Ordering::Relaxed);
                    // Pin cancellation outside the scrollable settings.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.scanning() {
                            let stopping = work.progress.cancel.load(Ordering::Relaxed);
                            let text = if stopping {
                                "Cancelling…"
                            } else {
                                "Cancel scan"
                            };
                            let button = egui::Button::new(
                                RichText::new(text).strong().color(Color32::BLACK),
                            )
                            .fill(ACCENT)
                            .min_size(vec2(124., 34.));
                            if ui
                                .add_enabled(!stopping, button)
                                .on_hover_text("Cancel scan (Esc)")
                                .clicked()
                            {
                                work.progress.cancel.store(true, Ordering::Relaxed);
                            }
                        }
                        ui.allocate_ui_with_layout(
                            vec2(ui.available_width(), 34.),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spinner();
                                if work.progress.cancel.load(Ordering::Relaxed) {
                                    let message = if pct == 100 {
                                        "Discarding frame…".to_owned()
                                    } else if self
                                        .device
                                        .as_ref()
                                        .is_some_and(Capabilities::direct_usb)
                                    {
                                        format!("Waiting for scanner to return home · {pct}%")
                                    } else {
                                        "Stopping scan…".to_owned()
                                    };
                                    if self.close_after_scan {
                                        ui.label(format!("Closing · {message}"));
                                    } else {
                                        ui.label(message);
                                    }
                                } else if pct == 100 {
                                    ui.label("Saving frame…");
                                } else if pct > 0 {
                                    ui.label(format!("{} · {pct}%", work.label));
                                } else {
                                    ui.label(&work.label);
                                }
                            },
                        );
                    });
                } else {
                    ui.colored_label(
                        if self.error {
                            ACCENT
                        } else {
                            Color32::LIGHT_GRAY
                        },
                        &self.status,
                    );
                }
            });
        egui::Panel::right("controls")
            .resizable(false)
            .exact_size(286.)
            .frame(
                egui::Frame::new()
                    .inner_margin(20)
                    .fill(Color32::from_rgb(38, 40, 44)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.controls(ui));
            });
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .inner_margin(20)
                    .fill(Color32::from_rgb(20, 21, 23)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Frame preview").size(16.).strong());
                    if self.texture.is_some() && ui.available_width() >= 350. {
                        ui.add_sized([ui.available_width()-225.,20.],
                            egui::Label::new(RichText::new(&self.caption).color(MUTED)).truncate().halign(egui::Align::Min));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let view = &mut self.settings.preview;
                        let levels = ui.checkbox(&mut view.auto_levels, "Auto Levels")
                            .on_hover_text("Adjust preview contrast and color per channel. Saved files stay unchanged.");
                        let invert = ui.checkbox(&mut view.invert, "Invert negative")
                            .on_hover_text("Show a positive preview. Enable Auto Levels to compensate for the orange mask.");
                        if invert.changed() || levels.changed() {
                            self.refresh_preview(ui.ctx());
                        }
                    });
                });
                let rect = ui.available_rect_before_wrap().shrink2(vec2(0., 36.));
                if let Some(texture) = &self.texture {
                    let dims = texture.size_vec2();
                    let scale = (rect.size() / dims).min_elem();
                    ui.put(
                        egui::Rect::from_center_size(rect.center(), dims * scale),
                        egui::Image::new(texture).fit_to_exact_size(dims * scale),
                    );
                } else {
                    let painter = ui.painter();
                    let size = (rect.width() / 1.5).min(rect.height()) * 0.85;
                    let outline =
                        egui::Rect::from_center_size(rect.center(), vec2(size * 1.5, size));
                    painter.rect_stroke(
                        outline,
                        5.,
                        (1., Color32::from_gray(66)),
                        egui::StrokeKind::Inside,
                    );
                    painter.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        if self.device.is_some() {
                            "Select Preview to check framing"
                        } else {
                            "No preview yet"
                        },
                        egui::FontId::proportional(15.),
                        MUTED,
                    );
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    if let Some((last, _)) = &self.last {
                        let name = last.file_name().unwrap().to_string_lossy();
                        let label = if self.settings.add_to_library {
                            format!("Add {name} to library")
                        } else {
                            format!("Open {name} in RAWmakase")
                        };
                        if ui
                            .add_enabled(self.work.is_none(), egui::Link::new(label))
                            .on_hover_text(last.display().to_string())
                            .clicked()
                        {
                            if self.settings.add_to_library {
                                self.add_last(Library::connected());
                            } else {
                                self.open_last();
                            }
                        }
                    } else {
                        ui.colored_label(
                            MUTED,
                            "Preview adjustments leave saved scans unchanged.",
                        );
                    }
                });
            });
        if let Some(prefs) = &mut self.preferences {
            prefs.changed(&self.settings);
        }
    }
}

fn format_label(format: Format, bits: u32) -> String {
    let name = if format.dng() { "DNG" } else { "TIFF" };
    if format.infrared() {
        return format!("{name} · 64-bit RGB + IR");
    }
    format!(
        "{name} · {bits}-bit {}",
        if bits == 16 { "Monochrome" } else { "RGB" }
    )
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.update_work(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.draw(ui);
        if self.work.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        if let Some(prefs) = &mut self.preferences
            && prefs.unsaved
        {
            prefs.save();
        }
    }
}

fn main() -> eframe::Result {
    #[cfg(target_os = "linux")]
    if std::env::args_os().any(|a| a == "--probe") {
        match capture::probe(false) {
            Ok(device) => println!("{} · USB access OK. No scan started.", device.name),
            Err(error) => {
                eprintln!("{error:#}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    let prefs = Preferences::open(settings_path());
    let mut app = App::new(prefs.settings(), std::env::args_os().any(|a| a == "--demo"));
    #[cfg(windows)]
    {
        app.usbscan |= std::env::args_os().any(|a| a == "--usbscan");
    }
    app.preferences = Some(prefs);
    app.detect();
    let viewport = egui::ViewportBuilder::default()
        .with_icon(
            eframe::icon_data::from_png_bytes(include_bytes!("../assets/scanner.png"))
                .expect("bundled scanner icon"),
        )
        .with_inner_size([1010., 660.])
        .with_min_inner_size([765., 560.]);
    eframe::run_native(
        "RAWmakase Scanner",
        eframe::NativeOptions {
            viewport,
            ..Default::default()
        },
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_filter_and_supported_resolutions() {
        assert!(is_8300("USB\\VID_07B3&PID_181F\\1", "", ""));
        assert!(is_8300("", "Film Scanner(A2K)", ""));
        assert!(is_8300("", "", "Plustek OpticFilm 8300i SE"));
        assert!(!is_8300("USB\\VID_07B3&PID_1825", "Film Scanner(A2K)", ""));
        assert!(!is_8300("", "Brother", "Scanner"));
        assert_eq!(
            common_resolutions(&[3600, 2400, 600, 0, 600], &[600, 3600, 7200]),
            vec![600, 3600]
        );
    }

    #[test]
    fn cancel_stays_visible_at_minimum_size_and_keeps_window_open() -> Result<()> {
        use egui_kittest::{Harness, kittest::Queryable};
        let mut app = App::new(Settings::default(), true);
        app.device = Some(capture::probe(true)?);
        let (tx, rx) = mpsc::channel();
        let progress = Arc::new(Progress::default());
        app.work = Some(Work {
            rx,
            progress: progress.clone(),
            label: "Scanning IR + RGB · Keep the holder still at 3600 dpi".into(),
        });
        let mut harness = Harness::builder()
            .with_size(vec2(765., 560.))
            .build_ui_state(
                |ui, app: &mut App| {
                    app.update_work(ui.ctx());
                    app.draw(ui)
                },
                app,
            );
        harness.run_steps(3);
        harness.get_by_label("Cancel scan").click();
        harness.run_steps(3);
        assert!(progress.cancel.load(Ordering::Relaxed));
        assert!(!harness.state().close_after_scan);
        assert!(harness.state().scanning());
        tx.send(Err(capture::Cancelled.into())).unwrap();
        harness.run_steps(3);
        assert!(!harness.state().scanning());
        assert!(!harness.state().error);
        assert!(harness.state().status.contains("cancelled"));
        Ok(())
    }

    #[test]
    fn close_waits_for_worker_and_keeps_parking_errors_visible() -> Result<()> {
        use egui::{ViewportCommand, ViewportId};
        for failed in [false, true] {
            let mut app = App::new(Settings::default(), true);
            app.device = Some(capture::probe(true)?);
            let (tx, rx) = mpsc::channel();
            let progress = Arc::new(Progress::default());
            app.work = Some(Work {
                rx,
                progress: progress.clone(),
                label: "Previewing".into(),
            });
            let ctx = egui::Context::default();
            let mut input = egui::RawInput::default();
            input
                .viewports
                .get_mut(&ViewportId::ROOT)
                .unwrap()
                .events
                .push(egui::ViewportEvent::Close);
            for _ in 0..2 {
                let out = ctx.run_logic(&input, |ctx| app.update_work(ctx));
                assert!(
                    out.viewport_commands[&ViewportId::ROOT]
                        .contains(&ViewportCommand::CancelClose)
                );
                assert!(progress.cancel.load(Ordering::Relaxed));
                assert!(app.scanning() && app.close_after_scan);
            }
            tx.send(Err(if failed {
                anyhow::anyhow!("Could not park")
            } else {
                capture::Cancelled.into()
            }))
            .unwrap();
            let out = ctx.run_logic(&egui::RawInput::default(), |ctx| app.update_work(ctx));
            let close = out
                .viewport_commands
                .get(&ViewportId::ROOT)
                .is_some_and(|c| c.contains(&ViewportCommand::Close));
            assert_eq!(close, !failed);
            assert_eq!(app.error, failed);
            assert!(!app.close_after_scan && !app.scanning());
        }
        Ok(())
    }

    #[test]
    fn disconnected_worker_clears_busy() {
        let mut app = App::new(Settings::default(), true);
        app.work = Some(Work {
            rx: mpsc::channel().1,
            progress: Arc::default(),
            label: String::new(),
        });
        app.poll(&egui::Context::default());
        assert!(app.work.is_none() && app.error);
    }

    #[test]
    fn failed_launch_keeps_the_saved_frame_available() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let settings = Settings {
            folder: dir.path().into(),
            editor: dir.path().join("missing editor.exe"),
            dpi: 600,
            ..Default::default()
        };
        let mut app = App::new(settings, true);
        app.device = Some(capture::probe(true)?);
        app.scan(false);
        let ctx = egui::Context::default();
        let started = std::time::Instant::now();
        while app.work.is_some() && started.elapsed() < Duration::from_secs(10) {
            app.poll(&ctx);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.work.is_none() && app.error);
        assert!(app.last.as_ref().unwrap().0.is_file());
        assert!(app.status.contains("Demo-0001.tif"));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn editor_gets_one_absolute_path_even_with_spaces() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let exe = dir.path().join("mock editor");
        let scan = dir.path().join("roll 1 & 2.tif");
        std::fs::write(&exe, "#!/bin/sh\n[ \"$#\" = 1 ] && touch \"$1\"\n")?;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700))?;
        open_editor(&exe, &scan)?;
        for _ in 0..100 {
            if scan.exists() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        anyhow::bail!("The editor did not receive the expected path")
    }

    #[test]
    fn preview_toggles_update_the_current_frame_without_scanning() -> Result<()> {
        use egui_kittest::{Harness, kittest::Queryable};
        let settings = Settings {
            auto_open: false,
            ..Default::default()
        };
        let mut old = serde_json::to_value(&settings)?;
        old.as_object_mut().unwrap().remove("preview");
        let mut app = App::new(serde_json::from_value(old)?, true);
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.json");
        app.preferences = Some(Preferences::open(Some(path.clone())));
        assert!(!app.settings.preview.invert && !app.settings.preview.auto_levels);
        app.device = Some(capture::probe(true)?);
        let pixels = image::ImageBuffer::from_fn(64, 32, |x, _| image::Rgb([x as u16 * 1000; 3]));
        app.preview = Some(preview::Preview::new(
            image::DynamicImage::ImageRgb16(pixels),
            true,
        ));
        app.caption = "10368 × 7200 px".into();
        let mut harness = Harness::builder()
            .with_size(vec2(765., 560.))
            .build_ui_state(
                |ui, app: &mut App| {
                    if app.texture.is_none() {
                        app.refresh_preview(ui.ctx());
                    }
                    app.draw(ui)
                },
                app,
            );
        harness.run_steps(3);
        for label in ["Invert negative", "Auto Levels"] {
            let id = harness.state().texture.as_ref().unwrap().id();
            harness.get_by_label(label).click();
            harness.run_steps(4);
            let app = harness.state();
            assert_ne!(id, app.texture.as_ref().unwrap().id());
            assert!(app.work.is_none() && app.last.is_none());
            assert!(!app.settings.auto_negative);
        }
        // A second process can read both changes while the first is still open.
        let saved: Settings = serde_json::from_slice(&std::fs::read(path)?)?;
        assert!(!saved.demo); // --demo is a one-launch override.
        assert!(saved.preview.invert && saved.preview.auto_levels);
        Ok(())
    }

    #[test]
    fn toggling_the_preview_never_changes_a_saved_frame() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for format in [Format::Tiff, Format::Dng] {
            let mut app = App::new(
                Settings {
                    folder: dir.path().to_owned(),
                    format,
                    auto_open: false,
                    dpi: 600,
                    ..Default::default()
                },
                true,
            );
            app.device = Some(capture::probe(true)?);
            let mut files = Vec::new();
            for on in [false, true] {
                app.settings.preview = preview::View {
                    invert: on,
                    auto_levels: on,
                };
                app.scan(false);
                let ctx = egui::Context::default();
                let started = std::time::Instant::now();
                while app.work.is_some() && started.elapsed() < Duration::from_secs(12) {
                    app.poll(&ctx);
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(app.work.is_none() && !app.error, "{}", app.status);
                let mut bytes = std::fs::read(&app.last.as_ref().unwrap().0)?;
                if format == Format::Tiff {
                    // Separate scans can cross a second boundary. Ignore only the
                    // ICC creation time (12 bytes before the "acsp" signature).
                    let mut decoder = tiff::decoder::Decoder::new(std::io::Cursor::new(&bytes))?;
                    let profile = decoder.get_tag_u8_vec(tiff::tags::Tag::IccProfile)?;
                    assert_eq!(&profile[36..40], b"acsp");
                    let start = bytes
                        .windows(profile.len())
                        .position(|w| w == profile)
                        .unwrap();
                    bytes[start + 24..start + 36].fill(0);
                }
                files.push(bytes);
            }
            assert!(files[0] == files[1], "{format:?} output changed");
        }
        Ok(())
    }

    #[test]
    fn shots_scanner() -> Result<()> {
        let Some(dir) = std::env::var_os("SCANNER_SHOTS").map(PathBuf::from) else {
            return Ok(());
        };
        std::fs::create_dir_all(&dir)?;
        for state in ["preview", "monochrome", "disconnected", "busy", "archive"] {
            let settings = Settings {
                folder: PathBuf::from(r"C:\Pictures\Film scans"),
                format: if state == "monochrome" {
                    Format::Dng
                } else {
                    Format::Tiff
                },
                bits: if state == "monochrome" { 16 } else { 48 },
                ..Default::default()
            };
            let mut app = App::new(settings, true);
            app.device = Some(capture::probe(true)?);
            app.status = "Preview only · No file saved".into();
            let frame = capture::run(
                &Job {
                    preset: Preset::Fast,
                    dpi: 600,
                    bits: app.settings.bits,
                    backend: capture::Backend::Demo,
                    compress_tiff: false,
                    output: None,
                },
                Arc::default(),
            )?;
            #[cfg(any(windows, target_os = "linux"))]
            if state == "archive" {
                app.demo = false;
                app.settings.preset = Preset::Archive;
                let d = app.device.as_mut().unwrap();
                d.backend = capture::Backend::DirectUsb;
                d.name = "8300i · Direct USB (alpha)".into();
            }
            if state == "disconnected" {
                app.demo = false;
                app.device = None;
                app.fail("No 8300i in WIA. Check power, USB and the Plustek driver. Close other scanning apps and retry.".into());
            } else if state == "busy" {
                app.work = Some(Work {
                    rx: mpsc::channel().1,
                    progress: Arc::default(),
                    label: "Scanning at 3600 dpi".into(),
                });
            }
            if app.device.is_some() {
                app.preview = Some(frame.preview);
                app.caption = format!("{} × {} px", frame.size.0, frame.size.1);
            }
            let mut harness = egui_kittest::Harness::builder()
                .with_size(vec2(1010., 660.))
                .wgpu()
                .build_ui(move |ui| {
                    if app.texture.is_none() {
                        app.refresh_preview(ui.ctx());
                    }
                    app.draw(ui);
                });
            harness.run_steps(5);
            harness
                .render()
                .unwrap()
                .save(dir.join(format!("{state}.png")))?;
        }
        Ok(())
    }
}
