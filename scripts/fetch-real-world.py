"""Install the real-world tiles served by MapLibre GL JS on localhost:2901."""

import hashlib
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

# @mapbox/mvt-fixtures in the pinned GL JS package-lock.json.
VERSION = "4.0.0"
SHA512 = (
    "156bec915be7f3f9662afa6f61b38411de954abb2ec4ce15413c4dcd6bc3a4d3"
    "469061add437c773523ad18a4333fef38658e17120ca878daa1e89445a8844ac"
)
REGIONS = ("bangkok", "chicago", "nepal", "norway", "sanfrancisco", "uruguay")


def main():
    dest = Path(__file__).resolve().parents[1] / "fixtures/render/real-world"
    if dest.exists():
        raise SystemExit(f"{dest} already exists")
    url = f"https://registry.npmjs.org/@mapbox/mvt-fixtures/-/mvt-fixtures-{VERSION}.tgz"
    data = subprocess.check_output(["curl", "-fsSL", "--retry", "3", url])
    if hashlib.sha512(data).hexdigest() != SHA512:
        raise SystemExit("Unexpected @mapbox/mvt-fixtures checksum")

    dest.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=dest.parent) as tmp:
        root = Path(tmp) / "package"
        licenses = ["LICENSE-CC0-1.0.md", "LICENSE-ODbL-1.0.md"]
        entries = [f"package/real-world/{region}" for region in REGIONS]
        entries.extend(f"package/{name}" for name in licenses)
        subprocess.run(["tar", "-xzf", "-", "-C", tmp, *entries], input=data, check=True)
        for name in licenses:
            (root / name).rename(root / "real-world" / name)
        (root / "real-world/VERSION").write_text(f"@mapbox/mvt-fixtures {VERSION}\n")
        (root / "real-world").rename(dest)


if __name__ == "__main__":
    main()
