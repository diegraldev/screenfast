# Bundled sounds

## Minimalist studio sounds (synthesised)

| File               | Sound                                                        | Length | Peak |
| ------------------ | ------------------------------------------------------------ | ------ | ---- |
| `countdown_tick.wav` | soft warm 660 Hz tick (+ tiny 2nd harmonic), exp. decay      | 60 ms  | 0.28 |
| `countdown_go.wav`   | gentle 587 Hz → 880 Hz two-tone soft chime                   | 130 ms | 0.30 |

These two are synthesised deterministically by `cargo xtask generate-sfx`
(mono 16-bit PCM, 48 kHz, DC-removed, click-free edges — see
`xtask/src/sfx.rs`). The countdown sounds are embedded by the recorder and
played once per countdown second / when recording begins.

## Click / typing sounds (real recordings)

| File         | Source                                                   | Length | Rate           | Size   |
| ------------ | -------------------------------------------------------- | ------ | -------------- | ------ |
| `click.wav`  | real mouse click, Wikimedia Commons (CC0)                | 0.07 s | 48 kHz mono    | 6.7 kB |
| `typing.wav` | real mechanical keyboard, Wikimedia Commons (CC BY 4.0)  | 2.6 s  | 48 kHz mono    | 244 kB |

Both sounds are **genuine field recordings**, not synthesised tones:

- `click.wav` is trimmed from
  [*Computer mouse double click.ogg*](https://commons.wikimedia.org/wiki/File:Computer_mouse_double_click.ogg)
  by Darklanlan (NEC ECM-S5002 micro-switches, **CC0 1.0 Universal**):
  5 ms pre-roll before the first switch transient, a 120 Hz high-pass against
  room rumble, a raised-cosine tail fading to silence by 70 ms, DC removed and
  peak-normalised to -6 dBFS.
- `typing.wav` is trimmed from
  [*Typing on Keychron V1 Ultra (Red Linear Switch)*](https://commons.wikimedia.org/wiki/File:Typing_on_Keychron_V1_Ultra_(Red_Linear_Switch).wav)
  by C40115 (**CC BY 4.0**): a dense 2.6 s passage of real red-linear
  mechanical keystrokes, 60 Hz high-pass, short fades at both ends, DC removed
  and peak-normalised to -6 dBFS.

The app embeds both files and resolves the `sfx-click` / `sfx-typing` asset
ids from the binary, so SFX playback works from any working directory and in
projects saved anywhere. Generated SFX clips default to a quiet 0.25 gain
(~-12 dB).

## Licence

- Click recording: **CC0 1.0 Universal (public domain dedication)** — no
  attribution required.
- Typing recording: **CC BY 4.0** — attribution: "Typing on Keychron V1 Ultra
  (Red Linear Switch)" by C40115, via Wikimedia Commons.

Full source URLs are also recorded in `packaging/THIRD_PARTY_LICENSES.md`.

## Validating / regenerating

```bash
cargo xtask generate-sfx
```

For the recordings the task name is historical: because they are real
recordings it never overwrites them. It validates format (mono 16-bit PCM,
48 kHz), lengths, peak/DC, click decay shape and typing density, and fails
loudly if a file is replaced by silence or a synthetic tone. To refresh the
recordings, re-trim from the sources above with `ffmpeg` (mono, 48 kHz,
`pcm_s16le`), keep the licence notes here, and re-run the validator. Keep
the files small (a few hundred kB at most) because they are embedded in the
desktop bundle.

The two minimalist countdown sounds above are synthesised instead: the same
command regenerates them deterministically from `xtask/src/sfx.rs` and
validates their soft peaks, DC offset and click-free edges, so the
committed WAVs always match the generator.
