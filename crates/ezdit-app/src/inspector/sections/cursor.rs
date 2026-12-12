//! Cursor card: the synthetic cursor toggle and size.
//!
//! The balanced default cursor (smooth spring path, subtle velocity-gated
//! motion blur, automatic 2.0 s idle-hide when a clip stores no
//! `cursorIdleHide`) needs no tuning controls, so the card is deliberately
//! minimal: just the toggle and the size slider.

use ezdit_model::{Clip, ClipEffects, ClipKind, ClipPatch};
use rune::{El, col};

use super::super::{Host, Section, widgets};

/// Builds the general cursor card for the primary screen/video clip.
pub fn general<S: Host>(state: &S) -> El {
    let selected = state
        .selected_clip()
        .and_then(|id| state.project().find_clip(&id))
        .filter(|clip| matches!(clip.kind, ClipKind::Screen | ClipKind::Video))
        .cloned();
    let clip = selected.or_else(|| {
        state
            .project()
            .clips()
            .find(|clip| matches!(clip.kind, ClipKind::Screen | ClipKind::Video))
            .cloned()
    });
    match clip {
        Some(clip) => view(state, &clip),
        None => widgets::note(
            "Import or record a screen take to style the synthetic cursor and its size.",
        ),
    }
}

/// Builds the cursor card.
pub fn view<S: Host>(state: &S, clip: &Clip) -> El {
    let effects = clip.effects;
    let is_screen = clip.kind == ClipKind::Screen;
    let size = effects.cursor_size.unwrap_or(1.0);
    let target = clip.id.clone();

    let cursor_id = target.clone();
    let cursor = crate::ui::toggle("Synthetic cursor", effects.cursor, move |s: &mut S, on| {
        s.edit_clip(
            "Synthetic cursor",
            &cursor_id,
            ClipPatch {
                effects: Some(ClipEffects {
                    cursor: on,
                    ..effects
                }),
                ..Default::default()
            },
        );
    });

    let size_id = target.clone();
    let size_slider = widgets::slider(
        state,
        "cursor/size",
        "Cursor size",
        (size * 100.0) as f32,
        20.0,
        400.0,
        "%",
        false,
        move |s, value| {
            s.edit_clip(
                "Cursor size",
                &size_id,
                ClipPatch {
                    effects: Some(ClipEffects {
                        cursor_size: Some(value as f64 / 100.0),
                        ..effects
                    }),
                    ..Default::default()
                },
            );
        },
    );

    let can_regenerate = state.can_regenerate_auto_edit(&target);
    let regen_id = target.clone();
    let regenerate = move |s: &mut S| s.regenerate_auto_edit(&regen_id);
    let reset_id = target;
    let reset = Box::new(move |s: &mut S| {
        s.edit_clip(
            "Reset cursor",
            &reset_id,
            ClipPatch {
                effects: Some(ClipEffects {
                    cursor_style: None,
                    cursor_size: None,
                    cursor_idle_hide: None,
                    motion_blur: 0.0,
                    ..effects
                }),
                ..Default::default()
            },
        );
    });

    widgets::section(
        state,
        Section::Cursor,
        None,
        Some(("Reset cursor", reset)),
        move || {
            let mut body = col().gap(8.0);
            if is_screen {
                body = body
                    .child(cursor)
                    .child(size_slider)
                    .child({
                        let button = crate::ui::button(
                            "Auto-zoom from recording",
                            crate::ui::Variant::Secondary,
                            crate::ui::Size::Sm,
                            regenerate,
                        )
                        .w_full();
                        if can_regenerate {
                            button
                        } else {
                            button.disabled(true).opacity(0.4)
                        }
                    })
                    .child(widgets::note(
                        "Auto-zoom reads cursor telemetry from the recording and replaces the \
                         generated zoom blocks, keystroke chips and SFX for this clip. The \
                         balanced default cursor (smooth motion, subtle blur, hides after \
                         2s idle) and the size apply to preview and export.",
                    ));
            } else {
                body = body.child(widgets::note(
                    "The synthetic cursor only applies to screen recordings.",
                ));
            }
            body
        },
    )
}
