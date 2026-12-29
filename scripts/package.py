"""Assemble a Windows release from a clean build. Never archive an installation."""
from argparse import ArgumentParser
from hashlib import sha256
import json
from pathlib import Path
import re
from zipfile import ZIP_DEFLATED, ZipFile

ROOT = Path(__file__).resolve().parents[1]
LAUNCHER = ROOT / "launcher"
TAURI = LAUNCHER / "src-tauri"


def contents(native, launcher):
    files = {
        "Polka.exe": launcher / "polka-launcher.exe",
        "polka-core.exe": native / "polka-core.exe",
        "Test-HUD.cmd": ROOT / "scripts/Test-HUD.cmd",
        "Test-Shadows.cmd": ROOT / "scripts/Test-Shadows.cmd",
        "Test-Both.cmd": ROOT / "scripts/Test-Both.cmd",
        "bin/polka-native.exe": native / "polka-native.exe",
        "bin/polka_native.dll": native / "polka_native.dll",
        "bin/make-pack.exe": native / "make-pack.exe",
        "README.md": ROOT / "README.md",
        "LICENSE": ROOT / "LICENSE",
        "licenses/Archivo.txt": LAUNCHER / "public/brand/OFL-PolkaDisplay.txt",
        "licenses/overlay-fonts.txt": ROOT / "native/crates/darner-overlay/assets/OFL.txt",
        "licenses/NIS.txt": ROOT / "native/crates/darner-pc/shaders/nis/LICENSE.txt",
        "licenses/VIrage-SOURCE.txt": TAURI / "virage/SOURCE.txt",
        "licenses/VIrage-LICENSE.txt": TAURI / "virage/LICENSE",
        "licenses/VIrage-THIRD_PARTY_LICENSES.txt": TAURI / "virage/THIRD_PARTY_LICENSES.txt",
        "licenses/libdeflate.txt": ROOT / "native/third-party/libdeflate-1.27/COPYING",
        "licenses/opus.txt": ROOT / "native/third-party/opus-1.5.2/COPYING",
    }
    items = {}
    for name, source in files.items():
        if source.is_symlink() or not source.is_file():
            raise ValueError(f"Missing or linked input {name}")
        data = source.read_bytes()
        if name.endswith(".cmd"):
            data = data.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n")
        if not data or (name.endswith((".exe", ".dll")) and not data.startswith(b"MZ")):
            raise ValueError(f"Invalid input {name}")
        items["Polka/" + name] = data
    return items


def verify(path, items):
    with ZipFile(path) as archive:
        if archive.namelist() != list(items):
            raise ValueError("Release entries differ from the allowlist")
        for member in archive.infolist():
            expected = items[member.filename]
            if member.file_size != len(expected) or archive.read(member) != expected:
                raise ValueError(f"Unexpected content in {member.filename}")


def main():
    parser = ArgumentParser()
    parser.add_argument("--native", type=Path, default=ROOT / "native/target/release")
    parser.add_argument("--launcher", type=Path, default=TAURI / "target/release")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    version = json.loads((LAUNCHER / "package.json").read_text(encoding="utf8"))["version"]
    app = json.loads((TAURI / "tauri.conf.json").read_text(encoding="utf8"))
    if not re.fullmatch(r"[0-9]+[.][0-9]+[.][0-9]+", version) or version != app["version"]:
        raise ValueError("Expected matching stable versions")
    if args.out.resolve().is_relative_to(ROOT):
        raise ValueError("Use an output directory outside the source tree")
    files = contents(args.native, args.launcher)
    args.out.mkdir(parents=True, exist_ok=True)
    dest = args.out / f"Polka-v{version}.zip"
    with ZipFile(dest, "x", compression=ZIP_DEFLATED, compresslevel=9) as archive:
        for name, data in files.items():
            archive.writestr(name, data)
    verify(dest, files)
    print(sha256(dest.read_bytes()).hexdigest(), dest.name)


if __name__ == "__main__":
    main()
