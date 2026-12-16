use super::*;
use eframe::egui::{self, Align, Button, Color32, Key, Layout, RichText, vec2};
use std::sync::mpsc::{self, Receiver};

pub fn run() -> Result<(), String> {
    let library = Library::load().unwrap_or_else(|e| Library {
        recovery: format!("Library unavailable: {e}"),
        tier: "medium".into(),
        folder: ".".into(),
        ..Default::default()
    });
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1152., 800.])
            .with_min_inner_size([680., 460.]),
        ..Default::default()
    };
    eframe::run_native(
        "Amper • Project Manager",
        options,
        Box::new(move |cc| {
            // Reuse the engine's bundled fonts, including a fallback for symbols.
            let mut fonts = egui::FontDefinitions::empty();
            for (name, bytes) in [
                (
                    "Inter",
                    include_bytes!("../../../amper_client/examples/assets/Inter-Regular.ttf")
                        .as_slice(),
                ),
                (
                    "Mono",
                    include_bytes!("../../../amper_ui/fonts/DejaVuSansMono.ttf").as_slice(),
                ),
            ] {
                fonts
                    .font_data
                    .insert(name.into(), egui::FontData::from_static(bytes).into());
            }
            fonts.families.insert(
                egui::FontFamily::Proportional,
                vec!["Inter".into(), "Mono".into()],
            );
            fonts.families.insert(
                egui::FontFamily::Monospace,
                vec!["Mono".into(), "Inter".into()],
            );
            cc.egui_ctx.set_fonts(fonts);
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            cc.egui_ctx.style_mut(|style| {
                style.spacing.item_spacing = vec2(8., 8.);
                style.spacing.button_padding = vec2(12., 8.);
                style.spacing.interact_size.y = 32.;
                for font in style.text_styles.values_mut() {
                    font.size += 2.;
                }
            });
            Ok(Box::new(Manager {
                folder: library.folder.clone(),
                tier: library.tier.clone(),
                message: library.recovery.clone(),
                library,
                ..Default::default()
            }))
        }),
    )
    .map_err(|e| e.to_string())
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Create,
    Import,
    Scan,
    Rename,
    Remove,
    Settings,
}
impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Create => "Create",
            Self::Import => "Import",
            Self::Scan => "Scan",
            Self::Rename => "Edit label",
            Self::Remove => "Remove",
            Self::Settings => "Settings",
        }
    }
}
type Validation = Vec<(PathBuf, Option<String>)>;
#[derive(Default)]
struct Manager {
    library: Library,
    selected: usize,
    query: String,
    action: Option<Action>,
    name: String,
    folder: String,
    tier: String,
    template: usize,
    message: String,
    scan: Option<Receiver<Vec<Project>>>,
    browse: bool,
    open_after: bool,
    focus_name: bool,
    validation: Option<Receiver<Validation>>,
    status: std::collections::BTreeMap<PathBuf, (std::time::Instant, Option<String>)>,
    thumbnails: thumbnail::Thumbnails,
}

fn scan(folder: PathBuf) -> Vec<Project> {
    let mut rows = Vec::new();
    walk(&folder, |path| {
        if path.file_name().is_some_and(|n| n == "project.json")
            && let Some(dir) = path.parent()
            && let Ok(project) = Project::read(dir)
        {
            rows.push(project)
        }
    });
    rows.sort_by(|a, b| a.root.cmp(&b.root));
    rows
}
impl Manager {
    fn begin(&mut self, a: Action) {
        self.action = Some(a);
        self.browse = false;
        self.focus_name = true;
        self.message.clear();
        self.folder = self.library.folder.clone();
        self.tier = self.library.tier.clone();
        self.name = if a == Action::Rename {
            self.library.projects[self.selected].name.clone()
        } else {
            String::new()
        };
    }
    fn save(&mut self) {
        let selected = self
            .library
            .projects
            .get(self.selected)
            .map(|p| p.root.clone());
        if let Err(e) = self.library.save() {
            self.message = e.to_string();
            if let Ok(lib) = Library::load() {
                self.library = lib;
                self.selected = 0
            }
        }
        self.selected = selected
            .and_then(|path| self.library.projects.iter().position(|p| p.root == path))
            .unwrap_or(0);
    }
    fn open(&mut self, ctx: &egui::Context) {
        let Some(mut p) = self.library.projects.get(self.selected).cloned() else {
            return;
        };
        if let Err(e) = p.open() {
            self.message = e.to_string();
            return;
        }
        self.library.add(p);
        self.selected = 0;
        if let Err(e) = self.library.save() {
            self.message = e.to_string();
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
    fn apply(&mut self, a: Action, ctx: &egui::Context) -> io::Result<()> {
        let path = Path::new(&self.folder);
        let mut added = None;
        match a {
            Action::Create | Action::Import => {
                let p = if a == Action::Create {
                    create::create(
                        path,
                        &self.name,
                        create::TEMPLATES[self.template],
                        &self.tier,
                    )?
                } else {
                    Project::read(if path.is_file() && path.ends_with("project.json") {
                        path.parent().unwrap()
                    } else {
                        path
                    })?
                };
                added = Some(p.root.clone());
                self.library.add(p);
                self.selected = 0;
                self.query.clear();
            }
            Action::Rename => {
                if self.name.trim().is_empty() {
                    return Err(io::Error::other("Enter a name"));
                }
                self.library.projects[self.selected].name = self.name.trim().into();
            }
            Action::Remove => {
                self.library.projects.remove(self.selected);
                self.selected = 0;
            }
            Action::Settings => {
                fs::read_dir(path)?;
                self.library.folder = path.canonicalize()?.display().to_string();
                self.library.tier = self.tier.clone();
            }
            Action::Scan => {
                if self.scan.is_some() {
                    return Err(io::Error::other("Scan already running"));
                }
                fs::read_dir(path)?;
                let (tx, rx) = mpsc::channel();
                let root = path.to_owned();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(scan(root));
                    ctx.request_repaint();
                });
                self.scan = Some(rx);
            }
        }
        self.action = None;
        self.message.clear();
        self.status.clear();
        self.save();
        if self.message.is_empty()
            && self.open_after
            && let Some(root) = added
            && let Some(index) = self.library.projects.iter().position(|p| p.root == root)
        {
            self.selected = index;
            self.open(ctx);
        }
        Ok(())
    }
    fn dialog(&mut self, ctx: &egui::Context, a: Action) {
        egui::Window::new(a.label())
            .collapsible(false)
            .resizable(false)
            .vscroll(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0., 0.))
            .show(ctx, |ui| {
                ui.set_width(480.);
                if matches!(a, Action::Create | Action::Rename) {
                    ui.label(if a == Action::Rename {
                        "Display name in this library"
                    } else {
                        "Project name"
                    });
                    let field = ui.add(
                        egui::TextEdit::singleline(&mut self.name).desired_width(f32::INFINITY),
                    );
                    if std::mem::take(&mut self.focus_name) {
                        field.request_focus()
                    }
                }
                if matches!(
                    a,
                    Action::Import | Action::Create | Action::Scan | Action::Settings
                ) {
                    ui.label(match a {
                        Action::Create => "Parent folder",
                        Action::Settings => "Default project folder",
                        Action::Import => "Folder containing project.json",
                        _ => "Search this folder and its subfolders",
                    });
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.folder).desired_width(375.));
                        if ui.button("Browse").clicked() {
                            self.browse = !self.browse
                        }
                    });
                    if self.browse {
                        let dir = PathBuf::from(&self.folder);
                        if let Some(parent) = dir.parent()
                            && ui.button("↑  Parent folder").clicked()
                        {
                            self.folder = parent.display().to_string()
                        }
                        egui::ScrollArea::vertical()
                            .max_height(140.)
                            .show(ui, |ui| {
                                let mut dirs = fs::read_dir(dir)
                                    .into_iter()
                                    .flatten()
                                    .flatten()
                                    .filter(|e| e.path().is_dir())
                                    .collect::<Vec<_>>();
                                dirs.sort_by_key(|e| e.file_name());
                                for d in dirs {
                                    if ui
                                        .selectable_label(false, d.file_name().to_string_lossy())
                                        .clicked()
                                    {
                                        self.folder = d.path().display().to_string()
                                    }
                                }
                            });
                    }
                }
                if a == Action::Create {
                    ui.label("Template");
                    ui.horizontal_wrapped(|ui| {
                        for (i, t) in create::TEMPLATES.iter().enumerate() {
                            ui.selectable_value(&mut self.template, i, *t);
                        }
                    });
                    ui.label(
                        [
                            "Empty scene and a ready-to-run Amper window.",
                            "Follow a character as you chase the beacon in 3D.",
                            "Collect beacons from an overhead view.",
                            "Jump across a tilemap with 2D physics.",
                            "Invite two guests to a local lobby and QUIC match.",
                            "Grab and throw a ball with OpenXR controllers.",
                        ][self.template],
                    );
                    ui.weak(
                        Path::new(&self.folder)
                            .join(&self.name)
                            .display()
                            .to_string(),
                    );
                }
                if matches!(a, Action::Create | Action::Settings) {
                    ui.label("Renderer tier");
                    if a == Action::Create {
                        ui.weak(match create::TEMPLATES[self.template] {
                            "multiplayer" => {
                                "Terminal refresh limit of 10, 20 or 60 frames per second."
                            }
                            "platformer" => "No antialiasing, 2 samples or 4 samples.",
                            "vr" => "OpenXR rendering preset. Requires XR and physics.",
                            _ => "Unlit, lit or lit with shadows.",
                        });
                    }
                    ui.horizontal(|ui| {
                        for t in create::TIERS {
                            ui.selectable_value(&mut self.tier, t.to_string(), t);
                        }
                    });
                }
                if matches!(a, Action::Create | Action::Import) {
                    ui.checkbox(&mut self.open_after, "Open in editor when ready");
                }
                if a == Action::Remove {
                    ui.label(format!(
                        "Remove “{}” from recent projects? Files stay on disk.",
                        self.library.projects[self.selected].name
                    ));
                }
                if !self.message.is_empty() {
                    ui.colored_label(Color32::LIGHT_RED, &self.message);
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() || ctx.input(|i| i.key_pressed(Key::Escape)) {
                        self.action = None;
                        self.message.clear();
                    }
                    if (ui
                        .button(if a == Action::Settings {
                            "Save"
                        } else {
                            a.label()
                        })
                        .clicked()
                        || (a != Action::Remove && ctx.input(|i| i.key_pressed(Key::Enter))))
                        && self.action.is_some()
                        && let Err(e) = self.apply(a, ctx)
                    {
                        self.message = e.to_string()
                    }
                });
            });
    }
    fn library(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.heading(RichText::new("AMPER").strong().color(Color32::LIGHT_BLUE));
            ui.separator();
            ui.heading("Projects");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Settings").clicked() {
                    self.begin(Action::Settings)
                }
            });
        });
        ui.separator();
        ui.horizontal(|ui| {
            for a in [Action::Create, Action::Import, Action::Scan] {
                if ui.button(a.label()).clicked() {
                    self.begin(a)
                }
            }
            let width = ui.available_width() - 145.;
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Filter by name or folder")
                    .desired_width(width),
            );
            let sort = &mut self.library.alphabetical;
            let old = *sort;
            egui::ComboBox::from_id_salt("order")
                .selected_text(if *sort { "Name" } else { "Recent" })
                .show_ui(ui, |ui| {
                    ui.selectable_value(sort, false, "Recent");
                    ui.selectable_value(sort, true, "Name");
                });
            if old != *sort {
                self.save()
            }
        });
        let q = self.query.to_lowercase();
        let mut rows: Vec<_> = self
            .library
            .projects
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.name.to_lowercase().contains(&q)
                    || p.root.display().to_string().to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect();
        rows.sort_by_cached_key(|&i| {
            let p = &self.library.projects[i];
            (
                !p.favorite,
                self.library.alphabetical.then(|| p.name.to_lowercase()),
            )
        });
        if !rows.contains(&self.selected)
            && let Some(&i) = rows.first()
        {
            self.selected = i
        }
        let enabled = !rows.is_empty();
        let mut scroll = None;
        let interactive = enabled && self.action.is_none() && !ctx.wants_keyboard_input();
        if interactive {
            let position = rows
                .iter()
                .position(|i| *i == self.selected)
                .unwrap_or_default();
            let next = ctx.input(|input| {
                if input.key_pressed(Key::ArrowDown) {
                    Some((position + 1).min(rows.len() - 1))
                } else if input.key_pressed(Key::ArrowUp) {
                    Some(position.saturating_sub(1))
                } else {
                    None
                }
            });
            if let Some(index) = next {
                self.selected = rows[index];
                scroll = Some(index);
            }
            if ctx.input(|i| i.key_pressed(Key::F2)) {
                self.begin(Action::Rename);
            }
            if ctx.input(|i| i.key_pressed(Key::Delete)) {
                self.begin(Action::Remove);
            }
        }
        let mut open = interactive && ctx.input(|i| i.key_pressed(Key::Enter));
        let mut changed = false;
        ui.separator();
        ui.horizontal_top(|ui| {
            let size = vec2(ui.available_width() - 164., ui.available_height() - 36.);
            ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
                ui.set_min_size(size);
                if !enabled {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space((size.y * 0.39).max(0.));
                            if self.library.projects.is_empty() {
                                ui.heading("Start your first project");
                                ui.label("Choose a starter or bring in a project from disk.");
                                ui.add_space(10.);
                                if ui.button("+  Create new project").clicked() {
                                    self.begin(Action::Create)
                                }
                                if ui.button("Import existing project").clicked() {
                                    self.begin(Action::Import)
                                }
                            } else {
                                ui.heading("No matching projects");
                                if ui.button("Clear filter").clicked() {
                                    self.query.clear()
                                }
                            }
                        });
                    });
                }
                egui::ScrollArea::vertical().show_rows(ui, 76., rows.len(), |ui, range| {
                    if let Some(index) = scroll {
                        let top =
                            ui.cursor().min + vec2(0., (index as f32 - range.start as f32) * 84.);
                        ui.scroll_to_rect(egui::Rect::from_min_size(top, vec2(1., 76.)), None);
                    }
                    if self.validation.is_none() && !range.is_empty() {
                        let interval = std::time::Duration::from_secs(10);
                        let pending = range
                            .clone()
                            .map(|n| &self.library.projects[rows[n]])
                            .filter(|p| {
                                self.status
                                    .get(&p.root)
                                    .is_none_or(|s| s.0.elapsed() >= interval)
                            })
                            .cloned()
                            .collect::<Vec<_>>();
                        if pending.is_empty() {
                            ctx.request_repaint_after(interval);
                        } else {
                            let (tx, rx) = mpsc::channel();
                            self.validation = Some(rx);
                            let repaint = ctx.clone();
                            std::thread::spawn(move || {
                                let statuses = pending
                                    .into_iter()
                                    .map(|p| {
                                        let problem = project_error(&p);
                                        (p.root, problem)
                                    })
                                    .collect();
                                let _ = tx.send(statuses);
                                repaint.request_repaint();
                            });
                        }
                    }
                    for n in range {
                        let i = rows[n];
                        let p = &mut self.library.projects[i];
                        let (rect, resp) =
                            ui.allocate_exact_size(vec2(size.x - 12., 76.), egui::Sense::click());
                        let problem = self.status.get(&p.root).and_then(|s| s.1.as_ref());
                        let resp = resp.on_hover_ui(|ui| {
                            ui.strong(&p.name);
                            ui.label(p.root.display().to_string());
                            if let Some(e) = problem {
                                ui.colored_label(Color32::LIGHT_RED, e);
                            }
                        });
                        let fill = if self.selected == i {
                            Color32::from_rgb(38, 68, 96)
                        } else if resp.hovered() {
                            Color32::from_gray(52)
                        } else {
                            Color32::from_gray(36)
                        };
                        let painter = ui.painter_at(rect);
                        painter.rect_filled(rect, 5., fill);
                        let thumb =
                            egui::Rect::from_min_size(rect.min + vec2(10., 10.), vec2(56., 56.));
                        self.thumbnails.draw(&painter, thumb, p);
                        let text = painter.with_clip_rect(rect.shrink2(vec2(68., 0.)));
                        let present = problem.is_none();
                        let label = if let Some(error) = problem {
                            format!("{}  ({error})", p.name)
                        } else {
                            p.name.clone()
                        };
                        text.text(
                            rect.min + vec2(82., 14.),
                            egui::Align2::LEFT_TOP,
                            label,
                            egui::FontId::proportional(19.),
                            Color32::WHITE,
                        );
                        text.text(
                            rect.min + vec2(82., 43.),
                            egui::Align2::LEFT_TOP,
                            p.root.display(),
                            egui::FontId::proportional(14.),
                            if present {
                                Color32::LIGHT_GRAY
                            } else {
                                Color32::LIGHT_RED
                            },
                        );
                        if ui
                            .place(
                                egui::Rect::from_center_size(
                                    rect.right_center() - vec2(30., 0.),
                                    vec2(40., 38.),
                                ),
                                Button::new(if p.favorite { "★" } else { "☆" }),
                            )
                            .on_hover_text("Favorite")
                            .clicked()
                        {
                            p.favorite = !p.favorite;
                            changed = true
                        } else if resp.clicked() {
                            self.selected = i;
                            open = resp.double_clicked()
                        }
                    }
                });
            });
            ui.vertical(|ui| {
                ui.set_width(146.);
                ui.add_enabled_ui(enabled, |ui| {
                    let available =
                        self.library.projects.get(self.selected).is_some_and(|p| {
                            self.status.get(&p.root).is_none_or(|s| s.1.is_none())
                        });
                    ui.add_enabled_ui(available, |ui| {
                        open |= ui.add_sized([146., 36.], Button::new("Edit")).clicked();
                    });
                    for a in [Action::Rename, Action::Remove] {
                        if ui.add_sized([146., 36.], Button::new(a.label())).clicked() {
                            self.begin(a)
                        }
                    }
                });
            });
        });
        if changed {
            self.save()
        }
        if open {
            self.open(&ctx)
        }
        if self.scan.is_some() {
            ui.spinner();
        } else if self.message.is_empty() {
            ui.label(format!("{} projects", rows.len()));
        } else {
            ui.colored_label(Color32::LIGHT_YELLOW, &self.message)
                .on_hover_text(&self.message);
        }
    }
}
impl eframe::App for Manager {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Some(rx) = &self.validation {
            match rx.try_recv() {
                Ok(results) => {
                    for (root, error) in results {
                        self.status.insert(root, (std::time::Instant::now(), error));
                    }
                    self.validation = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.validation = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.action.is_none()
            && let Some(rx) = &self.scan
            && let Ok(found) = rx.try_recv()
        {
            self.message = format!("Found {} projects", found.len());
            for p in found {
                if let Some(old) = self
                    .library
                    .projects
                    .iter_mut()
                    .find(|old| old.root == p.root)
                {
                    old.scene = p.scene;
                    old.template = p.template;
                } else {
                    self.library.projects.push(p)
                }
            }
            self.status.clear();
            self.scan = None;
            self.save();
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(18))
            .show(ctx, |ui| {
                ui.add_enabled_ui(self.action.is_none(), |ui| self.library(ui));
            });
        if let Some(a) = self.action {
            self.dialog(ctx, a)
        }
    }
}

fn project_error(p: &Project) -> Option<String> {
    if !p.root.join("project.json").is_file() {
        return Some("missing project.json".into());
    }
    Project::read(&p.root)
        .err()
        .map(|_| "invalid project or scene".into())
}
