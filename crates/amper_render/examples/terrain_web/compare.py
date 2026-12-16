"""Compare actual browser frames after capture.cjs has run on both backends."""
import json
from pathlib import Path
import sys

import numpy as np
from PIL import Image

folder = Path(sys.argv[1] if len(sys.argv) > 1 else ".scratch")
# Reference means for 32px patches in the fixed first view. These catch an
# identical wrong channel mapping on both backends, including at boundaries.
patches = {
    "sand": (5, 19, [252, 218, 142]),
    "fern": (6, 15, [93, 161, 76]),
    "rock": (16, 17, [155, 123, 105]),
    "snow": (5, 3, [245, 241, 240]),
    "sand/fern": (7, 19, [156, 178, 98]),
    "fern/rock": (15, 17, [140, 136, 98]),
    "rock/snow": (5, 5, [187, 177, 172]),
}
previous = None
for step in range(9):
    frames = []
    for backend in ("webgpu", "webgl2"):
        with Image.open(folder / f"{backend}-{step}.png") as image:
            assert image.size == (768, 768)
            frames.append(np.asarray(image.convert("RGB"), dtype=np.int16))
    # Compare 8x8 block means to suppress fine albedo grain and raster edge noise.
    pixels = np.stack(frames)
    blocks = pixels.reshape(2, 96, 8, 96, 8, 3).mean(axis=(2, 4))
    delta = np.abs(blocks[0] - blocks[1]).max(axis=2)
    bad = (delta > 12).mean()
    print(f"frame {step} mean {delta.mean():.3f}, blocks over 12/255 {bad:.3%}")
    assert delta.mean() < 3 and bad < 0.02, "terrain materials diverged"
    for frame in pixels:
        if step == 0:
            for name, (x, y, color) in patches.items():
                patch = frame[y*32:(y+1)*32, x*32:(x+1)*32]
                np.testing.assert_allclose(patch.mean((0, 1)), color, atol=16, err_msg=name)
        # The lower half is all terrain. Clear sky there indicates a gap.
        sky = frame[0, 0]
        assert not (np.abs(frame[384:] - sky).max(axis=2) < 3).any(), "terrain gap"
        trail = frame[350:, 100:460]
        assert (trail.max(axis=2) < 46).sum() > 60, "missing tread marks"
        r, g, b = frame.transpose(2, 0, 1)
        assert ((g > r + 10) & (g > b + 10)).mean() > 0.05, "missing vegetation"
        assert (frame.min(axis=2) > 225).mean() > 0.003, "missing snow"
    if previous is not None:
        motion = np.abs(blocks - previous).mean(axis=(1, 2, 3))
        assert (motion > 0.5).all(), "camera did not advance"
    previous = blocks

gpu, gl = [json.loads((folder / f"{name}-lod.json").read_text())
           for name in ("webgpu", "webgl2")]
assert len(gpu) == 9 and gpu == gl, "visible LOD counts differ"
