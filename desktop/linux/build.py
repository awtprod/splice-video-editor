"""Build the Linux amd64 Debian package from a Splice checkout."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from zipfile import ZipFile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1]))
from package_desktop import ROOT, source_files  # noqa: E402

ELECTRON_VERSION = "45.5.0"
ELECTRON_SHA256 = "36b44cd0c3d355ee74557bea2353e4539f96e1a09733a52a052bd093134a6142"
ELECTRON_ZIP = f"electron-v{ELECTRON_VERSION}-linux-x64.zip"
ELECTRON_URL = f"https://github.com/electron/electron/releases/download/v{ELECTRON_VERSION}/{ELECTRON_ZIP}"
SHELL = ROOT / "desktop/windows"
FILENAME = "Splice-Linux-amd64.deb"


def build(output, archive):
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="linux-build-", dir=output) as temporary:
        stage = Path(temporary)
        if archive is None:
            archive = stage / ELECTRON_ZIP
            subprocess.run([
                "curl", "--fail", "--location", "--silent", "--show-error",
                "--max-time", "180", "--max-filesize", "150M", "--output", archive, ELECTRON_URL,
            ], check=True, timeout=195)
        with archive.open("rb") as downloaded:
            if hashlib.file_digest(downloaded, "sha256").hexdigest() != ELECTRON_SHA256:
                raise ValueError("Electron download checksum did not match")

        package = stage / "package"
        app = package / "opt/splice"
        with ZipFile(archive) as distribution:
            distribution.extractall(app)
        (app / "electron").rename(app / "Splice")
        (app / "resources/default_app.asar").unlink(missing_ok=True)
        subprocess.run(["node", SHELL / "fuses.mjs", "harden", app / "Splice"], check=True, timeout=60)

        editor = app / "resources/splice"
        for path in source_files():
            destination = editor / path
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / path, destination)
        entry = app / "resources/app"
        entry.mkdir()
        for name in ("package.json", "main.cjs"):
            shutil.copy2(SHELL / name, entry)
        version = json.loads((entry / "package.json").read_text(encoding="utf-8"))["version"]

        command = package / "usr/bin/splice"
        command.parent.mkdir(parents=True)
        command.symlink_to("/opt/splice/Splice")
        desktop = package / "usr/share/applications/splice.desktop"
        desktop.parent.mkdir(parents=True)
        shutil.copy2(HERE / "splice.desktop", desktop)
        icon = package / "usr/share/icons/hicolor/scalable/apps/splice.svg"
        icon.parent.mkdir(parents=True)
        shutil.copy2(ROOT / "assets/icon.svg", icon)

        control = package / "DEBIAN/control"
        control.parent.mkdir()
        template = (HERE / "control").read_text(encoding="utf-8")
        control.write_text(template.format(version=version.replace("-", "~", 1)), encoding="utf-8")

        # The installed payload must be readable by every user, regardless of the build umask.
        package.chmod(0o755)
        for path in package.rglob("*"):
            if not path.is_symlink():
                path.chmod(0o755 if path.is_dir() else 0o644)
        for executable in ("Splice", "chrome_crashpad_handler"):
            (app / executable).chmod(0o755)
        # Chromium can use its setuid sandbox when unprivileged user namespaces are restricted.
        (app / "chrome-sandbox").chmod(0o4755)
        subprocess.run([
            "dpkg-deb", "--root-owner-group", "-Zgzip", "--build", package, stage / FILENAME,
        ], check=True, timeout=180)
        (stage / FILENAME).replace(output / FILENAME)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--electron-archive", type=Path, help="Use a local copy of the pinned Electron ZIP.")
    args = parser.parse_args()
    build(args.output, args.electron_archive)
