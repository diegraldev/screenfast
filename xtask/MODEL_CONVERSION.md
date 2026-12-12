# Model conversion: webcam matte

ezdit ships the **MediaPipe selfie multiclass** segmenter (Apache-2.0) converted to ONNX.
The runtime is ONNX Runtime through `ort`; the original `.tflite` and any GPL model are
not distributed with the app.

> **Update:** the shipped registry entry is now MODNet (`modnet-webcam-portrait`,
> `Xenova/modnet`, Apache-2.0, 25,888,640 bytes) with dynamic `[batch, 3, H, W]`
> `-1..1` input; the MediaPipe conversion below is retained for `EZDIT_MATTE_MODEL`
> overrides only.

## Source model

- Upstream: `selfie_multiclass_256x256.tflite` from MediaPipe Tasks (Apache-2.0).
- Output: six per-class confidence masks; class `0` is the background, so
  `alpha = 1 - background`.
- Keep the upstream `LICENSE` and attribution in `THIRD_PARTY_NOTICES.md`.

## Conversion

```bash
python -m venv .venv-matte
. .venv-matte/bin/activate
pip install "tensorflow==2.17.*" "tf2onnx==1.16.*" onnx onnxruntime

# The tasks-vision model is a plain TFLite flatbuffer.
tf2onnx.convert \
  --tflite selfie_multiclass_256x256.tflite \
  --output selfie_multiclass_512.onnx \
  --opset 17 \
  --rename-input input \
  --rename-output masks
```

MediaPipe's TFLite graph preprocesses internally, so `tf2onnx` usually emits a model with a
`uint8` input. Add an explicit float input normalised to `0..1` before conversion, or export
with:

```python
# convert.py (excerpt)
import tensorflow as tf

model = tf.lite.Interpreter(model_path="selfie_multiclass_256x256.tflite")
# Wrap the TFLite graph in a Keras model whose first layer divides by 255, then:
tf.saved_model.save(wrapper, "saved")
```

```bash
python -m tf2onnx.convert --saved-model saved --output selfie_multiclass_512.onnx \
  --opset 17 --input "input:0[1,512,512,3]"
```

## Contract expected by `ezdit-ml`

| Item             | Value                                                               |
| ---------------- | ------------------------------------------------------------------- |
| Input name       | any; the first input is used                                        |
| Input shape      | `[1, 3, 512, 512]` float32, NCHW, RGB in `0..1`                     |
| Output           | `[1, 6, H, W]` (NCHW) or `[1, H, W, 6]` (NHWC), float32 confidences |
| Background class | channel `0`                                                         |
| Licence          | Apache-2.0                                                          |

`crates/ezdit-ml/src/matte.rs` accepts NCHW and NHWC outputs and both multiclass and
single-channel person masks, so a future model swap only needs a new ONNX file.

## Verification

```bash
EZDIT_MATTE_MODEL=/path/to/selfie_multiclass_512.onnx \
  cargo test -p ezdit-ml -- --ignored matte_onnx_smoke
```

The smoke test is ignored by default because the model is not checked in.

## Notes

- The model is downloaded once through `ModelManager` (T2.6a), sha256-verified, and reused
  offline from `<app data>/models`.
- The shipped registry entry (`modnet-webcam-portrait` in
  `crates/ezdit-ml/src/models.rs`) is `Xenova/modnet` `onnx/model.onnx`
  (Apache-2.0, 25,888,640 bytes, SHA-256
  `07c308cf0fc7e6e8b2065a12ed7fc07e1de8febb7dc7839d7b7f15dd66584df9`): dynamic
  `[batch, 3, H, W]` float RGB in `-1..1` (multiples of 32, shortest edge 512),
  single-channel person-alpha output in `[0, 1]`. A locally converted multiclass
  model (this document) also works via `EZDIT_MATTE_MODEL`;
  `OnnxMatteProcessor` adopts the session's native fixed input size either way,
  and preserves aspect ratio for dynamic-input models.
- GPU providers: DirectML on Windows, CoreML on macOS, CUDA on Linux; `ort` falls back to
  the CPU provider automatically when registration fails.
