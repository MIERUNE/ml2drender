"""Compare all four variants with the same upstream reference per scene."""
import subprocess
import sys
from pathlib import Path

import numpy as np
from PIL import Image


def premul(image):
    a = image.astype(np.int32)
    a[:, :3] = (a[:, :3] * a[:, 3:] + 127) // 255
    return a


for scene, name in [("planet", "expected-flaky.png"), ("pole", "expected.png")]:
    directory = Path(sys.argv[1]) / "tests/projection/globe" / ("raster-" + scene)
    ref = np.asarray(Image.open(directory / name).convert("RGBA")).reshape(-1, 4)
    ref.tofile("expected.raw")
    for mode in range(5):
        path = f"raster-{scene}{mode}.raw"
        img = np.fromfile(path, np.uint8).reshape(-1, 4)
        count = int(subprocess.check_output(["./pm", path, "expected.raw"]))
        diff = np.fromfile("pm.raw", np.uint8).reshape(-1, 4)
        red = (diff[:, :3] == [255, 0, 0]).all(1)
        assert red.sum() == count
        if mode == 0:
            old = red
        error = abs(premul(img) - premul(ref)).sum()
        print(scene, mode, "pixelmatch", count, "fixed", (old & ~red).sum(),
              "new", (red & ~old).sum(), "L1", error)
