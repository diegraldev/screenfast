//! Audio cards: the general mix / SFX controls and one clip's gain.

use ezdit_model::{Clip, ClipKind, ClipPatch};
use rune::{El, col};

use super::super::{Host, Section, widgets};

fn is_video_clip(clip: &Clip) -> bool {
    matches!(
        clip.kind,
        ClipKind::Screen | ClipKind::Video | ClipKind::Webcam
    )
}

/// Which generated SFX family a clip belongs to.
fn sfx_kind<S: Host>(state: &S, clip: &Clip) -> Option<&'static str> {
    if clip.kind != ClipKind::Audio {
        return None;
    }
    let media = clip.media_id.as_ref().map(|id| id.as_str()).unwrap_or("");
    if media == "sfx-click" {
        return Some("click");
    }
    if media == "sfx-typing" {
        return Some("typing");
    }
    let track = state.project().find_track_of_clip(&clip.id)?;
    let name = track.name.to_lowercase();
    if name.contains("keys") {
        Some("typing")
    } else if name.contains("sfx") {
        Some("click")
    } else {
        None
    }
}

fn sfx_clips<S: Host>(state: &S, kind: &'static str) -> Vec<Clip> {
    state
        .project()
        .clips()
        .filter(|clip| sfx_kind(state, clip) == Some(kind))
        .cloned()
        .collect()
}

/// The SFX family of one clip given its track name.
fn sfx_family(clip: &Clip, track_name: &str) -> Option<&'static str> {
    if clip.kind != ClipKind::Audio {
        return None;
    }
    let media = clip.media_id.as_ref().map(|id| id.as_str()).unwrap_or("");
    let track = track_name.to_lowercase();
    if media == "sfx-typing" || (media.is_empty() && track.contains("keys")) {
        return Some("typing");
    }
    if media == "sfx-click" || track.contains("sfx") {
        return Some("click");
    }
    None
}

fn set_sfx_volume<S: Host>(state: &mut S, kind: &'static str, volume: f64) {
    state.edit_project("SFX volume", move |project| {
        let mut changed = false;
        for track in &mut project.tracks {
            for clip in &mut track.clips {
                if sfx_family(clip, &track.name) == Some(kind)
                    && (clip.volume - volume).abs() > 1e-9
                {
                    clip.volume = volume;
                    changed = true;
                }
            }
        }
        changed
    });
}

fn set_sfx_muted<S: Host>(state: &mut S, kind: &'static str, muted: bool) {
    state.edit_project("Mute SFX", move |project| {
        let mut changed = false;
        for track in &mut project.tracks {
            for clip in &mut track.clips {
                if sfx_family(clip, &track.name) == Some(kind) && clip.muted != muted {
                    clip.muted = muted;
                    changed = true;
                }
            }
        }
        changed
    });
}

/// One SFX control block: volume slider plus a mute toggle. `None` when the
/// timeline has no clips of this family — an empty, disabled block is clutter.
fn sfx_controls<S: Host>(state: &S, kind: &'static str, label: &'static str) -> Option<El> {
    let clips = sfx_clips(state, kind);
    if clips.is_empty() {
        return None;
    }
    let volume = clips.first().map_or(1.0, |clip| clip.volume);
    let muted = clips.iter().all(|clip| clip.muted);

    let slider = widgets::slider(
        state,
        format!("audio/general/{kind}-volume"),
        label,
        (volume * 100.0) as f32,
        0.0,
        150.0,
        "%",
        muted,
        move |s, value| set_sfx_volume(s, kind, value as f64 / 100.0),
    );
    let toggle = crate::ui::toggle(format!("{label} mute"), muted, move |s: &mut S, on| {
        set_sfx_muted(s, kind, on)
    });
    Some(col().w_full().gap(5.0).child(slider).child(toggle))
}

/// Builds the general audio tab: video volume plus click/typing SFX controls.
pub fn general<S: Host>(state: &S) -> El {
    let selected = state
        .selected_clip()
        .and_then(|id| state.project().find_clip(&id))
        .filter(|clip| is_video_clip(clip))
        .cloned();
    let video = selected.or_else(|| {
        state
            .project()
            .clips()
            .find(|clip| is_video_clip(clip))
            .cloned()
    });
    let video_present = video.is_some();
    let (video_volume, video_muted, video_id) = video
        .map(|clip| (clip.volume, clip.muted, Some(clip.id)))
        .unwrap_or((1.0, false, None));

    let volume_video_id = video_id;
    let video_volume = widgets::slider(
        state,
        "audio/general/video-volume",
        "Video volume",
        (video_volume * 100.0) as f32,
        0.0,
        150.0,
        "%",
        !video_present || video_muted,
        move |s, value| {
            if let Some(id) = &volume_video_id {
                s.set_volume("Video volume", id, value as f64 / 100.0);
            }
        },
    );

    let click = sfx_controls(state, "click", "Click SFX");
    let typing = sfx_controls(state, "typing", "Typing SFX");

    let mut body = col().w_full().gap(8.0).child(
        col()
            .w_full()
            .gap(6.0)
            .child(crate::ui::section_label("VIDEO"))
            .child(video_volume),
    );
    // SFX sections only appear when the take actually generated those clips.
    if click.is_some() || typing.is_some() {
        let mut sfx = col()
            .w_full()
            .gap(6.0)
            .child(crate::ui::section_label("SFX"));
        if let Some(click) = click {
            sfx = sfx.child(click);
        }
        if let Some(typing) = typing {
            sfx = sfx.child(typing);
        }
        body = body.child(crate::ui::hairline()).child(sfx);
    }
    body
}

/// Builds the audio card for one clip: mute, gain and a reset.
pub fn view<S: Host>(state: &S, clip: &Clip) -> El {
    let muted = clip.muted;
    let mute_id = clip.id.clone();
    let volume_id = clip.id.clone();

    // Video clips keep only their gain control here; muting video is the timeline's job.
    let mute = (!is_video_clip(clip)).then(|| {
        crate::ui::toggle("Mute clip", muted, move |s: &mut S, on| {
            s.edit_clip(
                "Mute clip",
                &mute_id,
                ClipPatch {
                    muted: Some(on),
                    ..Default::default()
                },
            );
        })
    });
    let volume = widgets::slider(
        state,
        "audio/volume",
        "Volume",
        (clip.volume * 100.0) as f32,
        0.0,
        150.0,
        "%",
        muted,
        move |s, value| {
            s.set_volume("Volume", &volume_id, value as f64 / 100.0);
        },
    );

    widgets::section(state, Section::Audio, None, None, move || match mute {
        Some(mute) => col().gap(8.0).child(mute).child(volume),
        None => col().gap(8.0).child(volume),
    })
}

/// Builds the compact audio card for a video clip whose file carries embedded audio
/// (system audio muxed into a screen recording, mic audio into a webcam recording).
///
/// Deliberately one mute toggle, one volume slider and the two fade sliders: the clip's
/// own sound, nothing from the general mix or SFX families, so the panel stays uncluttered.
pub fn embedded<S: Host>(state: &S, clip: &Clip) -> El {
    let muted = clip.muted;
    let mute_id = clip.id.clone();
    let volume_id = clip.id.clone();
    let fade_in_id = clip.id.clone();
    let fade_out_id = clip.id.clone();

    let mute = crate::ui::toggle("Mute clip", muted, move |s: &mut S, on| {
        s.edit_clip(
            "Mute clip",
            &mute_id,
            ClipPatch {
                muted: Some(on),
                ..Default::default()
            },
        );
    });
    let volume = widgets::slider(
        state,
        "audio/volume",
        "Volume",
        (clip.volume * 100.0) as f32,
        0.0,
        150.0,
        "%",
        muted,
        move |s, value| {
            s.set_volume("Volume", &volume_id, value as f64 / 100.0);
        },
    );
    let fade_max = if clip.duration.is_finite() && clip.duration > 0.0 {
        (clip.duration * 0.5).clamp(0.1, 5.0)
    } else {
        1.0
    } as f32;
    let fade_in = widgets::slider(
        state,
        "audio/fade-in",
        "Fade in",
        clip.fade_in.clamp(0.0, f64::from(fade_max)) as f32,
        0.0,
        fade_max,
        "s",
        muted,
        move |s, value| {
            s.edit_clip(
                "Fade in",
                &fade_in_id,
                ClipPatch {
                    fade_in: Some(f64::from(value)),
                    ..Default::default()
                },
            );
        },
    );
    let fade_out = widgets::slider(
        state,
        "audio/fade-out",
        "Fade out",
        clip.fade_out.clamp(0.0, f64::from(fade_max)) as f32,
        0.0,
        fade_max,
        "s",
        muted,
        move |s, value| {
            s.edit_clip(
                "Fade out",
                &fade_out_id,
                ClipPatch {
                    fade_out: Some(f64::from(value)),
                    ..Default::default()
                },
            );
        },
    );

    widgets::section(state, Section::Audio, None, None, move || {
        col()
            .gap(8.0)
            .child(mute)
            .child(volume)
            .child(fade_in)
            .child(fade_out)
    })
}
