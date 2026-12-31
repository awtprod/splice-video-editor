"""Lays out one platform's Splice package tree: the programs, the private FFmpeg libraries and
every licence file. The Windows installer and the Linux packages are made from this tree.

    python3 native/packaging/stage.py --platform linux|windows --target-dir native/target \
        --ffmpeg SDK_DIR --rust-notices THIRD-PARTY-RUST.txt --out DIR

Layout (the same on both platforms, so the app finds its licences beside itself):

    splice-app[.exe] splice[.exe] ...   the programs
    lib/lib*-splice.so.N                Linux: FFmpeg's shared libraries ($ORIGIN/lib rpath)
    av*-N.dll sw*-N.dll                 Windows: FFmpeg's DLLs next to the programs
    splice.ico                          Windows: shortcut and file-type icon
    README.txt                          what is where, settings and recovery folders
    licenses/                           see packaging/licenses/README.txt

It refuses a tree that would break the licence rules: a missing notice, a GPL FFmpeg (checked
again by ci/check_ffmpeg_licence.py) or a library that is not one of the five.
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

PACKAGING = Path(__file__).resolve().parent
NATIVE = PACKAGING.parent
REPO = NATIVE.parent

# The programs a package ships (cargo package -> binary). splice-model's replay tool and the
# test-media helpers are development tools and stay out, as does splice-braw-standin (a library that
# plays Blackmagic's part in tests). splice-braw holds nothing of
# Blackmagic's: it loads the library the user installed.
PROGRAMS = [
    ("splice-app", "splice-app"),
    ("splice-cli", "splice"),
    ("splice-audio", "splice-audio"),
    ("splice-aaf", "splice-aaf"),
    ("splice-interchange", "splice-interchange"),
    ("splice-nleprojects", "splice-nleprojects"),
    ("splice-player", "splice-player"),
    ("splice-braw", "splice-braw"),
]
# Test parts of the workspace, and libraries of Blackmagic's: never in a package.
NEVER_SHIPPED = re.compile(r"standin|testmedia|blackmagicraw", re.IGNORECASE)
# The programs that load FFmpeg (splice-interchange and splice-nleprojects are pure data, and
# splice-braw loads nothing but the user's Blackmagic RAW library).
LINKS_FFMPEG = ["splice-app", "splice", "splice-audio", "splice-aaf", "splice-player"]
FFMPEG_LIBS = ["avcodec", "avformat", "avutil", "swresample", "swscale"]
PY_PREMIERE_HEADER = """\
Embedded in splice-app and splice-nleprojects (the Premiere project writer):
  - the native effect templates for Lumetri Color, Motion, Opacity and Volume
    (vendor/splice-effects/*.xml.gz in the source repository), and
  - the title (graphics) template (vendor/py_premiere/data/text_template.py),
from the py-premiere project and its corpus (https://github.com/Pouf/py-premiere,
commit ce75c9935cbf75f8b7492eb7c92ffed66d32677a), under the following licence:

"""
WHISPER_HEADER = """\
Compiled into splice-app: whisper.cpp with its ggml library (https://github.com/ggml-org/whisper.cpp),
which turns speech into text on the user's own computer, under the following licence. (Its rotary
embedding is Copyright (c) 2023 Jeffrey Quesnelle and Bowen Peng, under the same one.) The speech models
are not part of this package: the editor fetches one from its publisher when the user agrees to it.

"""
# Lines the FFmpeg notice must hold verbatim on every platform (the smoke tests match them).
GPL_SOURCE_SENTENCE = "The source archive contains GPL-licensed components that this build does not enable."
LINUX_UNMODIFIED = "The Linux libraries are built from the unmodified FFmpeg {version} release."
FFMPEG_NOTICES = ["LICENSE.md", "CREDITS", "COPYING.LGPLv2.1", "BUILD-INFO.txt", "THIRD-PARTY-NOTICES.md"]


def fail(msg: str) -> None:
    print(f"stage: {msg}", file=sys.stderr)
    sys.exit(1)


def copy(src: Path, dst: Path) -> None:
    if not src.is_file():
        fail(f"missing {src}")
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, dst, follow_symlinks=True)


def crate_dir(name: str) -> Path:
    """The source folder of a locked dependency (for licence files shipped inside a crate)."""
    out = subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1"],
        cwd=NATIVE,
        check=True,
        capture_output=True,
    ).stdout
    # (Cargo writes UTF-8, which is not what Windows takes text for: json reads the bytes.)
    for p in json.loads(out)["packages"]:
        if p["name"] == name:
            return Path(p["manifest_path"]).parent
    fail(f"crate {name} is not in Cargo.lock")
    raise AssertionError


def stage_programs(platform: str, release: Path, out: Path) -> None:
    exe = ".exe" if platform == "windows" else ""
    for _, binary in PROGRAMS:
        copy(release / f"{binary}{exe}", out / f"{binary}{exe}")
        if platform == "linux":
            (out / binary).chmod(0o755)


def refuse_test_parts(out: Path) -> None:
    """Fails when the tree holds a test part, or a library of Blackmagic's (neither is ever shipped)."""
    wrong = sorted(str(p.relative_to(out)) for p in out.rglob("*") if p.is_file() and NEVER_SHIPPED.search(p.name))
    if wrong:
        fail(f"these are not to be shipped: {', '.join(wrong)}")


def stage_ffmpeg(platform: str, sdk: Path, out: Path) -> None:
    if platform == "linux":
        # Only the soname files the programs load; symlinks become the real files.
        pattern = re.compile(r"lib(%s)-splice\.so\.\d+$" % "|".join(FFMPEG_LIBS))
        found = sorted(p for p in (sdk / "lib").iterdir() if pattern.fullmatch(p.name))
        dest = out / "lib"
    else:
        pattern = re.compile(r"(%s)-\d+\.dll$" % "|".join(FFMPEG_LIBS))
        found = sorted(p for p in (sdk / "bin").iterdir() if pattern.fullmatch(p.name))
        dest = out
    names = {pattern.fullmatch(p.name).group(1) for p in found}
    if names != set(FFMPEG_LIBS) or len(found) != len(FFMPEG_LIBS):
        fail(f"expected one of each FFmpeg library in {sdk}, found {[p.name for p in found]}")
    for p in found:
        copy(p, dest / p.name)


def ffmpeg_notice(platform: str, sdk: Path) -> str:
    """REPLACING-FFMPEG.txt for one platform, from the one template both platforms share. The
    required statements must each be a whole line of the result (the smoke tests match them
    exactly)."""
    tarballs = sorted((sdk / "source").glob("ffmpeg-*.tar.xz"))
    if len(tarballs) != 1:
        fail(f"expected one FFmpeg source tarball in {sdk / 'source'}, found {[t.name for t in tarballs]}")
    version = tarballs[0].name.removeprefix("ffmpeg-").removesuffix(".tar.xz")
    this = {
        "linux": "Linux; its libraries are the unmodified release (windows-time.patch is not applied).",
        "windows": "Windows; its libraries include the windows-time.patch change above.",
    }[platform]
    text = (PACKAGING / "licenses" / "REPLACING-FFMPEG.txt.in").read_text(encoding="utf-8")
    text = text.replace("{ffmpeg_version}", version).replace("{this_package}", this)
    lines = text.splitlines()
    for required in [GPL_SOURCE_SENTENCE, LINUX_UNMODIFIED.format(version=version)]:
        if required not in lines:
            fail(f"the FFmpeg notice lacks the line {required!r}")
    if "{" in text:
        fail("the FFmpeg notice has an unfilled placeholder")
    return text


def stage_licences(platform: str, sdk: Path, rust_notices: Path, out: Path) -> None:
    lic = out / "licenses"
    for name in ["README.txt", "SPLICE-LICENSE.txt"]:
        copy(PACKAGING / "licenses" / name, lic / name)
    # Splice's own licence is the repository's, and its NOTICE (copyright, what the licence
    # covers, FFmpeg's own licence) travels with it, as the Apache License asks.
    if (PACKAGING / "licenses" / "SPLICE-LICENSE.txt").read_bytes() != (REPO / "LICENSE").read_bytes():
        fail("licenses/SPLICE-LICENSE.txt is not the repository's LICENSE")
    copy(REPO / "NOTICE", lic / "NOTICE")
    text = rust_notices.read_text(encoding="utf-8")
    if "Used by:" not in text:
        fail(f"{rust_notices} does not look like cargo-about's output")
    copy(rust_notices, lic / "THIRD-PARTY-RUST.txt")
    # FFmpeg: the SDK's notices, the licences of its inputs and the exact source and recipe.
    ff = lic / "ffmpeg"
    for name in FFMPEG_NOTICES:
        copy(sdk / name, ff / name)
    (ff / "REPLACING-FFMPEG.txt").parent.mkdir(parents=True, exist_ok=True)
    (ff / "REPLACING-FFMPEG.txt").write_text(ffmpeg_notice(platform, sdk), encoding="utf-8", newline="\n")
    for folder in ["notices", "source"]:
        if not (sdk / folder).is_dir():
            fail(f"missing {sdk / folder}")
        shutil.copytree(sdk / folder, ff / folder, dirs_exist_ok=True)
    if not list((ff / "source").glob("ffmpeg-*.tar.xz")):
        fail("the FFmpeg source tarball is missing from the SDK's source folder")
    # Fonts: egui's interface fonts (inside the epaint_default_fonts crate) and the title fonts.
    fonts = lic / "fonts"
    egui_fonts = crate_dir("epaint_default_fonts") / "fonts"
    for name in ["UFL.txt", "OFL.txt", "Hack-Regular.txt", "emoji-icon-font-mit-license.txt", "egui-icons.txt"]:
        copy(egui_fonts / name, fonts / f"egui-{name}")
    for name in ["dmsans-LICENSE.txt", "ibmplexmono-LICENSE.txt"]:
        copy(REPO / "assets" / "fonts" / name, fonts / name)
    # Data compiled into the programs with include_bytes!/include_str!, which cargo-about cannot
    # see: the Premiere exporter's effect and title templates (splice-nleprojects, linked into
    # splice-app too) come from the MIT-licensed py-premiere corpus.
    py_premiere = REPO / "vendor" / "py-premiere-LICENSE"
    if not py_premiere.is_file():
        fail(f"missing {py_premiere}")
    embedded = lic / "embedded" / "py-premiere-LICENSE.txt"
    embedded.parent.mkdir(parents=True, exist_ok=True)
    embedded.write_text(PY_PREMIERE_HEADER + py_premiere.read_text(encoding="utf-8"), encoding="utf-8", newline="\n")
    # And the C++ inside a crate: cargo-about sees only the bindings' own licence.
    whisper = (crate_dir("whisper-rs-sys") / "whisper.cpp" / "LICENSE").read_text(encoding="utf-8")
    (lic / "embedded" / "whisper.cpp-LICENSE.txt").write_text(WHISPER_HEADER + whisper, encoding="utf-8", newline="\n")


def readme(platform: str, version: str) -> str:
    if platform == "windows":
        where = (
            "Settings, layout and shortcuts:  %APPDATA%\\Splice\n"
            "Crash-recovery autosaves:        %APPDATA%\\Splice\\autosave\n"
        )
    else:
        where = (
            "Settings, layout and shortcuts:  $XDG_CONFIG_HOME/splice (usually ~/.config/splice)\n"
            "Crash-recovery autosaves:        $XDG_CONFIG_HOME/splice/autosave\n"
        )
    return (
        f"Splice {version}\n"
        "=============\n\n"
        "splice-app          the editor (opens a .splice project given on the command line)\n"
        "splice              render, export, probe and convert projects from the command line\n"
        "splice-audio        the sound mixer and renderer\n"
        "splice-aaf          AAF turnover\n"
        "splice-interchange  FCPXML, EDL and OTIO interchange\n"
        "splice-nleprojects  Premiere and Resolve projects\n"
        "splice-player       a standalone media player\n"
        "splice-braw         reads Blackmagic RAW with the library you installed (Splice starts it by itself)\n\n"
        f"{where}"
        "SPLICE_CONFIG_DIR (or splice-app --config DIR) moves both. Uninstalling Splice leaves them\n"
        "and your projects alone.\n\n"
        "Licences: see the licenses folder (or Help -> Licences in the editor).\n"
    )


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--platform", choices=["linux", "windows"], required=True)
    ap.add_argument("--target-dir", type=Path, default=NATIVE / "target")
    ap.add_argument("--ffmpeg", type=Path, required=True, help="the Splice FFmpeg SDK (native/ffmpeg)")
    ap.add_argument("--rust-notices", type=Path, required=True, help="cargo-about's THIRD-PARTY-RUST.txt")
    ap.add_argument("--out", type=Path, required=True)
    a = ap.parse_args()
    sys.path.insert(0, str(PACKAGING))
    from version import version

    if a.out.exists() and any(a.out.iterdir()):
        fail(f"{a.out} is not empty")
    a.out.mkdir(parents=True, exist_ok=True)
    stage_programs(a.platform, a.target_dir / "release", a.out)
    stage_ffmpeg(a.platform, a.ffmpeg, a.out)
    stage_licences(a.platform, a.ffmpeg, a.rust_notices, a.out)
    if a.platform == "windows":
        copy(PACKAGING / "icons" / "splice.ico", a.out / "splice.ico")
    (a.out / "README.txt").write_text(readme(a.platform, version()), encoding="utf-8", newline="\n")
    refuse_test_parts(a.out)
    guard = [sys.executable, str(NATIVE / "ci" / "check_ffmpeg_licence.py")]
    if a.platform == "linux":
        # Each program that links FFmpeg must resolve the private libraries beside it ($ORIGIN/lib),
        # not a system FFmpeg: checked with the loader's own answer (ldd), library path cleared.
        env = {k: v for k, v in os.environ.items() if k != "LD_LIBRARY_PATH"}
        for binary in LINKS_FFMPEG:
            subprocess.run(guard + ["--binary", str(a.out / binary), str(a.out / "lib")], check=True, env=env)
    else:
        subprocess.run(guard + [str(a.out)], check=True)
    print(f"stage: {a.platform} tree in {a.out}")


if __name__ == "__main__":
    main()
