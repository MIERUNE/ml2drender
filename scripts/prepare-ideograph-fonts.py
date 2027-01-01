# /// script
# requires-python = ">=3.14"
# dependencies = ["fonttools==4.69.1"]
# ///
"""Install pinned local fonts for the GL JS ideograph comparisons."""
import hashlib
from io import BytesIO
from pathlib import Path
import subprocess
import sys
import tarfile
from tempfile import TemporaryDirectory

from fontTools.ttLib import TTCollection


# Ubuntu 24.04. Verify the archives before unpacking and the individual
# faces before converting them, just as for a user-supplied font directory.
PACKAGES = {
    "fonts-noto-cjk/fonts-noto-cjk_20230817+repack1-3_all.deb":
        "7d64b985f6fe128c99eae5610d5c047338e572bdcfb2bb09736be01b824a7f6c",
    "fonts-dejavu/fonts-dejavu-core_2.37-8_all.deb":
        "40049660c194f3b8a2541fc7369efebb10e9f94bdac836a2f38fafedd10fa73a",
    "fonts-liberation/fonts-liberation_2.1.5-3_all.deb":
        "065c2ab1abc9108b17d401016dc594b79750904390f095845c93bb06e1153acc",
}

DIGESTS = {
    "NotoSansCJK-Regular.ttc": "b76b0433203017ca80401b2ee0dd69350349871c4b19d504c34dbdd80541690a",
    "DejaVuSans.ttf": "ae7b7855e115a5966d8b1b3f80f254ccc117ec86f9965e202ee2940453837280",
    "LiberationSans-Regular.ttf": "4659bc0c58c5028dd488ec928d41d9265db43d9b669fc14ca8b0832daca7b144",
    "LiberationSans-Bold.ttf": "3973aa5054fb467dd5627245d3dc82e37bf16fe075756156a570455871351582",
}


def download(root):
    for package, digest in PACKAGES.items():
        url = f"https://archive.ubuntu.com/ubuntu/pool/main/f/{package}"
        archive = root / Path(package).name
        subprocess.run(["curl", "-fsSL", "--retry", "3", "-o", archive, url], check=True)
        if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
            raise SystemExit(f"Unexpected checksum for {package}")
        data = subprocess.check_output(["ar", "p", archive, "data.tar.zst"])
        with tarfile.open(fileobj=BytesIO(data), mode="r|zst") as fonts:
            for entry in fonts:
                name = Path(entry.name).name
                if entry.isfile() and name in DIGESTS:
                    with fonts.extractfile(entry) as src, (root / name).open("xb") as dst:
                        dst.write(src.read())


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
        raise SystemExit("usage: uv run scripts/prepare-ideograph-fonts.py <font-directory>|--download")
    dest = Path(__file__).resolve().parents[1] / "fixtures/render/assets/fonts/ideographs"
    if sys.argv[1] == "--download":
        with TemporaryDirectory() as tmp:
            download(Path(tmp))
            install(Path(tmp), dest)
    else:
        install(Path(sys.argv[1]), dest)
