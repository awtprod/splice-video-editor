"""The licence files every package stages (stage.stage_licences), from a stand-in FFmpeg SDK:
Splice's licence (the repository's LICENSE), its NOTICE, FFmpeg's LGPL texts and source.

    python3 native/packaging/test_stage.py
"""

import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import stage  # noqa: E402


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
                "FFmpeg's source": (lic / "ffmpeg" / "source" / "ffmpeg-8.1.3.tar.xz").is_file(),
            }
            for what, ok in checks.items():
                print(f"{'ok  ' if ok else 'FAIL'} {platform}: {what}")
                if not ok:
                    failures.append(f"{platform}: {what}")
        if failures:
            print("test_stage: " + "; ".join(failures), file=sys.stderr)
            return 1
    print("test_stage: both platforms stage the licence, NOTICE and FFmpeg's LGPL")
    return 0


if __name__ == "__main__":
    sys.exit(main())
