"""Install pinned local fonts for the optional GL JS ideograph comparisons."""
import hashlib
from io import BytesIO
from pathlib import Path
import sys

from fontTools.ttLib import TTCollection


DIGESTS = {
    "NotoSansCJK-Regular.ttc": "b76b0433203017ca80401b2ee0dd69350349871c4b19d504c34dbdd80541690a",
    "DejaVuSans.ttf": "ae7b7855e115a5966d8b1b3f80f254ccc117ec86f9965e202ee2940453837280",
    "LiberationSans-Regular.ttf": "4659bc0c58c5028dd488ec928d41d9265db43d9b669fc14ca8b0832daca7b144",
    "LiberationSans-Bold.ttf": "3973aa5054fb467dd5627245d3dc82e37bf16fe075756156a570455871351582",
}


def install(root, dest):
    fonts = {}
    for name, digest in DIGESTS.items():
        matches = [p for p in root.rglob(name) if hashlib.sha256(p.read_bytes()).hexdigest() == digest]
        if not matches:
            raise SystemExit(f"Missing pinned {name} under {root} (SHA-256 {digest})")
        fonts[name] = matches[0].read_bytes()

    # The renderer accepts individual sfnt faces. Extract the Japanese face
    # without introducing timestamps from the machine running this script.
    with TTCollection(BytesIO(fonts.pop("NotoSansCJK-Regular.ttc")), lazy=True) as collection:
        [jp] = [f for f in collection.fonts if f["name"].getDebugName(1) == "Noto Sans CJK JP"]
        jp.recalcTimestamp = False
        output = BytesIO()
        jp.save(output, reorderTables=False)
        fonts["JP-Regular.otf"] = output.getvalue()

    dest.mkdir(parents=True, exist_ok=True)
    for name, data in fonts.items():
        path = dest / name
        if path.exists() and path.read_bytes() == data:
            continue
        with path.open("xb") as stream:
            stream.write(data)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: python3 scripts/prepare-ideograph-fonts.py <font-directory>")
    install(Path(sys.argv[1]), Path(__file__).resolve().parents[1] / "fixtures/render/assets/fonts/ideographs")
