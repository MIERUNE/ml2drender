"""Install the GL JS font subsets and the local fallback faces used by the CLI."""
import hashlib
import io
import subprocess
import tarfile
from pathlib import Path

# @fontsource packages and SHA-512 from GL JS e99b5baab package-lock.json.
PACKAGES = [
    ("devanagari", "5.3.2", "f976afc3fb7e9c230275f63f485d074a439b52304ad3d23ad1f293cb824c2bc8c41cacb58a15c992c3b8eeaca2c0df591f726f890b9bbc8289080df27c788f1c"),
    ("hebrew", "5.3.1", "45dfc4b6c35c81165c7a684122e25c290b3cc558e4ba5695d981d6fbbe5d4b7edf03843e012c3cdbef89b8cfbd5955a38d4a8c6f72698469d8a2c879574e6bcb"),
    ("khmer", "5.3.1", "446eb000930ebca592156a2e8f1b0db771d7d675029b40657db44074d1216313f00b59e9f25f196485eba1ea3f22343271edc8759558753d8842a376c7c4d0d8"),
    ("myanmar", "5.3.1", "69363f00d1276960fd5f99b022d3f950b5c7919a3969322b48f8b59fc5b001c3e2ae87a289cfed4948624f08805410e8ed5c3fb2869fe4aad7c9ca5dafc1007b"),
    ("thai", "5.3.1", "33eaa290ac1773d4056bbf3c00bd3f30bf7fe1830cf45679fac270eddd0ddc8ce157a9f8a9c6aef9a2d5b8784c6f58ca974132bf9a83bed5a80b93efdbe88116"),
]


# Arimo is metrically compatible with Arial. Only the local glyph host uses it.
ARIMO = ("arimo", "5.2.6", "0f67c9d031d88c9cf49928aab5de07532904691675a3484cc72160f3f4009c37cd8996a93c35ca69f9515f8643bb2c70908fe88b327dc999307412fbe4c167a1", ("latin",))


# Declares weights 100 to 900 and defaults to 100.
MONTSERRAT = ("montserrat", "6.0.0", "eef8450f34f76e925168084692833b3e242b5a7bf19afd0ed2984250bd3c41915ceff9a2f5101241312b68670e0fbe12a4353a3ce2f7b4442a5fe189851721bd", ("latin",))


# Host fallback only. Keep the Noto 2.001 outlines used for the Linux
# comparison independent of the declared WOFF2 faces in the GL JS styles.
NOTO_REV = "20bc5918912503bc1537a407a694738c33c048aa"  # v20201206-phase3
LOCAL_NOTO = {
    "LICENSE":
        "89013c1965ebf40bffa4c7eb74554a5f390a1992d0c33d34f38a6a6c9648d2d5e663a8e51fa8426fdf2c6c2fff5bb8dedf08e282829659a6b4a950dff7835ec0",
    "hinted/ttf/NotoSansDevanagari/NotoSansDevanagari-Regular.ttf":
        "c141de23851e0838280aa32639b0f26f5220f5e687e5ffaddbd81a08c5d9046a313969731b7853d29f70426ffad1c28e4c84661985db70ac6a5b9eab1bc61d4d",
    "hinted/ttf/NotoSansKhmer/NotoSansKhmer-Regular.ttf":
        "7a26b70c981c581b3c4332a0b36228dd719c0d6d3bd069253a74f80dcbdf9fa38042eda49cdd1251a810556850a636ab336092945cd8e582e7f9a213d240f2fb",
}


def fetch(url, digest):
    data = subprocess.check_output(["curl", "-fsSL", "--retry", "3", url])
    if hashlib.sha512(data).hexdigest() != digest:
        raise SystemExit(f"Unexpected checksum for {url}")
    return data


def save(path, contents):
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.exists() and path.read_bytes() == contents:
        return
    with path.open("xb") as dst:
        dst.write(contents)


def install(dest):
    noto = [(f"noto-sans-{s}", v, digest, (s, "latin") if s == "hebrew" else (s,)) for s, v, digest in PACKAGES]
    static = [("fontsource", "400", *package) for package in [*noto, ARIMO]]
    for scope, weight, name, version, digest, subsets in [*static, ("fontsource-variable", "wght", *MONTSERRAT)]:
        url = f"https://registry.npmjs.org/@{scope}/{name}/-/{name}-{version}.tgz"
        data = fetch(url, digest)
        files = ["LICENSE"] + [f"files/{name}-{lang}-{weight}-normal.woff2" for lang in subsets]
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
            for file in files:
                with archive.extractfile(f"package/{file}") as src:
                    save(dest / name / file, src.read())
    for file, digest in LOCAL_NOTO.items():
        url = f"https://raw.githubusercontent.com/notofonts/noto-fonts/{NOTO_REV}/{file}"
        save(dest / "local-noto" / Path(file).name, fetch(url, digest))


if __name__ == "__main__":
    install(Path(__file__).resolve().parents[1] / "fixtures/render/assets/fonts")
