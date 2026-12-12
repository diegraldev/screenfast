//! Selection channel for non-clip timeline items.

use serde::{Deserialize, Serialize};

/// What is selected on the timeline.
///
/// This is the unified item type for timeline selection: a clip, an effects-lane
/// block (zoom, blur, camera focus) or a text-lane block (caption, keystroke).
/// Multi-selections (e.g. a marquee box spanning several lanes) hold a set of
/// these values alongside the clip set in the app's timeline state.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "camelCase")]
pub enum TimelineSelection {
    /// A clip.
    Clip(String),
    /// A zoom block.
    Zoom(String),
    /// A blur block.
    Blur(String),
    /// A camera fullscreen / spotlight segment.
    CameraFocus(String),
    /// A caption block.
    Caption(String),
    /// A keystroke chip.
    Keystroke(String),
}

type Listener = Box<dyn FnMut() + Send>;

/// A tiny observable selection store with notification de-duplication.
#[derive(Default)]
pub struct TimelineSelectionStore {
    current: Option<TimelineSelection>,
    listeners: Vec<(u64, Listener)>,
    next_listener: u64,
}

impl TimelineSelectionStore {
    /// Creates an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            current: None,
            listeners: Vec::new(),
            next_listener: 1,
        }
    }

    /// Borrows the current selection.
    #[must_use]
    pub fn get(&self) -> Option<&TimelineSelection> {
        self.current.as_ref()
    }

    /// Replaces the selection and notifies listeners when it actually changed.
    pub fn set(&mut self, next: Option<TimelineSelection>) {
        if self.current == next {
            return;
        }
        self.current = next;
        for (_, listener) in &mut self.listeners {
            listener();
        }
    }

    /// Subscribes to changes. Returns an id for [`TimelineSelectionStore::unsubscribe`].
    pub fn subscribe(&mut self, listener: impl FnMut() + Send + 'static) -> u64 {
        let id = self.next_listener;
        self.next_listener += 1;
        self.listeners.push((id, Box::new(listener)));
        id
    }

    /// Removes a listener registered with [`TimelineSelectionStore::subscribe`].
    pub fn unsubscribe(&mut self, id: u64) {
        self.listeners.retain(|(listener_id, _)| *listener_id != id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_selection_is_distinct_from_caption_selection() {
        // Regression: blur used to ride the caption variant because the shared
        // enum had no blur case, so a blur selection looked like a caption one.
        let blur = TimelineSelection::Blur("blur-1".to_owned());
        assert_ne!(blur, TimelineSelection::Caption("blur-1".to_owned()));
        let value = serde_json::to_value(&blur).expect("selection serialises");
        assert_eq!(value["type"], "blur");
        let round_tripped: TimelineSelection =
            serde_json::from_value(value).expect("selection deserialises");
        assert_eq!(round_tripped, blur);
    }
}
