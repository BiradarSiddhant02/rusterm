use super::{App, Editor, Session, shortcuts::Action, ssh};
use eframe::egui::{self, Color32, Sense, Ui, vec2};

impl Session {
    fn tab_title(&self) -> String {
        let Some(server) = &self.server else {
            return "Home".into();
        };
        if self.ordinal > 1 {
            format!("{} · {}", self.ordinal, server.title())
        } else {
            server.title().into()
        }
    }
}

fn visible_range(
    first: usize,
    count: usize,
    slots: usize,
    active: Option<usize>,
) -> std::ops::Range<usize> {
    let mut start = first.min(count.saturating_sub(slots));
    if let Some(i) = active {
        start = start.clamp((i + 1).saturating_sub(slots), i);
    }
    start..(start + slots).min(count)
}

impl App {
    fn activate(&mut self, id: u64, ctx: &egui::Context) {
        self.error.clear();
        if id == 0 {
            self.home(ctx);
        } else {
            self.active = id;
        }
        ctx.request_repaint();
    }

    pub(super) fn cycle_tab(&mut self, ctx: &egui::Context, forward: bool) {
        let next = if forward {
            self.sessions
                .range((self.active + 1)..)
                .next()
                .map_or(0, |(&id, _)| id)
        } else if self.active == 0 {
            self.sessions.keys().next_back().copied().unwrap_or(0)
        } else {
            self.sessions
                .range(..self.active)
                .next_back()
                .map_or(0, |(&id, _)| id)
        };
        self.activate(next, ctx);
    }

    fn close_tab(&mut self, id: u64, ctx: &egui::Context) {
        if id == 0 {
            return;
        }
        self.sessions.remove(&id);
        if self.active == id {
            let next = self
                .sessions
                .range(id..)
                .next()
                .or_else(|| self.sessions.last_key_value())
                .map_or(0, |(&key, _)| key);
            self.activate(next, ctx);
        }
    }

    pub(super) fn tabs(&mut self, ui: &mut Ui, switched: bool) -> bool {
        let mut menu_open = false;
        let dismiss = switched
            || ui.input(|i| {
                !i.focused
                    || i.events
                        .iter()
                        .any(|e| matches!(e, egui::Event::WindowFocused(true)))
            });
        let mut selected = None;
        let mut close = None;
        let mut connect = None;
        let mut action = None;
        let ids: Vec<_> = self.sessions.range(1..).map(|(&id, _)| id).collect();
        let active = ids.iter().position(|id| *id == self.active);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            ui.spacing_mut().interact_size.y = 32.;
            if tab(ui, "Home", self.active == 0, false, false, 60.)
                .0
                .clicked()
            {
                selected = Some(0);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button(egui::RichText::new("+").size(20.), |ui| {
                    if dismiss {
                        ui.close_menu();
                        return;
                    }
                    menu_open = true;
                    ui.set_min_width(175.);
                    if self.load_error.is_none() && ui.button("Add SSH server…").clicked() {
                        self.editor = Some(Editor {
                            keys: ssh::key_names(),
                            ..Default::default()
                        });
                        ui.close_menu();
                    }
                    if !self.servers.is_empty() {
                        ui.separator();
                    }
                    egui::ScrollArea::vertical()
                        .max_height(320.)
                        .show(ui, |ui| {
                            for server in &self.servers {
                                if ui
                                    .button(format!("{}  ({})", server.title(), server.user))
                                    .clicked()
                                {
                                    connect = Some(server.clone());
                                    ui.close_menu();
                                }
                            }
                        });
                })
                .response
                .on_hover_text("Open a new SSH tab");

                ui.menu_button("Tabs ▾", |ui| {
                    if dismiss {
                        ui.close_menu();
                        return;
                    }
                    menu_open = true;
                    ui.set_min_width(215.);
                    egui::ScrollArea::vertical()
                        .max_height(350.)
                        .show(ui, |ui| {
                            if ui.selectable_label(self.active == 0, "Home").clicked() {
                                selected = Some(0);
                                ui.close_menu();
                            }
                            for &id in &ids {
                                let session = &self.sessions[&id];
                                let server = session.server.as_ref().unwrap();
                                let label = format!(
                                    "{}    {}@{}:{}",
                                    session.tab_title(),
                                    server.user,
                                    server.host,
                                    server.port
                                );
                                if ui.selectable_label(id == self.active, label).clicked() {
                                    selected = Some(id);
                                    ui.close_menu();
                                }
                            }
                        });
                })
                .response
                .on_hover_text("Switch to any open tab");
                if ids.is_empty() {
                    return;
                }
                for (symbol, desc, cmd) in [
                    ("›", "Next tab", Action::NextTab),
                    ("‹", "Previous tab", Action::PreviousTab),
                ] {
                    if ui
                        .add_sized(
                            [25., 32.],
                            egui::Button::new(egui::RichText::new(symbol).size(20.)),
                        )
                        .on_hover_text(format!("{desc}  {}", cmd.hint(ui.ctx())))
                        .clicked()
                    {
                        action = Some(cmd);
                    }
                }
                let available = ui.available_width();
                let slots = (((available + 4.) / 116.).floor() as usize).clamp(1, ids.len());
                let width = (((available + 4.) / slots as f32) - 4.).clamp(44., 168.);
                let visible = visible_range(self.first_tab, ids.len(), slots, active);
                self.first_tab = visible.start;
                ui.allocate_ui_with_layout(
                    vec2(available, 32.),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        for &id in &ids[visible] {
                            let session = &self.sessions[&id];
                            let server = session.server.as_ref().unwrap();
                            ui.push_id(id, |ui| {
                                let title = session.tab_title();
                                let (response, closed) =
                                    tab(ui, &title, id == self.active, true, session.ended, width);
                                if closed || response.middle_clicked() {
                                    close = Some(id);
                                } else if response.clicked() {
                                    selected = Some(id);
                                }
                                response.on_hover_text(format!(
                                    "{title}\n{}@{}  ·  Port {}",
                                    server.user, server.host, server.port
                                ));
                            });
                        }
                    },
                );
            });
        });
        if let Some(cmd) = action {
            self.dispatch(cmd, ui.ctx());
        }
        if let Some(id) = selected {
            menu_open = false;
            self.activate(id, ui.ctx());
        }
        if let Some(id) = close {
            self.close_tab(id, ui.ctx());
        }
        if let Some(server) = connect {
            self.connect(ui.ctx(), server);
            menu_open = false;
        }
        menu_open
    }
}

fn tab(
    ui: &mut Ui,
    title: &str,
    active: bool,
    closable: bool,
    ended: bool,
    width: f32,
) -> (egui::Response, bool) {
    let font = egui::FontId::proportional(14.);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 32.), Sense::hover());
    let mut body = rect;
    if closable {
        body.max.x -= 28.;
    }
    let response = ui.interact(body, ui.id().with("tab"), Sense::click());
    let visuals = ui.visuals();
    let fill = if active {
        visuals.selection.bg_fill
    } else if response.hovered() {
        visuals.widgets.hovered.bg_fill
    } else {
        visuals.widgets.inactive.weak_bg_fill
    };
    let ink = if active {
        visuals.selection.stroke.color
    } else if ended {
        visuals.weak_text_color()
    } else {
        visuals.text_color()
    };
    let p = ui.painter();
    p.rect_filled(rect, 5., fill);
    if active {
        p.rect_filled(
            egui::Rect::from_min_size(
                rect.left_bottom() - vec2(-4., 2.),
                vec2(rect.width() - 8., 2.),
            ),
            1.,
            Color32::from_rgb(89, 190, 235),
        );
    }
    let clip = body.shrink2(vec2(8., 0.));
    p.with_clip_rect(clip).text(
        clip.left_center(),
        egui::Align2::LEFT_CENTER,
        title,
        font,
        ink,
    );
    let mut closed = false;
    if closable {
        let center = rect.right_center() - vec2(15., 0.);
        let hit = egui::Rect::from_center_size(center, vec2(24., 24.));
        let close = ui
            .interact(hit, ui.id().with("close"), Sense::click())
            .on_hover_text("Close tab");
        if close.hovered() {
            p.rect_filled(hit, 4., visuals.widgets.hovered.bg_fill);
        }
        for y in [-4., 4.] {
            let d = vec2(4., y);
            p.line_segment([center - d, center + d], egui::Stroke::new(1.4_f32, ink));
        }
        closed = close.clicked();
    }
    (response, closed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Server, local_settings};
    use egui::{Context, Event, Pos2};

    fn frame(app: &mut App, ctx: &Context, events: Vec<Event>) -> Vec<Pos2> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(760., 400.))),
            events,
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| {
            app.handle_shortcuts(ctx);
            egui::CentralPanel::default().show(ctx, |ui| {
                app.tabs(ui, false);
                assert!(
                    ui.available_height() > 300.,
                    "Tab strip took too much space"
                );
            });
        });
        output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if matches!(t.galley.text(), "Home" | "Lab" | "2 · Lab") => {
                    Some(t.pos + vec2(7., 7.))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn reveal_active_tab_on_resize_and_wrap() {
        assert_eq!(visible_range(0, 12, 4, Some(11)), 8..12);
        assert_eq!(visible_range(8, 12, 4, Some(0)), 0..4);
        assert_eq!(visible_range(0, 12, 1, Some(7)), 7..8);
        assert_eq!(visible_range(7, 8, 4, None), 4..8);
    }

    fn click(app: &mut App, ctx: &Context, pos: Pos2) {
        for pressed in [true, false] {
            frame(
                app,
                ctx,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ],
            );
        }
    }

    #[test]
    #[ignore = "requires a local shell and working PTY"]
    fn duplicate_tabs_are_independent() {
        let ctx = Context::default();
        let mut app = App::empty();
        app.home(&ctx);
        let server = Server {
            name: "Lab".into(),
            host: "127.0.0.1".into(),
            ..Default::default()
        };
        app.servers.push(server);
        // Exercise the real sidebar twice, substituting a local PTY for network access.
        let sidebar = |app: &mut App, events: Vec<Event>| {
            let mut selected = None;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(400., 400.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| selected = app.sidebar(ui));
                },
            );
            if let Some(server) = selected {
                app.start(&ctx, Some(server), local_settings(), false);
            }
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text().contains("[Lab]") => {
                        Some(text.pos + vec2(8., 7.))
                    }
                    _ => None,
                })
                .unwrap()
        };
        let pos = sidebar(&mut app, vec![]);
        let open = |app: &mut App| {
            for pressed in [true, false] {
                sidebar(
                    app,
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        },
                    ],
                );
            }
        };
        open(&mut app);
        let first = app.active;
        open(&mut app);
        let second = app.active;
        assert_ne!(first, second);
        let press = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers {
                ctrl: true,
                command: true,
                ..Default::default()
            },
        };
        for (key, expected) in [
            (egui::Key::PageDown, 0),
            (egui::Key::PageUp, second),
            (egui::Key::PageUp, first),
            (egui::Key::PageDown, second),
        ] {
            frame(&mut app, &ctx, vec![press(key)]);
            assert_eq!(app.active, expected);
        }
        assert_eq!(app.active, second);
        assert_eq!(app.sessions.len(), 3);
        let narrow = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(298., 400.))),
            ..Default::default()
        };
        let output = ctx.run(narrow, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                app.tabs(ui, false);
                assert!(ui.min_rect().right() <= 291., "{:?}", ui.min_rect());
            });
        });
        assert!(output.shapes.iter().any(
            |shape| matches!(&shape.shape,egui::Shape::Text(t) if t.galley.text()=="2 · Lab")
        ));
        assert_eq!(app.first_tab, 1);
        frame(&mut app, &ctx, vec![]);
        let points = frame(&mut app, &ctx, vec![]);
        assert_eq!(points.len(), 3, "{points:?}");
        click(&mut app, &ctx, points[0]);
        assert_eq!(app.active, 0);
        click(&mut app, &ctx, points[1]);
        assert_eq!(app.active, first);
        click(&mut app, &ctx, points[2] + vec2(138., 0.));
        assert_eq!(app.active, first);
        assert!(!app.sessions.contains_key(&second));
        click(&mut app, &ctx, points[1] + vec2(138., 0.));
        assert_eq!(app.active, 0);
        assert_eq!(app.sessions.len(), 1);
    }
}
