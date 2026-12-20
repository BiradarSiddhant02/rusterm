#![cfg_attr(windows, windows_subsystem = "windows")]

mod directory;
mod picker;
mod shortcuts;
mod ssh;
mod stats;
mod tabs;
mod transfer;

#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Sessions,
    Directory,
}

fn rail(ui: &mut egui::Ui, panel: &mut Option<Panel>) {
    use egui::{Color32, Stroke, vec2};
    ui.spacing_mut().item_spacing.y = 0.;
    for (kind, label) in [
        (Panel::Sessions, "Sessions"),
        (Panel::Directory, "Directory"),
    ] {
        let (rect, response) = ui.allocate_exact_size(vec2(46., 50.), egui::Sense::click());
        let selected = *panel == Some(kind);
        let p = ui.painter();
        let accent = Color32::from_rgb(89, 190, 235);
        if selected || response.hovered() {
            p.rect_filled(rect, 0., Color32::from_gray(if selected { 53 } else { 43 }));
        }
        if selected {
            p.rect_filled(
                egui::Rect::from_min_size(rect.min, vec2(3., rect.height())),
                0.,
                accent,
            );
        }
        let c = rect.center();
        let ink = if selected {
            accent
        } else {
            Color32::from_gray(190)
        };
        let stroke = Stroke::new(1.8_f32, ink);
        if kind == Panel::Sessions {
            p.rect_stroke(
                egui::Rect::from_center_size(c, vec2(23., 18.)),
                3.,
                stroke,
                egui::StrokeKind::Inside,
            );
            p.line_segment([c + vec2(-6., -4.), c + vec2(-2., 0.)], stroke);
            p.line_segment([c + vec2(-2., 0.), c + vec2(-6., 4.)], stroke);
            p.line_segment([c + vec2(0., 4.), c + vec2(6., 4.)], stroke);
        } else {
            let points = [
                (-11., -8.),
                (-3., -8.),
                (0., -5.),
                (11., -5.),
                (11., 8.),
                (-11., 8.),
                (-11., -8.),
            ];
            p.add(egui::Shape::line(
                points.map(|(x, y)| c + vec2(x, y)).to_vec(),
                stroke,
            ));
            p.line_segment([c + vec2(-11., -2.), c + vec2(11., -2.)], stroke);
        }
        if response.on_hover_text(label).clicked() {
            *panel = if selected { None } else { Some(kind) };
        }
    }
}

use eframe::egui;
use egui_term::{BackendSettings, PtyEvent, TerminalBackend, TerminalView};
use ssh::Server;
use std::{
    collections::BTreeMap,
    env,
    sync::mpsc::{self, Receiver, Sender},
};

fn local_start_dir() -> Option<std::path::PathBuf> {
    env::home_dir()
        .filter(|home| home.is_dir())
        .or_else(|| env::current_dir().ok())
}

fn local_settings() -> BackendSettings {
    let shell = env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if cfg!(windows) {
                env::var("ComSpec").unwrap_or_else(|_| "powershell.exe".into())
            } else if cfg!(target_os = "macos") {
                "/bin/zsh".into()
            } else {
                "/bin/sh".into()
            }
        });
    #[cfg(windows)]
    let shell = if shell.contains(' ') && !shell.starts_with('"') {
        format!("\"{shell}\"")
    } else {
        shell
    };
    BackendSettings {
        shell,
        working_directory: local_start_dir(),
        ..Default::default()
    }
}

struct Session {
    ordinal: usize,
    server: Option<Server>,
    registering: bool,
    exit_code: Option<i32>,
    directory: directory::Directory,
    id: u64,
    terminal: TerminalBackend,
    ended: bool,
}

#[derive(Default)]
struct Editor {
    keys: Vec<String>,
    register: bool,
    index: Option<usize>,
    draft: Server,
    confirm_remove: bool,
    error: String,
}

fn server_fields(ui: &mut egui::Ui, s: &mut Server) {
    let field_width = (ui.available_width() - 112.0).clamp(100.0, 460.0);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(12.0, 10.0);
        for (label, value) in [
            ("Alias (optional)", &mut s.name),
            ("Host address", &mut s.host),
            ("Username", &mut s.user),
        ] {
            ui.horizontal(|ui| {
                ui.add_sized(
                    [100.0, 30.0],
                    egui::Label::new(label).halign(egui::Align::Min),
                );
                ui.add_sized(
                    [field_width, 30.0],
                    egui::TextEdit::singleline(value)
                        .desired_width(f32::INFINITY)
                        .vertical_align(egui::Align::Center),
                );
            });
        }
        ui.horizontal(|ui| {
            ui.add_sized(
                [100.0, 30.0],
                egui::Label::new("Port").halign(egui::Align::Min),
            );
            ui.add_sized(
                [field_width.min(120.0), 30.0],
                egui::DragValue::new(&mut s.port).range(1..=65535),
            );
        });
    });
}
struct App {
    monitor: Option<stats::Monitor>,
    panel: Option<Panel>,
    servers: Vec<Server>,
    load_error: Option<String>,
    editor: Option<Editor>,
    // Tab zero is Home. Each SSH connection owns its own server snapshot.
    active: u64,
    first_tab: usize,
    sessions: BTreeMap<u64, Session>,
    next_id: u64,
    sender: Sender<(u64, PtyEvent)>,
    events: Receiver<(u64, PtyEvent)>,
    error: String,
}

impl App {
    fn new(ctx: &eframe::CreationContext<'_>) -> Self {
        let mut app = Self::empty();
        app.home(&ctx.egui_ctx);
        app.reload();
        app
    }

    fn empty() -> Self {
        let (sender, events) = mpsc::channel();
        Self {
            monitor: None,
            panel: Some(Panel::Sessions),
            servers: Vec::new(),
            load_error: None,
            editor: None,
            active: 0,
            first_tab: 0,
            sessions: BTreeMap::new(),
            next_id: 0,
            sender,
            events,
            error: String::new(),
        }
    }

    fn reload(&mut self) {
        match ssh::list_path().and_then(|path| ssh::load(&path)) {
            Ok(list) => {
                self.servers = list;
                self.load_error = None;
            }
            Err(e) => self.load_error = Some(format!("Cannot read ~/.rusterm/servers.json\n{e}")),
        }
    }

    fn home(&mut self, ctx: &egui::Context) {
        self.active = 0;
        self.error.clear();
        if !self.sessions.contains_key(&0) {
            self.start(ctx, None, local_settings(), false);
        }
    }

    fn connect(&mut self, ctx: &egui::Context, server: Server) {
        let settings = server.settings();
        self.start(ctx, Some(server), settings, false);
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        server: Option<Server>,
        settings: BackendSettings,
        registering: bool,
    ) {
        self.error.clear();
        let id = self.next_id;
        self.next_id += 1;
        // SSH can negotiate its remote window before the new tab's first frame.
        let size = self
            .sessions
            .get(&self.active)
            .map(|session| session.terminal.last_content().terminal_size)
            .unwrap_or_default();
        match TerminalBackend::new_with_size(id, ctx.clone(), self.sender.clone(), settings, size) {
            Ok(terminal) => {
                self.active = if server.is_some() { id + 1 } else { 0 };

                let ordinal = server.as_ref().map_or(0, |server| {
                    self.sessions
                        .values()
                        .filter(|t| {
                            t.server
                                .as_ref()
                                .is_some_and(|s| s.title() == server.title())
                        })
                        .map(|t| t.ordinal)
                        .max()
                        .unwrap_or(0)
                        + 1
                });
                self.sessions.insert(
                    self.active,
                    Session {
                        ordinal,
                        server,
                        registering,
                        exit_code: None,
                        id,
                        terminal,
                        ended: false,
                        directory: Default::default(),
                    },
                );
            }
            Err(e) => self.error = format!("Could not start terminal. {e}"),
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) -> Option<Server> {
        let mut choice = None;
        ui.add_space(6.);
        ui.heading("Sessions");
        ui.add_space(6.);
        if ui
            .selectable_label(self.active == 0, "Home · Local shell")
            .clicked()
        {
            self.home(ui.ctx());
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong("SSH servers");
            if self.load_error.is_none() && ui.button("+ Add").clicked() {
                self.editor = Some(Editor {
                    keys: ssh::key_names(),
                    ..Default::default()
                });
            }
        });
        if let Some(error) = &self.load_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
            if ui.button("Retry").clicked() {
                self.reload();
            }
        } else if self.servers.is_empty() {
            ui.weak("Add a server to start an SSH session.");
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (i, server) in self.servers.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button("Edit").clicked() {
                        self.editor = Some(Editor {
                            keys: ssh::key_names(),
                            index: Some(i),
                            draft: server.clone(),
                            ..Default::default()
                        });
                    }
                    let row = ui.selectable_label(
                        self.sessions
                            .get(&self.active)
                            .and_then(|tab| tab.server.as_ref())
                            == Some(server),
                        server.label(i + 1),
                    );
                    if row
                        .on_hover_text(format!(
                            "{}@{}  •  Port {}\nOpen a new SSH tab.",
                            server.user, server.host, server.port
                        ))
                        .clicked()
                    {
                        choice = Some(server.clone());
                    }
                });
            }
        });
        choice
    }

    fn edit(&mut self, ui: &mut egui::Ui, mut editor: Editor) {
        ui.heading(if editor.index.is_some() {
            "Edit SSH server"
        } else {
            "Add SSH server"
        });
        ui.add_space(12.);
        let s = &mut editor.draft;
        server_fields(ui, s);
        ui.add_space(12.);
        let mut wslg = s.uses_wslg();
        if s.is_loopback()
            && ui
                .checkbox(&mut wslg, "Use WSLg for local Linux apps")
                .changed()
        {
            s.wslg = Some(wslg);
        }
        if wslg {
            ui.weak("Linux GUI apps open on the local WSLg display. SSH X11 forwarding is off.");
        } else {
            let mut enabled = s.x11.is_some();
            if ui.checkbox(&mut enabled, "Enable X11 forwarding").changed() {
                s.x11 = enabled.then_some(ssh::X11Mode::Standard);
                if s.is_loopback() {
                    s.wslg = Some(false);
                }
            }
            if let Some(mode) = &mut s.x11 {
                ui.horizontal_wrapped(|ui| {
                    ui.radio_value(mode, ssh::X11Mode::Standard, "Standard (-X)");
                    ui.radio_value(mode, ssh::X11Mode::Trusted, "Trusted (-Y)");
                });
                if *mode == ssh::X11Mode::Trusted {
                    ui.colored_label(ui.visuals().warn_fg_color,"Use only with servers you trust. Remote apps get unrestricted access to your X display.");
                }
                let display = env::var("DISPLAY")
                    .ok()
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| {
                        if cfg!(windows) {
                            "localhost:0.0".into()
                        } else {
                            "not set".into()
                        }
                    });
                ui.weak(format!(
                    "Local display: {display}. Requires a running X server and SSH server support."
                ));
            }
        }
        ui.add_space(6.);
        let clicked = ui
            .checkbox(&mut editor.register, "Register public key on server")
            .clicked();
        if clicked && editor.register && s.identity.is_none() {
            s.identity = editor
                .keys
                .iter()
                .find(|name| *name == "id_ed25519")
                .or_else(|| editor.keys.first())
                .cloned();
        }
        if editor.register || s.identity.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.label("SSH key");
                egui::ComboBox::from_id_salt("ssh-key")
                    .selected_text(
                        s.identity
                            .as_ref()
                            .map_or_else(|| "OpenSSH default".to_owned(), |k| format!("{k}.pub")),
                    )
                    .show_ui(ui, |ui| {
                        if !editor.register {
                            ui.selectable_value(&mut s.identity, None, "OpenSSH default");
                        }
                        for key in &editor.keys {
                            ui.selectable_value(
                                &mut s.identity,
                                Some(key.clone()),
                                format!("{key}.pub"),
                            );
                        }
                    });
                if ui.button("Refresh").clicked() {
                    editor.keys = ssh::key_names();
                }
            });
            if editor.keys.is_empty() {
                ui.label("No key pairs found. Add a private key and matching .pub file in ~/.ssh, then refresh.");
            }
        }
        if editor.register {
            ui.label(format!("Authenticate to {}@{} to add the selected public key to ~/.ssh/authorized_keys (Unix servers).",s.user,s.host));
        } else if s.identity.is_some() {
            ui.weak(
                "SSH and SFTP will use this identity. Saving alone leaves the server unchanged.",
            );
        } else {
            ui.weak("OpenSSH uses your keys and prompts in the terminal when needed.");
        }
        if let Some(i) = editor.index
            && self
                .sessions
                .values()
                .any(|t| t.server.as_ref() == Some(&self.servers[i]))
        {
            ui.weak("Open tabs keep their current connection settings.");
        }
        ui.colored_label(ui.visuals().error_fg_color, &editor.error);
        let mut save = false;
        let mut remove = false;
        let mut cancel = false;
        ui.horizontal(|ui| {
            if editor.confirm_remove {
                ui.label("Remove this server?");
                remove = ui.button("Yes, remove").clicked();
            } else {
                save = ui
                    .add_enabled(
                        !editor.register || s.identity.is_some(),
                        egui::Button::new(if editor.register {
                            "Save and register key"
                        } else {
                            "Save"
                        }),
                    )
                    .clicked();
                if editor.index.is_some() && ui.button("Remove").clicked() {
                    editor.confirm_remove = true;
                }
            }
            cancel = ui.button("Cancel").clicked();
        });
        if cancel {
            return;
        }
        if save || remove {
            s.name = s.name.trim().into();
            s.host = s.host.trim().into();
            s.user = s.user.trim().into();
            let mut updated = self.servers.clone();
            match editor.index {
                Some(i) if remove => {
                    updated.remove(i);
                }
                Some(i) => updated[i] = s.clone(),
                None => updated.push(s.clone()),
            }
            let registration = if save && editor.register {
                match s.registration() {
                    Ok(settings) => Some(settings),
                    Err(e) => {
                        editor.error = e.to_string();
                        self.editor = Some(editor);
                        return;
                    }
                }
            } else {
                None
            };
            match ssh::list_path().and_then(|path| ssh::save(&path, &updated)) {
                Ok(()) => {
                    self.servers = updated;
                    if let Some(settings) = registration {
                        self.start(ui.ctx(), Some(s.clone()), settings, true);
                    }
                    return;
                }
                Err(e) => editor.error = e.to_string(),
            }
        }
        self.editor = Some(editor);
    }

    // ChildExit usually carries a status before Exit. Handle either event once,
    // matching by backend ID so a late event cannot close a replacement shell.
    fn handle_events(&mut self, ctx: &egui::Context) -> bool {
        let mut active_exited = false;
        while let Ok((id, event)) = self.events.try_recv() {
            let code = match event {
                PtyEvent::ChildExit(code) => Some(code),
                PtyEvent::Exit => None,
                _ => continue,
            };
            let Some((name, session)) = self.sessions.iter_mut().find(|(_, s)| s.id == id) else {
                continue;
            };
            if session.ended {
                continue;
            }
            session.exit_code = code;
            session.ended = true;
            // Preserve the terminal output for key registration and SSH errors.
            if session.registering || (*name != 0 && code == Some(255)) {
                continue;
            }
            let name = *name;
            self.sessions.remove(&name);
            active_exited |= self.active == name;
        }
        if !active_exited {
            return false;
        }
        if self.active != 0 {
            self.home(ctx);
        } else if let Some((name, _)) = self
            .sessions
            .iter()
            .filter(|(_, session)| !session.ended)
            .max_by_key(|(_, session)| session.id)
        {
            self.active = *name;
        } else if self.editor.is_none() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return true;
        }
        ctx.request_repaint();
        false
    }
    fn terminal(&mut self, ui: &mut egui::Ui, menu_open: bool) {
        let local = self.active == 0;
        if !self.error.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.error);
        }
        if let Some(tab) = self.sessions.get(&self.active) {
            if tab.ended {
                let status = match (tab.registering, tab.exit_code) {
                    (true, Some(0)) => "Key registered",
                    (true, Some(_)) => "Registration failed. Retry from Edit.",
                    (true, None) => "Registration unconfirmed",
                    _ => "SSH connection failed or lost",
                };
                let server = tab.server.clone();
                let retry = ui
                    .horizontal(|ui| {
                        ui.label(status);
                        ui.button(if tab.registering {
                            "Connect"
                        } else {
                            "Reconnect"
                        })
                        .clicked()
                    })
                    .inner;
                if retry && let Some(server) = server {
                    let previous = self.active;
                    self.connect(ui.ctx(), server);
                    if previous != self.active {
                        self.sessions.remove(&previous);
                    }
                }
            } else if tab.registering {
                ui.label("Registering public key…");
            }
        } else if ui.button("Restart local shell").clicked() {
            self.home(ui.ctx());
        }
        if let Some(session) = self.sessions.get_mut(&self.active) {
            let size = ui.available_size();
            if size.x > 40. && size.y > 50. {
                // Reclaim keyboard focus on the first active frame, independent of mouse position.
                let focus = !session.ended
                    && self.editor.is_none()
                    && !menu_open
                    && ui.input(|i| i.focused)
                    && !ui.memory(|m| m.any_popup_open());
                let terminal = TerminalView::new(ui, &mut session.terminal)
                    .set_size(size)
                    .set_focus(focus);
                ui.add(terminal);
                if !session.ended && !session.registering {
                    session
                        .directory
                        .observe(&session.terminal, !local, ui.ctx());
                }
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.handle_events(ctx) {
            return;
        }
        let before_shortcuts = self.active;
        if self.editor.is_none() && ctx.input(|i| i.focused) {
            self.handle_shortcuts(ctx);
        }
        let session = self.sessions.get(&self.active)
            .filter(|s| !s.ended && !s.registering && self.editor.is_none());
        stats::show(ctx, &mut self.monitor, session);
        egui::SidePanel::left("rail")
            .exact_width(46.)
            .resizable(false)
            .frame(egui::Frame::NONE.fill(egui::Color32::from_gray(30)))
            .show(ctx, |ui| {
                ui.add_enabled_ui(self.editor.is_none(), |ui| rail(ui, &mut self.panel));
            });
        if let Some(panel) = self.panel {
            egui::SidePanel::left("servers")
                .default_width(345.)
                .width_range(180.0..=(ctx.screen_rect().width() - 360.).clamp(180., 550.))
                .show(ctx, |ui| match panel {
                    Panel::Sessions => {
                        let choice = ui
                            .add_enabled_ui(self.editor.is_none(), |ui| self.sidebar(ui))
                            .inner;
                        if let Some(server) = choice {
                            self.connect(ctx, server);
                        }
                    }
                    Panel::Directory => {
                        ui.add_space(6.);
                        ui.heading("Directory");
                        ui.weak(
                            self.sessions
                                .get(&self.active)
                                .and_then(|tab| tab.server.as_ref())
                                .map_or("Home", Server::title),
                        );
                        ui.add_space(6.);
                        if let Some(session) = self
                            .sessions
                            .get_mut(&self.active)
                            .filter(|s| !s.ended && !s.registering)
                        {
                            session.directory.show(ui, session.server.as_ref());
                        } else {
                            ui.label("Start a session to view its directory.");
                        }
                    }
                });
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            if let Some(editor) = self.editor.take() {
                egui::ScrollArea::vertical().show(ui, |ui| self.edit(ui, editor));
            } else {
                let menu_open = self.tabs(ui, before_shortcuts != self.active);
                ui.separator();
                self.terminal(ui, menu_open);
            }
        });
    }
}

fn main() -> eframe::Result<()> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/window-icon.png"
    )))
    .expect("Generated Rusterm window icon");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(icon)
            .with_inner_size([1120., 700.])
            .with_min_inner_size([680., 380.]),
        ..Default::default()
    };
    eframe::run_native(
        "Rusterm",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "requires a local shell and working PTY"]
    fn focus_tracks_active_terminal_across_switches() {
        let ctx = egui::Context::default();
        let mut app = App::empty();
        app.home(&ctx);
        let frame = |app: &mut App, focused: bool, events: Vec<egui::Event>| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800., 500.),
                    )),
                    focused,
                    events,
                    ..Default::default()
                },
                |ctx| {
                    let before = app.active;
                    if focused {
                        app.handle_shortcuts(ctx);
                    }
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let menu = app.tabs(ui, before != app.active);
                        app.terminal(ui, menu);
                    });
                },
            );
            ctx.memory(|m| m.focused())
        };
        let switch = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        };
        let home = frame(&mut app, true, vec![]).expect("Home focus");
        let size = app.sessions[&0].terminal.last_content().terminal_size;
        assert_ne!(size, Default::default());
        app.start(&ctx, Some(Server::default()), local_settings(), false);
        assert_eq!(
            app.sessions[&app.active].terminal.last_content().terminal_size,
            size
        );
        let other = frame(&mut app, true, vec![]).expect("New tab focus");
        assert_ne!(home, other);
        for _ in 0..2 {
            assert_eq!(
                frame(&mut app, true, vec![switch(egui::Key::PageUp)]),
                Some(home)
            );
            assert_eq!(
                frame(&mut app, true, vec![switch(egui::Key::PageDown)]),
                Some(other)
            );
            assert_eq!(
                frame(&mut app, false, vec![egui::Event::WindowFocused(false)]),
                None
            );
            assert_eq!(
                frame(&mut app, true, vec![egui::Event::WindowFocused(true)]),
                Some(other)
            );
        }
    }
    #[test]
    #[ignore = "requires a local shell and working PTY"]
    fn keyboard_returns_after_alt_tab_without_mouse_motion() {
        let ctx = egui::Context::default();
        let mut app = App::empty();
        app.home(&ctx);
        let original = app.sessions[&0].id;
        let frame = |app: &mut App, focused, events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800., 500.),
                    )),
                    focused,
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.terminal(ui, false));
                },
            );
        };
        frame(
            &mut app,
            true,
            vec![egui::Event::PointerMoved(egui::pos2(100., 100.))],
        );
        frame(
            &mut app,
            false,
            vec![egui::Event::PointerGone, egui::Event::WindowFocused(false)],
        );
        frame(&mut app, true, vec![egui::Event::WindowFocused(true)]);
        assert_eq!(app.sessions[&0].id, original);
        frame(
            &mut app,
            true,
            vec![
                egui::Event::Text("exit".into()),
                egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                },
            ],
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if app.handle_events(&ctx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("Terminal ignored keyboard input after focus returned");
    }
    #[test]
    fn local_shell_starts_in_home() {
        assert_eq!(local_settings().working_directory, std::env::home_dir());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Windows Command Prompt and a working PTY"]
    fn cmd_reports_home_as_initial_directory() {
        let (tx, rx) = mpsc::channel();
        let settings = BackendSettings {
            shell: "cmd.exe".into(),
            args: vec!["/d".into(), "/q".into(), "/k".into(), "cd".into()],
            ..local_settings()
        };
        let mut terminal = TerminalBackend::new(0, egui::Context::default(), tx, settings).unwrap();
        let home = std::env::home_dir().unwrap().display().to_string();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("No home prompt");
            let output: String = terminal
                .sync()
                .grid
                .display_iter()
                .map(|c| c.cell.c)
                .collect();
            if output.contains(&home) {
                break;
            }
            assert!(Instant::now() < deadline);
        }
        terminal.process_command(egui_term::BackendCommand::Write(b"exit\r".to_vec()));
        while let Ok((_, event)) =
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if matches!(event, PtyEvent::Exit) {
                return;
            }
        }
        panic!("Command Prompt did not exit");
    }
    #[test]
    #[ignore = "requires local shells, OpenSSH and a working PTY"]
    fn exit_returns_to_live_shell_then_closes_last_window() {
        let ctx = egui::Context::default();
        let mut app = App::empty();
        app.home(&ctx);
        let original = app.sessions[&0].id;
        // A real OpenSSH child that terminates without contacting a server.

        let mut ssh = Server::default().settings();
        ssh.args = vec!["-V".into()];
        app.start(&ctx, Some(Server::default()), ssh, false);
        let deadline = Instant::now() + Duration::from_secs(15);
        while app.active != 0 {
            assert!(!app.handle_events(&ctx));
            assert!(Instant::now() < deadline, "SSH exit left a dead session");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.sessions[&0].id, original);
        assert_eq!(app.sessions.len(), 1);

        // Exercise actual egui input in a second PTY standing in for a remote
        // shell, then in the original local shell.

        app.start(&ctx, Some(Server::default()), local_settings(), false);
        for remote in [true, false] {
            let mut closed = false;
            let deadline = Instant::now() + Duration::from_secs(15);
            for frame in 0.. {
                let mut input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800., 500.),
                    )),
                    ..Default::default()
                };
                input
                    .events
                    .push(egui::Event::PointerMoved(egui::pos2(100., 100.)));
                if frame == 3 {
                    input.events.push(egui::Event::Text("exit".into()));
                    input.events.push(egui::Event::Key {
                        key: egui::Key::Enter,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Default::default(),
                    });
                }
                let output = ctx.run(input, |ctx| {
                    closed = app.handle_events(ctx);
                    if !closed {
                        egui::CentralPanel::default().show(ctx, |ui| app.terminal(ui, false));
                    }
                });
                if closed {
                    assert!(!remote);
                    assert!(
                        output.viewport_output[&egui::ViewportId::ROOT]
                            .commands
                            .iter()
                            .any(|cmd| matches!(cmd, egui::ViewportCommand::Close))
                    );
                    break;
                }
                if remote && app.active == 0 {
                    break;
                }
                assert!(Instant::now() < deadline, "exit hung, remote={remote}");
                std::thread::sleep(Duration::from_millis(20));
            }
            if remote {
                assert_eq!(app.sessions[&0].id, original);
                assert_eq!(app.sessions.len(), 1);
            } else {
                assert!(closed && app.sessions.is_empty());
            }
        }
    }
    #[test]
    fn server_fields_fit_narrow_and_wide_forms() {
        for width in [290.0, 720.0] {
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 400.0),
                )),
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        server_fields(ui, &mut Server::default());
                    });
            });
            let boxes: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(r) if r.rect.height() >= 28.0 && r.rect.height() < 40.0 => {
                        Some(r.rect)
                    }
                    _ => None,
                })
                .collect();
            assert!(boxes.len() >= 4, "{boxes:?}");
            assert!(
                boxes
                    .iter()
                    .all(|r| r.right() <= width + 1.0 && r.width() >= 115.0),
                "{boxes:?}"
            );
            assert!(
                boxes
                    .iter()
                    .filter(|r| r.width() >= (width - 114.0).min(458.0))
                    .count()
                    >= 3,
                "{boxes:?}"
            );
        }
    }
    #[test]
    fn rail_switches_and_collapses() {
        let ctx = egui::Context::default();
        let mut panel = Some(Panel::Sessions);
        let mut frame = |events| {
            let _ = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::SidePanel::left("rail")
                        .exact_width(46.)
                        .resizable(false)
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| rail(ui, &mut panel));
                },
            );
            panel
        };
        frame(vec![]);
        for (y, expected) in [
            (75., Some(Panel::Directory)),
            (75., None),
            (25., Some(Panel::Sessions)),
        ] {
            let pos = egui::pos2(23., y);
            let click = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(vec![egui::Event::PointerMoved(pos), click(true)]);
            assert!(frame(vec![click(false)]) == expected);
        }
    }
    #[test]
    #[ignore = "requires a local shell, OpenSSH and a working PTY"]
    fn local_and_ssh_terminals_exit() {
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        let mut local = TerminalBackend::new(0, ctx.clone(), tx.clone(), local_settings()).unwrap();
        let mut settings = Server::default().settings();
        settings.args = vec!["-V".into()];
        let _ssh = TerminalBackend::new(1, ctx, tx, settings).unwrap();
        local.process_command(egui_term::BackendCommand::Write(b"exit\r".to_vec()));
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut exited = [false; 2];
        while !exited.iter().all(|v| *v) {
            let (id, event) = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| panic!("Exit events for local and SSH: {exited:?}, {e}"));
            if matches!(event, PtyEvent::Exit) {
                exited[id as usize] = true;
            }
        }
    }
}
