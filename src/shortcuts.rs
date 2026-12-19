use super::App;
use eframe::egui::{Context, Event, Key, KeyboardShortcut, Modifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    PreviousTab,
    NextTab,
}

// Keep key combinations here so UI hints and input handling stay in sync.
const BINDINGS: &[(KeyboardShortcut, Action)] = &[
    (
        KeyboardShortcut::new(Modifiers::CTRL, Key::PageUp),
        Action::PreviousTab,
    ),
    (
        KeyboardShortcut::new(Modifiers::CTRL, Key::PageDown),
        Action::NextTab,
    ),
];

impl Action {
    pub fn hint(self, ctx: &Context) -> String {
        BINDINGS
            .iter()
            .find(|(_, a)| *a == self)
            .map(|(shortcut, _)| ctx.format_shortcut(shortcut))
            .unwrap_or_default()
    }
}

fn take_actions(events: &mut Vec<Event>) -> Vec<Action> {
    let mut actions = Vec::new();
    events.retain(|event| {
        let Event::Key {
            key,
            modifiers,
            pressed,
            ..
        } = event
        else {
            return true;
        };
        let Some((_, action)) = BINDINGS.iter().find(|(shortcut, _)| {
            *key == shortcut.logical_key && modifiers.matches_exact(shortcut.modifiers)
        }) else {
            return true;
        };
        if *pressed {
            actions.push(*action);
        }
        false
    });
    actions
}

impl App {
    pub(super) fn handle_shortcuts(&mut self, ctx: &Context) {
        let actions = ctx.input_mut(|input| take_actions(&mut input.events));
        for action in actions {
            self.dispatch(action, ctx);
        }
    }

    pub(super) fn dispatch(&mut self, action: Action, ctx: &Context) {
        match action {
            Action::PreviousTab => self.cycle_tab(ctx, false),
            Action::NextTab => self.cycle_tab(ctx, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn consumes_only_bound_keys_in_order() {
        let key = |key, modifiers, pressed| Event::Key {
            key,
            modifiers,
            pressed,
            repeat: false,
            physical_key: None,
        };
        let ctrl = Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        let mut events = vec![
            key(Key::PageUp, ctrl, true),
            key(Key::PageUp, ctrl, false),
            key(Key::PageDown, ctrl, true),
            key(Key::PageDown, Modifiers::NONE, true),
            key(Key::PageUp, ctrl | Modifiers::SHIFT, true),
            Event::Text("x".into()),
        ];
        assert_eq!(
            take_actions(&mut events),
            [Action::PreviousTab, Action::NextTab]
        );
        assert_eq!(events.len(), 3);
        assert!(take_actions(&mut events).is_empty());
    }
}
