# Bundled click / typing sounds

| File         | Use                                  | Length | Rate           | Size   |
| ------------ | ------------------------------------ | ------ | -------------- | ------ |
| `click.wav`  | mouse-click SFX                      | 0.025 s | 22.05 kHz mono | 1.1 kB |
| `typing.wav` | typing bed for grouped keystroke SFX | 2.6 s   | 22.05 kHz mono | 115 kB |

The click is a minimalist micro-switch transient (sub-millisecond snap, damped
2.4 kHz body, gentle 320 Hz housing thump) decaying inside ~20 ms. The typing
bed is a soft lubed-board thock per keystroke (200–300 Hz fundamental, muted
1.2–2.4 kHz keycap transient, ~45 ms decay). Both are normalised to -6 dBFS
peak with no DC offset. The app embeds both files and resolves the
`sfx-click` / `sfx-typing` asset ids from the binary, so SFX playback works
from any working directory and in projects saved anywhere.

## Licence

Both files are **synthesised by ezdit** with
[`xtask/src/sfx.rs`](../xtask/src/sfx.rs) and are released under
**CC0 1.0 Universal (public domain dedication)** — the same terms as the
project's MIT licence permit, with no attribution requirement.

They are not samples of a real mouse or keyboard and contain no third-party
recording, so no external licence text needs to ship with the build. If you
replace them with downloaded samples, keep the original licence text next to
the file and update this table.

## Regenerating

```bash
cargo xtask generate-sfx
```

The generator is deterministic, so re-running it reproduces byte-identical
files. It writes mono 16-bit PCM WAVs directly into this folder; anything the
player can decode works, but keep the files small (a few hundred kB at most)
because they are embedded in the desktop bundle.
