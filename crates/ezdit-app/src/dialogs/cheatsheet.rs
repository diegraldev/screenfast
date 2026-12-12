//! The keyboard shortcut cheatsheet.
//!
//! Shortcut data lives with the card for now; the shell's action table is the single source of
//! truth once T3.2 wires it. Display uses native modifier glyphs on macOS and spelled-out names
//! elsewhere.

use rune::tok::TextStyle;
use rune::{El, col, el, row, text};

use crate::theme::palette;
use crate::ui::{self, Size, Variant};

use super::common::keyed;

/// One shortcut.
pub struct Item {
    /// What it does.
    pub label: &'static str,
    /// Key chords; `Mod` is ⌘ on macOS and Ctrl elsewhere.
    pub keys: &'static [&'static str],
}

/// A titled group of shortcuts.
pub struct Group {
    /// Group heading.
    pub title: &'static str,
    /// Shortcuts in the group.
    pub items: &'static [Item],
}

/// Every group shown in the cheatsheet.
pub const GROUPS: &[Group] = &[
    Group {
        title: "Project",
        items: &[
            Item {
                label: "New project",
                keys: &["Mod", "N"],
            },
            Item {
                label: "Open project",
                keys: &["Mod", "O"],
            },
            Item {
                label: "Save",
                keys: &["Mod", "S"],
            },
            Item {
                label: "Import media",
                keys: &["Mod", "I"],
            },
            Item {
                label: "Export video",
                keys: &["Mod", "E"],
            },
        ],
    },
    Group {
        title: "Playback",
        items: &[
            Item {
                label: "Play / pause",
                keys: &["Space"],
            },
            Item {
                label: "Step one frame",
                keys: &["←", "→"],
            },
            Item {
                label: "Jump to start",
                keys: &["Home"],
            },
            Item {
                label: "Jump to end",
                keys: &["End"],
            },
            Item {
                label: "Loop selection",
                keys: &["L"],
            },
        ],
    },
    Group {
        title: "Editing",
        items: &[
            Item {
                label: "Undo",
                keys: &["Mod", "Z"],
            },
            Item {
                label: "Redo",
                keys: &["Mod", "Shift", "Z"],
            },
            Item {
                label: "Split at playhead",
                keys: &["S"],
            },
            Item {
                label: "Delete selection",
                keys: &["Delete"],
            },
            Item {
                label: "Ripple delete",
                keys: &["Shift", "Delete"],
            },
        ],
    },
    Group {
        title: "Timeline",
        items: &[
            Item {
                label: "Zoom in / out",
                keys: &["Mod", "+ / −"],
            },
            Item {
                label: "Zoom to fit",
                keys: &["F"],
            },
            Item {
                label: "Add marker",
                keys: &["M"],
            },
            Item {
                label: "Snap toggle",
                keys: &["N"],
            },
            Item {
                label: "Nudge clip",
                keys: &["Alt", "←", "→"],
            },
        ],
    },
    Group {
        title: "View",
        items: &[
            Item {
                label: "Command palette",
                keys: &["Mod", "K"],
            },
            Item {
                label: "Keyboard shortcuts",
                keys: &["?"],
            },
            Item {
                label: "Toggle inspector",
                keys: &["Mod", "2"],
            },
            Item {
                label: "Toggle media bin",
                keys: &["Mod", "1"],
            },
            Item {
                label: "Full-screen preview",
                keys: &["Mod", "Enter"],
            },
        ],
    },
    Group {
        title: "Captions & audio",
        items: &[
            Item {
                label: "Generate captions",
                keys: &["Mod", "Shift", "C"],
            },
            Item {
                label: "Record voiceover",
                keys: &["Mod", "Shift", "V"],
            },
            Item {
                label: "Mute / unmute track",
                keys: &["Shift", "M"],
            },
            Item {
                label: "Scrub a value",
                keys: &["Shift", "Alt", "drag"],
            },
            Item {
                label: "Settings",
                keys: &["Mod", ","],
            },
        ],
    },
];

/// Formats one key token for the current platform.
pub fn key_label(token: &str) -> String {
    let os = ezdit_scene::KeyLabelOs::current();
    match token {
        "Mod" => {
            if os == ezdit_scene::KeyLabelOs::MacOs {
                String::from("⌘")
            } else {
                String::from("Ctrl")
            }
        }
        "Meta" | "Cmd" | "Super" | "Win" => os.meta().to_string(),
        "Alt" | "Option" => os.alt().to_string(),
        "Shift" => os.shift().to_string(),
        "Ctrl" | "Control" => os.ctrl().to_string(),
        "Enter" => {
            if os == ezdit_scene::KeyLabelOs::MacOs {
                String::from("↩")
            } else {
                String::from("Enter")
            }
        }
        other => other.to_string(),
    }
}

/// Renders the card. `None` while closed.
pub fn view<S: 'static>(open: bool, close: fn(&mut S)) -> Option<El> {
    if !open {
        return None;
    }
    let p = palette();
    let half = GROUPS.len().div_ceil(2);
    let mut columns = row().w_full().gap(24.0);
    for (column, groups) in GROUPS.chunks(half).enumerate() {
        let mut section = col().grow(1.0).min_w(0.0).gap(14.0);
        for (offset, group) in groups.iter().enumerate() {
            let index = column * half + offset;
            section = section.child(group_view(index, group));
        }
        columns = columns.child(section);
    }

    let body = col().w_full().gap(14.0).child(columns).child(
        el().w_full()
            .padding(10.0)
            .radius(6.0)
            .fill(p.surface)
            .border(1.0, p.line)
            .child(
                text(
                    "Pro tip. Drag any numeric value in the inspector to scrub it. Hold Shift \
                         for coarse steps and Alt for fine ones.",
                )
                .font(TextStyle::new(10.5, 430.0))
                .color(p.faint)
                .wrap(),
            ),
    );

    let footer = row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(
            text("Shortcuts pause while you type in a field or a dialog is open.")
                .font(TextStyle::new(10.0, 430.0))
                .color(p.faint)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(el().grow(1.0))
        .child(keyed(
            "cheatsheet/done",
            ui::button("Got it", Variant::Secondary, Size::Sm, close),
        ));

    ui::dialog(open, "Keyboard shortcuts", 660.0, body, Some(footer), close)
}

fn group_view(index: usize, group: &Group) -> El {
    let p = palette();
    let mut section = col()
        .key(format!("cheatsheet/group/{index}"))
        .w_full()
        .gap(1.0)
        .child(
            row().w_full().h(24.0).px(4.0).items_center().child(
                text(group.title)
                    .font(TextStyle::new(10.0, 600.0).tracking(0.9))
                    .color(p.faint),
            ),
        );
    for (row_index, item) in group.items.iter().enumerate() {
        let mut keys = row().items_center().gap(4.0);
        for key in item.keys {
            keys = keys.child(ui::kbd(key_label(key)));
        }
        section = section.child(
            row()
                .key(format!("cheatsheet/{index}/{row_index}"))
                .w_full()
                .h(28.0)
                .px(4.0)
                .items_center()
                .justify_between()
                .gap(10.0)
                .radius(4.0)
                .hover_fill(p.raised)
                .child(
                    text(item.label)
                        .font(TextStyle::new(11.5, 440.0))
                        .color(p.muted)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(keys),
        );
    }
    section
}

#[cfg(test)]
mod tests {
    use rune::{Cx, Env, Runtime, el};

    use super::*;

    struct Harness {
        open: bool,
    }

    fn close(state: &mut Harness) {
        state.open = false;
    }

    fn view(state: &Harness, _cx: &mut Cx<Harness>) -> El {
        let mut root = el().w_full().h_full().fill(palette().canvas);
        if let Some(dialog) = super::view(state.open, close) {
            root = root.child(dialog);
        }
        root
    }

    fn runtime() -> Runtime<Harness> {
        let mut rt = Runtime::new(
            Harness { open: true },
            view,
            (1000.0, 760.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    }

    fn tap(rt: &mut Runtime<Harness>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is laid out"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
    }

    #[test]
    fn every_group_and_row_is_laid_out() {
        let rt = runtime();
        assert!(rt.find("dialog/Keyboard shortcuts").is_some());
        for index in 0..GROUPS.len() {
            assert!(
                rt.find(&format!("cheatsheet/group/{index}")).is_some(),
                "group {index} is laid out"
            );
        }
        assert!(rt.find("cheatsheet/0/0").is_some());
        assert!(rt.find("cheatsheet/5/4").is_some());
    }

    #[test]
    fn modifier_glyphs_follow_the_platform() {
        let label = key_label("Mod");
        if cfg!(target_os = "macos") {
            assert_eq!(label, "⌘");
        } else {
            assert_eq!(label, "Ctrl");
        }
        assert_eq!(key_label("Space"), "Space");
    }

    #[test]
    fn got_it_dismisses() {
        let mut rt = runtime();
        tap(&mut rt, "cheatsheet/done");
        assert!(!rt.state.open);
    }
}
