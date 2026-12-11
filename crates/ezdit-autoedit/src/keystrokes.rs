//! Keystroke overlays: turn raw key events into clean, editable chips.
//!
//! Shortcuts keep their modifier names (`Ctrl+Shift+P`), fast printable keystrokes merge into
//! words, named keys get their own chip, and modifier-only presses are never rendered.
//!
//! By default the **smart hotkey filter** is on: regular typing prose never becomes a chip.
//! Modifier combos and special command keys always pass; bare single-character keys pass
//! only as isolated shortcut presses (quiet either side, never part of a typing burst).
//! Set [`KeystrokeOptions::smart_filter`] to `false` for the legacy typing-merge behaviour.
//!
//! The module also owns the pure project edit that maps a clip's telemetry onto the Keys lane:
//! `(project, clip, telemetry) -> project` in one undo entry.

use ezdit_core::{KeyLabelOs, KeyModifiers, KeystrokeId, TelemetryEvent, TelemetryTrack};
use ezdit_model::{Clip, KeystrokeChip, KeystrokeKind, Project};

fn clamp(value: f64, min: f64, max: f64) -> f64 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

fn format_id_prefix(prefix: &str, clip_id: &str) -> String {
    format!("{prefix}-{clip_id}-")
}

/// Shortest keystroke block the schema accepts, seconds.
pub const MIN_KEYSTROKE_DURATION: f64 = 0.15;

/// Quiet gap (seconds) either side of a bare keypress for it to count as an
/// isolated shortcut press rather than part of flowing typing.
pub const SMART_ISOLATED_QUIET_SECS: f64 = 0.45;
/// Window (seconds) in which 3+ bare alphanumeric presses are a typing burst.
pub const SMART_BURST_WINDOW_SECS: f64 = 1.5;
/// Burst size that disqualifies a bare press from being an isolated shortcut.
pub const SMART_BURST_MIN_KEYS: usize = 3;

/// Tuning for [`build_keystroke_chips`].
#[derive(Clone, Debug, PartialEq)]
pub struct KeystrokeOptions {
    /// Consecutive printable keys closer than this merge into one chip, seconds.
    pub merge_gap: f64,
    /// Keep a typing chip visible this long after its last key, seconds.
    pub typing_hold: f64,
    /// Shortcut display time, seconds.
    pub shortcut_hold: f64,
    /// Named-key display time, seconds.
    pub key_hold: f64,
    /// Drop plain typing chips entirely (privacy / cleaner demo).
    pub hide_typing: bool,
    /// Hard cap on returned chips. Shortcuts win, then named keys, then typing.
    pub max_chips: usize,
    /// Longest merged typing text before a new chip starts.
    pub max_typing_length: usize,
    /// Label modifier keys as glyphs instead of words.
    pub modifier_glyphs: bool,
    /// OS whose modifier names are shown.
    pub label_os: KeyLabelOs,
    /// Smart hotkey filter: never render regular typing prose. Modifier combos
    /// and special command keys always pass; bare single-character keys pass
    /// only as isolated shortcut presses (see [`build_keystroke_chips`]).
    pub smart_filter: bool,
}

impl Default for KeystrokeOptions {
    fn default() -> Self {
        Self {
            merge_gap: 0.8,
            typing_hold: 0.3,
            shortcut_hold: 1.4,
            key_hold: 0.9,
            hide_typing: false,
            max_chips: 12,
            max_typing_length: 32,
            modifier_glyphs: false,
            label_os: KeyLabelOs::current(),
            smart_filter: true,
        }
    }
}

/// Options for [`plan_keystroke_blocks`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeystrokeGenerateOptions {
    /// Show modifier glyphs (`⌘ K`) instead of words (`Cmd+K`).
    pub glyphs: bool,
    /// OS whose modifier names are shown.
    pub label_os: KeyLabelOs,
    /// Drop plain typing chips and keep shortcuts/named keys only.
    pub hide_typing: bool,
    /// Cap on generated blocks.
    pub max_chips: usize,
    /// Replace blocks previously generated for this clip.
    pub replace_existing: bool,
    /// Smart hotkey filter (see [`KeystrokeOptions::smart_filter`]).
    pub smart_filter: bool,
}

impl Default for KeystrokeGenerateOptions {
    fn default() -> Self {
        Self {
            glyphs: true,
            label_os: KeyLabelOs::current(),
            hide_typing: false,
            max_chips: 400,
            replace_existing: true,
            smart_filter: true,
        }
    }
}

/// Result of applying or clearing generated keystroke blocks.
#[derive(Clone, Debug)]
pub struct KeystrokeGenerateResult {
    /// The updated project.
    pub project: Project,
    /// Number of blocks added.
    pub added: usize,
    /// Number of blocks removed.
    pub removed: usize,
}

struct TypingDraft {
    start: f64,
    last: f64,
    chars: Vec<String>,
    modifiers: KeyModifiers,
}

fn is_modifier_key(key: &str) -> bool {
    matches!(
        key,
        "Control"
            | "Shift"
            | "Alt"
            | "Meta"
            | "AltGraph"
            | "CapsLock"
            | "Fn"
            | "FnLock"
            | "Hyper"
            | "Super"
            | "OS"
    )
}

fn is_printable(key: &str) -> bool {
    key.encode_utf16().count() == 1 && key != "\u{0}"
}

/// Special command keys that always earn a chip on their own (no modifiers
/// needed): Esc, F1–F12, PrintScreen, Delete and Insert.
fn is_command_key(key: &str, code: &str) -> bool {
    fn is_function_key(value: &str) -> bool {
        value
            .strip_prefix('F')
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
            && value[1..]
                .parse::<u32>()
                .is_ok_and(|number| (1..=12).contains(&number))
    }
    is_function_key(key)
        || is_function_key(code)
        || matches!(key, "Escape" | "Esc" | "PrintScreen" | "Delete" | "Insert")
        || matches!(code, "PrintScreen" | "Delete" | "Insert")
}

/// A bare (modifier-free except maybe Shift) single alphanumeric character:
/// the stuff flowing prose is made of.
fn is_bare_alphanumeric(key: &str, modifiers: &KeyModifiers) -> bool {
    !modifiers.ctrl
        && !modifiers.meta
        && !modifiers.alt
        && key.chars().count() == 1
        && key.chars().next().is_some_and(|c| c.is_alphanumeric())
}

/// Times of every bare alphanumeric press in the track, repeat-suppressed and
/// sorted. This is the context the smart filter judges isolation against.
fn bare_alphanumeric_times(track: &TelemetryTrack) -> Vec<f64> {
    let mut times = Vec::new();
    let mut last_key = String::new();
    let mut last_time = f64::NEG_INFINITY;
    for event in &track.events {
        let TelemetryEvent::Key {
            t,
            key,
            modifiers,
            down,
            ..
        } = event
        else {
            continue;
        };
        if !*down || !t.is_finite() {
            continue;
        }
        if key == &last_key && *t - last_time < 0.05 {
            continue;
        }
        last_key.clone_from(key);
        last_time = *t;
        if is_modifier_key(key) {
            continue;
        }
        if is_bare_alphanumeric(key, modifiers) {
            times.push(*t);
        }
    }
    times.sort_by(f64::total_cmp);
    times
}

/// `[start, end]` intervals covered by a typing burst: any run of
/// [`SMART_BURST_MIN_KEYS`] bare alphanumeric presses spanning at most
/// [`SMART_BURST_WINDOW_SECS`] seconds.
fn burst_intervals(alphanumeric_times: &[f64]) -> Vec<(f64, f64)> {
    let mut intervals = Vec::new();
    if alphanumeric_times.len() >= SMART_BURST_MIN_KEYS {
        for window in alphanumeric_times.windows(SMART_BURST_MIN_KEYS) {
            let (Some(&first), Some(&last)) = (window.first(), window.last()) else {
                continue;
            };
            if last - first <= SMART_BURST_WINDOW_SECS {
                intervals.push((first, last));
            }
        }
    }
    intervals
}

/// `true` when a bare press at `t` is an isolated shortcut press: at least
/// [`SMART_ISOLATED_QUIET_SECS`] from the previous and next alphanumeric
/// presses, and not part of a burst of [`SMART_BURST_MIN_KEYS`]+ bare
/// alphanumeric keys inside any [`SMART_BURST_WINDOW_SECS`] window.
fn is_isolated_bare_press(t: f64, alphanumeric_times: &[f64], bursts: &[(f64, f64)]) -> bool {
    let before = alphanumeric_times.partition_point(|&time| time < t);
    if before > 0
        && let Some(&previous) = alphanumeric_times.get(before - 1)
        && t - previous < SMART_ISOLATED_QUIET_SECS
    {
        return false;
    }
    let after = alphanumeric_times.partition_point(|&time| time <= t);
    if let Some(&next) = alphanumeric_times.get(after)
        && next - t < SMART_ISOLATED_QUIET_SECS
    {
        return false;
    }
    // Inside any burst interval? Intervals are start-sorted; the widest reach
    // of all intervals starting at or before `t` decides.
    let started = bursts.partition_point(|&(start, _)| start <= t);
    !bursts[..started].iter().any(|&(_, end)| end >= t)
}

fn named_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "Enter" => "Enter",
        "Escape" => "Esc",
        "Backspace" => "Backspace",
        "Delete" => "Delete",
        "Tab" => "Tab",
        "ArrowUp" => "↑",
        "ArrowDown" => "↓",
        "ArrowLeft" => "←",
        "ArrowRight" => "→",
        "Home" => "Home",
        "End" => "End",
        "PageUp" => "PageUp",
        "PageDown" => "PageDown",
        "Insert" => "Insert",
        "ContextMenu" => "Menu",
        "PrintScreen" => "Print",
        "ScrollLock" => "Scroll",
        "Pause" => "Pause",
        "CapsLock" => "Caps",
        "NumLock" => "Num",
        _ => return None,
    })
}

fn key_label(key: &str, code: &str, upper: bool) -> String {
    if key == " " {
        return "Space".to_owned();
    }
    if let Some(named) = named_key(key) {
        return named.to_owned();
    }
    if key.encode_utf16().count() == 1 {
        return if upper {
            key.to_uppercase()
        } else {
            key.to_owned()
        };
    }
    // Fallback for media keys / IME descriptions: prefer the physical code.
    let from_code = code
        .strip_prefix("Key")
        .filter(|rest| rest.len() == 1 && rest.as_bytes()[0].is_ascii_uppercase())
        .map(str::to_owned)
        .or_else(|| {
            code.strip_prefix("Digit")
                .filter(|rest| rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit())
                .map(str::to_owned)
        });
    if let Some(label) = from_code {
        return if upper { label.to_uppercase() } else { label };
    }
    if key.chars().count() <= 8 {
        key.to_owned()
    } else {
        key.chars().take(8).collect()
    }
}

fn modifier_labels(modifiers: &KeyModifiers, glyphs: bool, os: KeyLabelOs) -> Vec<&'static str> {
    let mut labels = Vec::with_capacity(4);
    if modifiers.ctrl {
        labels.push(if glyphs { os.ctrl() } else { "Ctrl" });
    }
    if modifiers.shift {
        labels.push(if glyphs { os.shift() } else { "Shift" });
    }
    if modifiers.alt {
        labels.push(if glyphs { os.alt() } else { "Alt" });
    }
    if modifiers.meta {
        labels.push(if glyphs {
            os.meta()
        } else {
            match os {
                KeyLabelOs::MacOs => "Cmd",
                KeyLabelOs::Linux => "Super",
                KeyLabelOs::Windows => "Win",
            }
        });
    }
    labels
}

fn shortcut_text(event: &TelemetryEvent, glyphs: bool, os: KeyLabelOs) -> String {
    let TelemetryEvent::Key {
        key,
        code,
        modifiers,
        ..
    } = event
    else {
        return String::new();
    };
    let mut labels: Vec<String> = modifier_labels(modifiers, glyphs, os)
        .into_iter()
        .map(str::to_owned)
        .collect();
    labels.push(key_label(key, code, true));
    labels.join(if glyphs && os == KeyLabelOs::MacOs {
        ""
    } else {
        "+"
    })
}

fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

fn flush_typing(
    draft: Option<TypingDraft>,
    chips: &mut Vec<KeystrokeChip>,
    options: &KeystrokeOptions,
) -> Option<TypingDraft> {
    let draft = draft?;
    let text = collapse_whitespace(&draft.chars.concat());
    if text.is_empty() || options.hide_typing {
        return None;
    }
    let typing_hold = options.typing_hold.max(0.05);
    let start = draft.start;
    let end = (start + 0.4).max(draft.last + typing_hold);
    let key_count = u32::try_from(draft.chars.len()).unwrap_or(u32::MAX);
    let mut chars = text.chars();
    let display = if text.chars().count() > options.max_typing_length {
        let mut truncated: String = chars.by_ref().take(options.max_typing_length - 1).collect();
        truncated.push('…');
        truncated
    } else {
        text
    };
    chips.push(KeystrokeChip {
        id: KeystrokeId::from(format!("key-{}", chips.len())),
        start,
        end,
        text: display,
        kind: KeystrokeKind::Typing,
        keys: draft.chars,
        modifiers: draft.modifiers,
        key_count,
        extra: Default::default(),
    });
    None
}

fn limit_chips(mut chips: Vec<KeystrokeChip>, max_chips: usize) -> Vec<KeystrokeChip> {
    if chips.len() <= max_chips {
        return chips;
    }
    let rank = |chip: &KeystrokeChip| match chip.kind {
        KeystrokeKind::Shortcut => 3,
        KeystrokeKind::Key => 2,
        KeystrokeKind::Typing => 1,
    };
    chips.sort_by(|a, b| {
        rank(b)
            .cmp(&rank(a))
            .then_with(|| a.start.total_cmp(&b.start))
    });
    chips.truncate(max_chips);
    chips.sort_by(|a, b| a.start.total_cmp(&b.start));
    chips
}

/// Builds overlay chips from key-down events. Times are source seconds; `end` already includes
/// the display hold, so the renderer only needs to fade at the edges.
#[must_use]
pub fn build_keystroke_chips(
    track: &TelemetryTrack,
    options: &KeystrokeOptions,
) -> Vec<KeystrokeChip> {
    let merge_gap = options.merge_gap.max(0.05);
    let shortcut_hold = options.shortcut_hold.max(0.2);
    let key_hold = options.key_hold.max(0.2);
    let max_chips = options.max_chips.max(1);
    let max_typing_length = options.max_typing_length.max(4);

    // Smart-filter context: bare alphanumeric press times and typing bursts.
    // Computed once per generation (never per frame), allocation is fine here.
    let alphanumeric_times: Vec<f64> = if options.smart_filter {
        bare_alphanumeric_times(track)
    } else {
        Vec::new()
    };
    let bursts = burst_intervals(&alphanumeric_times);

    let mut chips: Vec<KeystrokeChip> = Vec::new();
    let mut typing: Option<TypingDraft> = None;
    let mut last_key = String::new();
    let mut last_key_time = f64::NEG_INFINITY;

    for event in &track.events {
        let TelemetryEvent::Key {
            t,
            key,
            code,
            modifiers,
            down,
        } = event
        else {
            continue;
        };
        if !*down || !t.is_finite() {
            continue;
        }
        // Ignore OS key-repeat storms; a real double press is >50 ms apart.
        if key == &last_key && *t - last_key_time < 0.05 {
            continue;
        }
        last_key.clone_from(key);
        last_key_time = *t;
        if is_modifier_key(key) {
            continue;
        }

        // Modifier combos always pass the smart filter when they carry a real
        // command/control chord: Ctrl/Cmd/Alt with anything, or Shift with a
        // non-printable key (Shift+Tab, Shift+F5, …). Shift+letter is just
        // capitalised typing and stays on the prose path.
        let shortcut = modifiers.ctrl
            || modifiers.meta
            || modifiers.alt
            || (options.smart_filter && modifiers.shift && !is_printable(key));

        if shortcut {
            flush_typing(typing.take(), &mut chips, options);
            chips.push(KeystrokeChip {
                id: KeystrokeId::from(format!("key-{}", chips.len())),
                start: *t,
                end: *t + shortcut_hold,
                text: shortcut_text(event, options.modifier_glyphs, options.label_os),
                kind: KeystrokeKind::Shortcut,
                keys: vec![key_label(key, code, true)],
                modifiers: *modifiers,
                key_count: 1,
                extra: Default::default(),
            });
            continue;
        }

        if is_printable(key) {
            if options.smart_filter {
                // Bare single-character keys (letters, Space, punctuation):
                // keep only isolated shortcut presses, drop flowing prose.
                if is_isolated_bare_press(*t, &alphanumeric_times, &bursts) {
                    let label = key_label(key, code, true);
                    chips.push(KeystrokeChip {
                        id: KeystrokeId::from(format!("key-{}", chips.len())),
                        start: *t,
                        end: *t + key_hold,
                        text: label.clone(),
                        kind: KeystrokeKind::Key,
                        keys: vec![label],
                        modifiers: *modifiers,
                        key_count: 1,
                        extra: Default::default(),
                    });
                }
                continue;
            }
            let merge = typing.as_mut().filter(|draft| {
                *t - draft.last <= merge_gap && draft.chars.len() < max_typing_length
            });
            if let Some(draft) = merge {
                draft.chars.push(key.clone());
                draft.last = *t;
            } else {
                flush_typing(typing.take(), &mut chips, options);
                typing = Some(TypingDraft {
                    start: *t,
                    last: *t,
                    chars: vec![key.clone()],
                    modifiers: *modifiers,
                });
            }
            continue;
        }

        flush_typing(typing.take(), &mut chips, options);
        // Named keys and special command keys (Esc, F1–F12, PrintScreen,
        // Delete, Insert) always earn a chip. In smart mode exotic non-named
        // keys (media/IME descriptions) are dropped instead of guessed at.
        let keep_named =
            !options.smart_filter || is_command_key(key, code) || named_key(key).is_some();
        if keep_named {
            let label = key_label(key, code, true);
            chips.push(KeystrokeChip {
                id: KeystrokeId::from(format!("key-{}", chips.len())),
                start: *t,
                end: *t + key_hold,
                text: label.clone(),
                kind: KeystrokeKind::Key,
                keys: vec![label],
                modifiers: *modifiers,
                key_count: 1,
                extra: Default::default(),
            });
        }
    }

    flush_typing(typing.take(), &mut chips, options);
    chips.sort_by(|a, b| a.start.total_cmp(&b.start));
    limit_chips(chips, max_chips)
}

/// Human-readable modifier summary for the current OS, shared by the inspector.
#[must_use]
pub fn describe_modifiers(modifiers: &KeyModifiers, glyphs: bool) -> String {
    describe_modifiers_for(modifiers, glyphs, KeyLabelOs::current())
}

/// Human-readable modifier summary for one OS.
#[must_use]
pub fn describe_modifiers_for(modifiers: &KeyModifiers, glyphs: bool, os: KeyLabelOs) -> String {
    let labels = modifier_labels(modifiers, glyphs, os);
    if labels.is_empty() {
        "None".to_owned()
    } else {
        labels.join(if glyphs && os == KeyLabelOs::MacOs {
            ""
        } else {
            "+"
        })
    }
}

/// Clamps a chip after a manual timeline edit, keeping it valid and non-negative.
#[must_use]
pub fn normalize_chip(chip: &KeystrokeChip, duration: f64) -> KeystrokeChip {
    let mut next = chip.clone();
    next.start = clamp(chip.start, 0.0, duration.max(0.0));
    next.end = clamp(
        chip.end.max(next.start + 0.1),
        next.start,
        (next.start + 0.1).max(duration),
    );
    next
}

struct ClipWindow {
    start: f64,
    end: f64,
    source_in: f64,
}

fn window_of(clip: &Clip) -> ClipWindow {
    let start = clip.start.max(0.0);
    ClipWindow {
        start,
        end: start + clip.duration.max(0.0),
        source_in: clip.source_in.max(0.0),
    }
}

fn source_to_timeline(window: &ClipWindow, source_time: f64) -> f64 {
    window.start - window.source_in + source_time
}

fn find_clip<'a>(project: &'a Project, clip_id: &str) -> Option<&'a Clip> {
    project
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .find(|clip| clip.id.as_str() == clip_id)
}

/// Builds the overlay blocks for a clip's telemetry window.
///
/// Partially visible chips are clamped to the clip; chips fully outside are dropped.
#[must_use]
pub fn plan_keystroke_blocks(
    clip: &Clip,
    telemetry: &TelemetryTrack,
    options: &KeystrokeGenerateOptions,
) -> Vec<KeystrokeChip> {
    let window = window_of(clip);
    let chips = build_keystroke_chips(
        telemetry,
        &KeystrokeOptions {
            modifier_glyphs: options.glyphs,
            label_os: options.label_os,
            hide_typing: options.hide_typing,
            smart_filter: options.smart_filter,
            max_chips: options.max_chips.max(1),
            ..KeystrokeOptions::default()
        },
    );
    let prefix = format_id_prefix("key", clip.id.as_str());
    let mut blocks = Vec::with_capacity(chips.len());
    for (index, chip) in chips.iter().enumerate() {
        let mapped_start = source_to_timeline(&window, chip.start);
        let mapped_end = source_to_timeline(&window, chip.end);
        if mapped_end <= window.start || mapped_start >= window.end {
            continue;
        }
        let start = window.start.max(mapped_start);
        let end = (start + MIN_KEYSTROKE_DURATION).max(window.end.min(mapped_end));
        if end <= start {
            continue;
        }
        blocks.push(KeystrokeChip {
            id: KeystrokeId::from(format!("{prefix}{index}")),
            start,
            end,
            ..chip.clone()
        });
    }
    blocks
}

/// Adds or replaces the overlay blocks generated from a clip's telemetry.
#[must_use]
pub fn apply_keystrokes_from_telemetry(
    project: &Project,
    clip_id: &str,
    telemetry: &TelemetryTrack,
    options: &KeystrokeGenerateOptions,
) -> KeystrokeGenerateResult {
    let Some(clip) = find_clip(project, clip_id) else {
        return KeystrokeGenerateResult {
            project: project.clone(),
            added: 0,
            removed: 0,
        };
    };
    let generated = plan_keystroke_blocks(clip, telemetry, options);
    let prefix = format_id_prefix("key", clip_id);
    let existing = project.keystrokes.clone().unwrap_or_default();
    let kept: Vec<KeystrokeChip> = if options.replace_existing {
        existing
            .iter()
            .filter(|block| !block.id.as_str().starts_with(&prefix))
            .cloned()
            .collect()
    } else {
        existing.clone()
    };
    let removed = existing.len() - kept.len();
    if generated.is_empty() && removed == 0 {
        return KeystrokeGenerateResult {
            project: project.clone(),
            added: 0,
            removed: 0,
        };
    }
    let mut keystrokes = kept;
    keystrokes.extend(generated.iter().cloned());
    keystrokes.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut next = project.clone();
    next.keystrokes = Some(keystrokes);
    KeystrokeGenerateResult {
        project: next,
        added: generated.len(),
        removed,
    }
}

/// Removes only the blocks generated for one clip; manual blocks stay.
#[must_use]
pub fn clear_keystrokes_for_clip(project: &Project, clip_id: &str) -> KeystrokeGenerateResult {
    let existing = project.keystrokes.clone().unwrap_or_default();
    let prefix = format_id_prefix("key", clip_id);
    let kept: Vec<KeystrokeChip> = existing
        .iter()
        .filter(|block| !block.id.as_str().starts_with(&prefix))
        .cloned()
        .collect();
    let removed = existing.len() - kept.len();
    if removed == 0 {
        return KeystrokeGenerateResult {
            project: project.clone(),
            added: 0,
            removed: 0,
        };
    }
    let mut next = project.clone();
    next.keystrokes = Some(kept);
    KeystrokeGenerateResult {
        project: next,
        added: 0,
        removed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_core::TelemetrySource;
    use ezdit_model::{ClipKind, ProjectId, TrackKind};
    use serde_json::Value;
    use std::fs;

    fn fixture(name: &str) -> Vec<Value> {
        let path = format!(
            "{}/../../fixtures/golden/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = fs::read_to_string(path).expect("fixture is readable");
        serde_json::from_str(&text).expect("fixture parses")
    }

    fn assert_json_close(actual: &Value, expected: &Value, path: &str) {
        match (actual, expected) {
            (Value::Number(left), Value::Number(right)) => {
                let (Some(left), Some(right)) = (left.as_f64(), right.as_f64()) else {
                    assert_eq!(actual, expected, "number changed at `{path}`");
                    return;
                };
                assert!(
                    (left - right).abs() <= 1e-6,
                    "number changed at `{path}`: {left} != {right}"
                );
            }
            (Value::Array(left), Value::Array(right)) => {
                assert_eq!(left.len(), right.len(), "array length changed at `{path}`");
                for (index, (left, right)) in left.iter().zip(right).enumerate() {
                    assert_json_close(left, right, &format!("{path}[{index}]"));
                }
            }
            (Value::Object(left), Value::Object(right)) => {
                let mut keys: Vec<&String> = left.keys().chain(right.keys()).collect();
                keys.sort();
                keys.dedup();
                for key in keys {
                    let left = left.get(key).unwrap_or(&Value::Null);
                    let right = right.get(key).unwrap_or(&Value::Null);
                    assert_json_close(left, right, &format!("{path}.{key}"));
                }
            }
            _ => assert_eq!(actual, expected, "value changed at `{path}`"),
        }
    }

    fn key_event(
        t: f64,
        key: &str,
        code: &str,
        modifiers: KeyModifiers,
        down: bool,
    ) -> TelemetryEvent {
        TelemetryEvent::Key {
            t,
            key: key.to_owned(),
            code: code.to_owned(),
            modifiers,
            down,
        }
    }

    fn track(events: Vec<TelemetryEvent>) -> TelemetryTrack {
        TelemetryTrack {
            version: 1,
            source: TelemetrySource::Companion,
            width: 1920,
            height: 1080,
            events,
            hud_rects: None,
        }
    }

    fn typed_events() -> Vec<TelemetryEvent> {
        ['h', 'i', ' ', 'y', 'o', 'u']
            .iter()
            .enumerate()
            .map(|(index, character)| {
                let code = if *character == ' ' {
                    "Space".to_owned()
                } else {
                    format!("Key{}", character.to_uppercase())
                };
                key_event(
                    2.0 + index as f64 * 0.15,
                    &character.to_string(),
                    &code,
                    KeyModifiers::default(),
                    true,
                )
            })
            .collect()
    }

    #[test]
    fn golden_chips() {
        let cases = fixture("autoedit-keystrokes");
        let case = cases
            .iter()
            .find(|case| case["name"] == "chips")
            .expect("chips case");
        let expected = &case["output"];

        let shortcut = track(vec![key_event(
            1.0,
            "P",
            "KeyP",
            KeyModifiers {
                ctrl: true,
                shift: true,
                alt: false,
                meta: false,
            },
            true,
        )]);
        let typing = track(typed_events());
        let named = track(vec![key_event(
            3.0,
            "Enter",
            "Enter",
            KeyModifiers::default(),
            true,
        )]);
        let modifiers_only = track(vec![
            key_event(
                1.0,
                "Control",
                "ControlLeft",
                KeyModifiers {
                    ctrl: true,
                    ..KeyModifiers::default()
                },
                true,
            ),
            key_event(
                1.2,
                "Shift",
                "ShiftLeft",
                KeyModifiers {
                    shift: true,
                    ..KeyModifiers::default()
                },
                true,
            ),
        ]);
        let repeat = track(vec![
            key_event(1.0, "a", "KeyA", KeyModifiers::default(), true),
            key_event(1.01, "a", "KeyA", KeyModifiers::default(), true),
        ]);

        let json = |chips: &[KeystrokeChip]| serde_json::to_value(chips).expect("serialises");
        assert_json_close(
            &json(&build_keystroke_chips(
                &shortcut,
                &KeystrokeOptions::default(),
            )),
            &expected["shortcut"],
            "shortcut",
        );
        assert_json_close(
            &json(&build_keystroke_chips(
                &shortcut,
                &KeystrokeOptions {
                    modifier_glyphs: true,
                    label_os: KeyLabelOs::MacOs,
                    ..KeystrokeOptions::default()
                },
            )),
            &expected["glyphs"],
            "glyphs",
        );
        // The fixture captures the legacy typing-merge behaviour; the smart
        // filter (now the default) is covered by the smart-filter tests below.
        assert_json_close(
            &json(&build_keystroke_chips(
                &typing,
                &KeystrokeOptions {
                    smart_filter: false,
                    ..KeystrokeOptions::default()
                },
            )),
            &expected["typing"],
            "typing",
        );
        assert_json_close(
            &json(&build_keystroke_chips(
                &track(vec![key_event(
                    2.0,
                    "a",
                    "KeyA",
                    KeyModifiers::default(),
                    true,
                )]),
                &KeystrokeOptions {
                    hide_typing: true,
                    smart_filter: false,
                    ..KeystrokeOptions::default()
                },
            )),
            &expected["hiddenTyping"],
            "hiddenTyping",
        );
        assert_json_close(
            &json(&build_keystroke_chips(&named, &KeystrokeOptions::default())),
            &expected["named"],
            "named",
        );
        assert_json_close(
            &json(&build_keystroke_chips(
                &modifiers_only,
                &KeystrokeOptions::default(),
            )),
            &expected["modifiersOnly"],
            "modifiersOnly",
        );
        assert_json_close(
            &json(&build_keystroke_chips(
                &repeat,
                &KeystrokeOptions {
                    smart_filter: false,
                    ..KeystrokeOptions::default()
                },
            )),
            &expected["repeat"],
            "repeat",
        );
    }

    #[test]
    fn golden_helpers() {
        let cases = fixture("autoedit-keystrokes");
        let case = cases
            .iter()
            .find(|case| case["name"] == "helpers")
            .expect("helpers case");
        let expected = &case["output"];
        let modifiers = KeyModifiers {
            ctrl: true,
            shift: true,
            alt: false,
            meta: false,
        };
        assert_eq!(
            describe_modifiers(&modifiers, false),
            expected["describe"].as_str().unwrap_or_default()
        );
        assert_eq!(
            describe_modifiers_for(&modifiers, true, KeyLabelOs::MacOs),
            expected["glyphs"].as_str().unwrap_or_default()
        );

        let chip = KeystrokeChip {
            id: KeystrokeId::from("chip"),
            start: -1.0,
            end: 1.1,
            text: "hi".to_owned(),
            kind: KeystrokeKind::Typing,
            keys: vec!["h".to_owned(), "i".to_owned()],
            modifiers: KeyModifiers::default(),
            key_count: 2,
            extra: Default::default(),
        };
        let normalized = serde_json::to_value(normalize_chip(&chip, 2.0)).expect("serialises");
        assert_json_close(&normalized, &expected["normalize"], "normalize");
    }

    #[test]
    fn golden_clip_generation() {
        let cases = fixture("editor-keys-generate");
        let case = cases
            .iter()
            .find(|case| case["name"] == "planKeystrokeBlocks")
            .expect("planKeystrokeBlocks case");
        let expected = &case["output"];

        let clip = Clip {
            id: ezdit_core::ClipId::from("clip-screen"),
            name: "clip-screen".to_owned(),
            kind: ClipKind::Screen,
            start: 5.0,
            duration: 10.0,
            source_in: 2.0,
            media_id: Some(ezdit_core::AssetId::from("asset-1")),
            transform: ezdit_model::Transform::default(),
            keyframes: ezdit_model::ClipKeyframes::default(),
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            video_fade_in: 0.0,
            video_fade_out: 0.0,
            crossfade: None,
            muted: false,
            effects: ezdit_model::ClipEffects {
                cursor: true,
                ..ezdit_model::ClipEffects::default()
            },
            shadow: None,
            crop: None,
            mask: None,
            frame: None,
            extra: Default::default(),
        };
        let keys = track(vec![
            key_event(2.5, "a", "KeyA", KeyModifiers::default(), true),
            key_event(2.6, "b", "KeyB", KeyModifiers::default(), true),
            key_event(2.7, "c", "KeyC", KeyModifiers::default(), true),
            key_event(
                4.0,
                "P",
                "KeyP",
                KeyModifiers {
                    ctrl: true,
                    shift: true,
                    ..KeyModifiers::default()
                },
                true,
            ),
            key_event(6.0, "Enter", "Enter", KeyModifiers::default(), true),
            key_event(7.0, "x", "KeyX", KeyModifiers::default(), true),
            key_event(7.1, "y", "KeyY", KeyModifiers::default(), true),
        ]);
        let blocks = plan_keystroke_blocks(
            &clip,
            &keys,
            &KeystrokeGenerateOptions {
                // The fixture was captured with macOS glyphs and legacy
                // typing-merge behaviour (smart filter off).
                label_os: KeyLabelOs::MacOs,
                smart_filter: false,
                ..KeystrokeGenerateOptions::default()
            },
        );
        let actual = serde_json::to_value(&blocks).expect("serialises");
        assert_json_close(&actual, expected, "blocks");

        let project = Project {
            id: ProjectId::from("project"),
            name: "Project".to_owned(),
            tracks: vec![ezdit_model::Track {
                id: ezdit_core::TrackId::from("track-video"),
                kind: TrackKind::Video,
                name: "track-video".to_owned(),
                muted: false,
                locked: false,
                clips: vec![clip],
                extra: Default::default(),
            }],
            ..Project::blank(ProjectId::from("project"), "Project")
        };
        let applied = apply_keystrokes_from_telemetry(
            &project,
            "clip-screen",
            &keys,
            &KeystrokeGenerateOptions {
                // The fixture was captured with macOS glyphs and legacy
                // typing-merge behaviour (smart filter off).
                label_os: KeyLabelOs::MacOs,
                smart_filter: false,
                ..KeystrokeGenerateOptions::default()
            },
        );
        assert_eq!(applied.added, 4);
        assert_eq!(applied.removed, 0);
        let kept = applied.project.keystrokes.clone().unwrap_or_default();
        let apply_case = cases
            .iter()
            .find(|case| case["name"] == "applyKeystrokesFromTelemetry")
            .expect("applyKeystrokesFromTelemetry case");
        assert_json_close(
            &serde_json::to_value(&kept).expect("serialises"),
            &apply_case["output"]["keystrokes"],
            "keystrokes",
        );
        let cleared = clear_keystrokes_for_clip(&applied.project, "clip-screen");
        assert_eq!(cleared.removed, 4);
        assert!(cleared.project.keystrokes.unwrap_or_default().is_empty());
    }

    fn smart_options() -> KeystrokeOptions {
        KeystrokeOptions {
            // Deterministic word labels regardless of host OS.
            modifier_glyphs: false,
            label_os: KeyLabelOs::Linux,
            ..KeystrokeOptions::default()
        }
    }

    fn typed_word(word: &str, start: f64, interval: f64) -> Vec<TelemetryEvent> {
        word.chars()
            .enumerate()
            .map(|(index, character)| {
                let code = if character == ' ' {
                    "Space".to_owned()
                } else {
                    format!("Key{}", character.to_uppercase())
                };
                key_event(
                    start + index as f64 * interval,
                    &character.to_string(),
                    &code,
                    KeyModifiers::default(),
                    true,
                )
            })
            .collect()
    }

    #[test]
    fn smart_filter_drops_regular_typing_prose_entirely() {
        let prose = track(typed_word("hello world", 1.0, 0.12));
        let chips = build_keystroke_chips(&prose, &smart_options());
        assert!(
            chips.is_empty(),
            "typed prose must not become hotkeys: {chips:?}"
        );
    }

    #[test]
    fn smart_filter_keeps_modifier_combos_and_command_keys() {
        let mut events = vec![
            key_event(
                1.0,
                "c",
                "KeyC",
                KeyModifiers {
                    ctrl: true,
                    ..KeyModifiers::default()
                },
                true,
            ),
            key_event(
                3.0,
                "p",
                "KeyP",
                KeyModifiers {
                    ctrl: true,
                    shift: true,
                    ..KeyModifiers::default()
                },
                true,
            ),
            key_event(
                5.0,
                "Tab",
                "Tab",
                KeyModifiers {
                    alt: true,
                    ..KeyModifiers::default()
                },
                true,
            ),
            key_event(
                7.0,
                "1",
                "Digit1",
                KeyModifiers {
                    meta: true,
                    ..KeyModifiers::default()
                },
                true,
            ),
            key_event(
                9.0,
                "Tab",
                "Tab",
                KeyModifiers {
                    shift: true,
                    ..KeyModifiers::default()
                },
                true,
            ),
            key_event(11.0, "F5", "F5", KeyModifiers::default(), true),
            key_event(13.0, "Escape", "Escape", KeyModifiers::default(), true),
            key_event(15.0, "Delete", "Delete", KeyModifiers::default(), true),
        ];
        // Prose immediately around the chords must not leak chips either.
        events.extend(typed_word("quick brown fox", 20.0, 0.1));
        let chips = build_keystroke_chips(&track(events), &smart_options());
        let texts: Vec<&str> = chips.iter().map(|chip| chip.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Ctrl+C",
                "Ctrl+Shift+P",
                "Alt+Tab",
                "Super+1",
                "Shift+Tab",
                "F5",
                "Esc",
                "Delete",
            ],
            "every combo/command key is kept and no prose leaks: {chips:?}"
        );
        assert!(
            chips
                .iter()
                .take(5)
                .all(|chip| chip.kind == KeystrokeKind::Shortcut),
            "modifier combos are shortcut chips"
        );
    }

    #[test]
    fn smart_filter_keeps_isolated_bare_presses_only() {
        // Isolated `F` with >=500 ms of quiet typing either side is a shortcut.
        let mut events = vec![key_event(5.0, "f", "KeyF", KeyModifiers::default(), true)];
        events.extend(typed_word("the", 2.0, 0.1));
        events.extend(typed_word("end", 8.0, 0.1));
        // Isolated Space (play/pause style) likewise.
        events.push(key_event(12.0, " ", "Space", KeyModifiers::default(), true));
        fn event_time(event: &TelemetryEvent) -> f64 {
            match event {
                TelemetryEvent::Key { t, .. } => *t,
                _ => 0.0,
            }
        }
        events.sort_by(|a, b| event_time(a).total_cmp(&event_time(b)));
        let chips = build_keystroke_chips(&track(events), &smart_options());
        let texts: Vec<&str> = chips.iter().map(|chip| chip.text.as_str()).collect();
        assert_eq!(texts, ["F", "Space"], "only the isolated presses survive");

        // Three bare keys spaced 0.6 s apart are still a burst within 1.5 s.
        let burst = track(vec![
            key_event(1.0, "a", "KeyA", KeyModifiers::default(), true),
            key_event(1.6, "b", "KeyB", KeyModifiers::default(), true),
            key_event(2.2, "c", "KeyC", KeyModifiers::default(), true),
        ]);
        assert!(
            build_keystroke_chips(&burst, &smart_options()).is_empty(),
            "a 3-key burst inside 1.5 s is typing, not shortcuts"
        );

        // Two presses 0.3 s apart fail the quiet-gap rule on both sides.
        let pair = track(vec![
            key_event(1.0, "g", "KeyG", KeyModifiers::default(), true),
            key_event(1.3, "h", "KeyH", KeyModifiers::default(), true),
        ]);
        assert!(build_keystroke_chips(&pair, &smart_options()).is_empty());
    }

    #[test]
    fn smart_filter_is_the_default_for_generation() {
        assert!(KeystrokeOptions::default().smart_filter);
        assert!(KeystrokeGenerateOptions::default().smart_filter);
        // Shift+letter is capitalised prose, not a shortcut.
        let loud = track(vec![
            key_event(
                1.0,
                "H",
                "KeyH",
                KeyModifiers {
                    shift: true,
                    ..KeyModifiers::default()
                },
                true,
            ),
            key_event(1.1, "i", "KeyI", KeyModifiers::default(), true),
        ]);
        assert!(
            build_keystroke_chips(&loud, &smart_options()).is_empty(),
            "Shift+letter typing never becomes a chord"
        );
    }
}
