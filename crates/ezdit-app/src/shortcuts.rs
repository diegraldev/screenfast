//! One shortcut table for the whole shell.
//!
//! `Key::Command(c)` is Rune's platform-primary chord (⌘ on macOS, Ctrl elsewhere), so the same
//! table works everywhere and labels adapt. Overlays claim keys before this dispatcher runs.

use rune::{Key, KeyEvent};

/// A shell action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Open the command palette.
    Palette,
    /// Play or pause the transport.
    TogglePlay,
    /// Open the export dialog.
    Export,
    /// Show the shortcut cheatsheet.
    Cheatsheet,
    /// Collapse or expand the media panel.
    ToggleMedia,
    /// Collapse or expand the inspector.
    ToggleInspector,
    /// Collapse or expand the timeline.
    ToggleTimeline,
    /// Toggle the dev performance overlay.
    TogglePerf,
    /// Undo the last edit.
    Undo,
    /// Redo the next edit.
    Redo,
    /// Flush autosave now.
    Save,
    /// Import media.
    Import,
    /// Generate captions with Whisper.
    Captions,
    /// Record a voiceover take.
    Voiceover,
    /// Open settings.
    Settings,
    /// Close the topmost overlay.
    Dismiss,
}

/// Whether the platform uses ⌘ for chords.
#[must_use]
pub fn is_mac() -> bool {
    cfg!(target_os = "macos")
}

/// Formats a chord for display, e.g. `["Mod", "Shift", "Z"]` → `⌘⇧Z` or `Ctrl Shift Z`.
#[must_use]
pub fn label(keys: &[&str]) -> String {
    if is_mac() {
        keys.iter()
            .map(|key| match *key {
                "Mod" => "⌘",
                "Shift" => "⇧",
                "Alt" => "⌥",
                "Ctrl" => "⌃",
                other => other,
            })
            .collect()
    } else {
        keys.join(" ")
    }
}

/// Maps a key event to a shell action.
#[must_use]
pub fn action_for(event: &KeyEvent) -> Option<Action> {
    let mods = event.mods;
    match &event.key {
        Key::Command('k') => Some(Action::Palette),
        Key::Command('e') => Some(Action::Export),
        Key::Command('/') => Some(Action::Cheatsheet),
        Key::Command('b') => Some(Action::ToggleMedia),
        Key::Command('i') => Some(Action::ToggleInspector),
        Key::Command('j') => Some(Action::ToggleTimeline),
        Key::Command('z') if mods.shift => Some(Action::Redo),
        Key::Command('z') => Some(Action::Undo),
        Key::Command('y') if !mods.shift => Some(Action::Redo),
        // Off macOS Ctrl+Y *is* `Command('y')`; on macOS it arrives as plain text
        // with the Ctrl modifier, so accept that form too.
        Key::Text(text) if text == "y" && mods.ctrl && !mods.cmd => Some(Action::Redo),
        Key::Command('s') => Some(Action::Save),
        Key::Command('o') => Some(Action::Import),
        Key::Command('c') if mods.shift => Some(Action::Captions),
        Key::Command('v') if mods.shift => Some(Action::Voiceover),
        Key::Command(',') => Some(Action::Settings),
        Key::Function(12) => Some(Action::TogglePerf),
        Key::Escape => Some(Action::Dismiss),
        Key::Text(text) if text == " " && !mods.alt && !mods.ctrl => Some(Action::TogglePlay),
        Key::Text(text) if text == "?" => Some(Action::Cheatsheet),
        _ => None,
    }
}

/// A row in the cheatsheet.
pub struct Shortcut {
    /// Display chord.
    pub keys: String,
    /// What it does.
    pub action: &'static str,
}

/// Every shortcut, grouped for the cheatsheet dialog.
#[must_use]
pub fn cheatsheet() -> Vec<Shortcut> {
    vec![
        Shortcut {
            keys: label(&["Mod", "K"]),
            action: "Command palette",
        },
        Shortcut {
            keys: "Space".to_string(),
            action: "Play / pause",
        },
        Shortcut {
            keys: label(&["Mod", "E"]),
            action: "Export MP4",
        },
        Shortcut {
            keys: label(&["Mod", "O"]),
            action: "Import media",
        },
        Shortcut {
            keys: label(&["Mod", "S"]),
            action: "Save now",
        },
        Shortcut {
            keys: label(&["Mod", "Z"]),
            action: "Undo",
        },
        Shortcut {
            keys: label(&["Mod", "Shift", "Z"]),
            action: "Redo",
        },
        Shortcut {
            keys: label(&["Ctrl", "Y"]),
            action: "Redo",
        },
        Shortcut {
            keys: label(&["Mod", "B"]),
            action: "Toggle media panel",
        },
        Shortcut {
            keys: label(&["Mod", "I"]),
            action: "Toggle inspector",
        },
        Shortcut {
            keys: label(&["Mod", "J"]),
            action: "Toggle timeline",
        },
        Shortcut {
            keys: label(&["Mod", "/"]),
            action: "Keyboard shortcuts",
        },
        Shortcut {
            keys: "F12".to_string(),
            action: "Performance overlay",
        },
        Shortcut {
            keys: "Esc".to_string(),
            action: "Close overlay",
        },
        Shortcut {
            keys: label(&["Mod", "Shift", "C"]),
            action: "Generate captions",
        },
        Shortcut {
            keys: label(&["Mod", "Shift", "V"]),
            action: "Record voiceover",
        },
        Shortcut {
            keys: label(&["Mod", ","]),
            action: "Settings",
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Mods;

    fn event(key: Key) -> KeyEvent {
        KeyEvent {
            key,
            mods: Mods::default(),
        }
    }

    #[test]
    fn space_toggles_playback() {
        assert_eq!(
            action_for(&event(Key::Text(" ".into()))),
            Some(Action::TogglePlay)
        );
    }

    #[test]
    fn command_chords_map_to_actions() {
        assert_eq!(action_for(&event(Key::Command('k'))), Some(Action::Palette));
        assert_eq!(action_for(&event(Key::Command('e'))), Some(Action::Export));
        assert_eq!(action_for(&event(Key::Command('z'))), Some(Action::Undo));
    }

    #[test]
    fn ctrl_y_and_mod_s() {
        assert_eq!(action_for(&event(Key::Command('y'))), Some(Action::Redo));
        assert_eq!(action_for(&event(Key::Command('s'))), Some(Action::Save));
        let ctrl_y = KeyEvent {
            key: Key::Text("y".into()),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        };
        assert_eq!(action_for(&ctrl_y), Some(Action::Redo));
        // Plain "y" and "s" typing are not chords (the timeline owns bare "s").
        assert_eq!(action_for(&event(Key::Text("y".into()))), None);
        assert_eq!(action_for(&event(Key::Text("s".into()))), None);
    }

    #[test]
    fn shift_redo() {
        let shift = KeyEvent {
            key: Key::Command('z'),
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        };
        assert_eq!(action_for(&shift), Some(Action::Redo));
    }

    #[test]
    fn function_twelve_toggles_perf() {
        assert_eq!(
            action_for(&event(Key::Function(12))),
            Some(Action::TogglePerf)
        );
    }

    #[test]
    fn labels_use_the_platform_modifier() {
        let text = label(&["Mod", "K"]);
        assert!(text.contains('K'));
        assert!(text.contains('⌘') || !is_mac());
    }
}
