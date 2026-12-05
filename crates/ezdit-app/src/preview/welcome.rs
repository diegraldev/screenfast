//! The empty-preview hero.
//!
//! A project with nothing on the timeline shows exactly two actions: **Record** (the primary,
//! bone-coloured action) and **Import**. There are deliberately no shortcut hints, keycaps or
//! secondary copy here — the preview is the first thing a new project shows, and it should read
//! as a clean canvas rather than a cheat sheet.

use rune::{El, el, row};

use crate::app::App;
use crate::theme::palette;
use crate::ui::{self, Size, Variant};

/// Builds the empty-stage overlay with the two starting actions.
pub fn welcome() -> El {
    let p = palette();
    el().key("welcome")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(p.canvas.alpha(0.94))
        .items_center()
        .justify_center()
        .child(
            row()
                .gap(10.0)
                .items_center()
                .child(
                    ui::button("Record", Variant::Primary, Size::Lg, |s: &mut App| {
                        s.open_recorder_setup();
                    })
                    .key("welcome/record"),
                )
                .child(
                    ui::button("Import", Variant::Secondary, Size::Lg, |s: &mut App| {
                        s.import_media();
                    })
                    .key("welcome/import"),
                ),
        )
}

#[cfg(test)]
mod tests {
    use crate::app::{self, App};
    use ezdit_model::{Project, ProjectId, Store};
    use rune::{Env, Runtime};

    #[test]
    fn empty_preview_offers_only_record_and_import() {
        let mut rt = Runtime::new(App::new(), app::view, (1440.0, 900.0), Env::new(true, 1.0));
        rt.update(|state, _| {
            state.store = Store::new(Project::blank(ProjectId::from("empty"), "Untitled"));
        });
        rt.frame(0.0);
        assert!(
            rt.find("welcome/record").is_some(),
            "the primary Record action is on the empty preview"
        );
        assert!(
            rt.find("welcome/import").is_some(),
            "the Import action is on the empty preview"
        );
        assert!(
            rt.find("welcome/shortcuts").is_none(),
            "the empty preview carries no shortcut affordance"
        );
    }
}
