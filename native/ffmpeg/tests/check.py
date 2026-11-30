"""Compare the installed SDK registry and decode one frame/cue per fixture."""
from pathlib import Path
import subprocess
import sys
import tempfile
import zipfile

here = Path(__file__).resolve().parent
probe = Path(sys.argv[1]).resolve()
if sys.platform == "win32":
    probe = probe.with_suffix(".exe")
platform = sys.argv[2]
expected = set()
for line in (here / "expected.txt").read_text().splitlines():
    target, kind, *names = line.split()
    if target in ("all", platform):
        expected.update(f"{kind} {name}" for name in names)
actual = set(subprocess.check_output([probe], text=True, timeout=10).splitlines())
if actual != expected:
    sys.exit(f"missing: {sorted(expected-actual)}; unexpected: {sorted(actual-expected)}")

with tempfile.TemporaryDirectory() as tmp, zipfile.ZipFile(here / "fixtures.zip") as samples:
    for name in samples.namelist():
        path = Path(samples.extract(name, tmp))
        codec = path.stem.split("-")[0]
        subprocess.run([probe, path, codec], check=True, timeout=15)
        print(f"Decoded {name} with {codec}")
