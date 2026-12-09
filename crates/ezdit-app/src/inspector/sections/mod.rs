//! Inspector cards, one module per card.
//!
//! Each card is a pure function of the host state; handlers edit the document through
//! [`super::Host`] so the store owns undo and transactions.

pub mod appearance;
pub mod audio;
pub mod background;
pub mod blur;
pub mod captions;
pub mod crop;
pub mod cursor;
pub mod keys;
pub mod project;
pub mod transform;
pub mod webcam;
pub mod zoom;
pub mod zoom_segment;
