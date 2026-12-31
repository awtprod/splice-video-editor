"""The licence files every package stages (stage.stage_licences), from a stand-in FFmpeg SDK:
Splice's licence (the repository's LICENSE), its NOTICE, FFmpeg's LGPL texts and source;
and the programs: the Blackmagic RAW helper is in, its test stand-in is out.

    python3 native/packaging/test_stage.py
"""

import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import stage  # noqa: E402


def finds_a_crate_beside_an_author_not_in_ascii(t: Path) -> bool:
    """`stage.crate_dir` where the system's text is not UTF-8, as on Windows: a dependency's author has an Á."""
    crate = {"name": "some-crate", "authors": ["Ángel"], "manifest_path": str(t / "some-crate" / "Cargo.toml")}
    told = t / "metadata.json"
    told.write_bytes(json.dumps({"packages": [crate]}, ensure_ascii=False).encode("utf-8"))
    code = (
        "import subprocess, sys; sys.path.insert(0, sys.argv[1]); import stage; run = subprocess.run\n"
        "says = [sys.executable, '-c', 'import sys; sys.stdout.buffer.write(open(sys.argv[1], \"rb\").read())', sys.argv[2]]\n"
        "subprocess.run = lambda _, **how: run(says, **how)\n"
        "assert stage.crate_dir('some-crate').name == 'some-crate'"
    )
    here = str(Path(__file__).resolve().parent)
    env = {**os.environ, "LC_ALL": "C", "PYTHONUTF8": "0", "PYTHONCOERCECLOCALE": "0"}
    return subprocess.run([sys.executable, "-c", code, here, str(told)], env=env).returncode == 0


def main() -> int:
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        sdk = t / "sdk"
        for name in stage.FFMPEG_NOTICES:
            (sdk / name).parent.mkdir(parents=True, exist_ok=True)
            (sdk / name).write_text("GNU LESSER GENERAL PUBLIC LICENSE\n" if name == "COPYING.LGPLv2.1" else name)
        (sdk / "notices").mkdir()
        (sdk / "notices" / "zlib.txt").write_text("zlib")
        (sdk / "source").mkdir()
        (sdk / "source" / "ffmpeg-8.1.3.tar.xz").write_bytes(b"x")
        rust = t / "THIRD-PARTY-RUST.txt"
        rust.write_text("serde 1.0\nUsed by:\n")
        failures = []
        what = "a crate is found beside an author whose name is not ASCII"
        ok = finds_a_crate_beside_an_author_not_in_ascii(t)
        print(f"{'ok  ' if ok else 'FAIL'} {what}")
        if not ok:
            failures.append(what)
        for platform in ["linux", "windows"]:
            out = t / platform
            stage.stage_licences(platform, sdk, rust, out)
            lic = out / "licenses"
            checks = {
                "SPLICE-LICENSE.txt is the repository's LICENSE": (lic / "SPLICE-LICENSE.txt").read_bytes()
                == (stage.REPO / "LICENSE").read_bytes(),
                "NOTICE is the repository's NOTICE": (lic / "NOTICE").is_file()
                and (lic / "NOTICE").read_bytes() == (stage.REPO / "NOTICE").read_bytes(),
                "NOTICE names the copyright": "Copyright 2026 the Splice contributors"
                in (lic / "NOTICE").read_text() if (lic / "NOTICE").is_file() else False,
                "FFmpeg's LGPL text": "GNU LESSER GENERAL PUBLIC LICENSE" in (lic / "ffmpeg" / "COPYING.LGPLv2.1").read_text(),
                "whisper.cpp's licence": "Permission is hereby granted"
                in (lic / "embedded" / "whisper.cpp-LICENSE.txt").read_text(),
                "FFmpeg's source": (lic / "ffmpeg" / "source" / "ffmpeg-8.1.3.tar.xz").is_file(),
            }
            for what, ok in checks.items():
                print(f"{'ok  ' if ok else 'FAIL'} {platform}: {what}")
                if not ok:
                    failures.append(f"{platform}: {what}")
            # The programs: Splice's own Blackmagic RAW helper is there; a test part, or a library of
            # Blackmagic's, stops the package.
            exe = ".exe" if platform == "windows" else ""
            release = t / f"release-{platform}"
            release.mkdir()
            for _, binary in stage.PROGRAMS:
                (release / f"{binary}{exe}").write_text(binary)
            (release / "libsplice_braw_standin.so").write_text("the build folder may hold it")
            programs = t / f"programs-{platform}"
            stage.stage_programs(platform, release, programs)
            names = sorted(p.name for p in programs.iterdir())
            checks = {
                "splice-braw is shipped": f"splice-braw{exe}" in names,
                "the stand-in library is left behind": not any("standin" in n for n in names),
            }
            stage.refuse_test_parts(programs)
            for bad in ["splice_braw_standin.dll", "libBlackmagicRawAPI.so"]:
                (programs / bad).write_text("x")
                try:
                    stage.refuse_test_parts(programs)
                    checks[f"{bad} stops the package"] = False
                except SystemExit:
                    checks[f"{bad} stops the package"] = True
                (programs / bad).unlink()
            for what, ok in checks.items():
                print(f"{'ok  ' if ok else 'FAIL'} {platform}: {what}")
                if not ok:
                    failures.append(f"{platform}: {what}")
        if failures:
            print("test_stage: " + "; ".join(failures), file=sys.stderr)
            return 1
    print("test_stage: both platforms stage the licence, NOTICE and FFmpeg's LGPL, and no test part")
    return 0


if __name__ == "__main__":
    sys.exit(main())
