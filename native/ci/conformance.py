"""Runs the reference application's render tests that the native engine passes, against the
`splice` command (tests/renderer_under_test.py, SPLICE_RENDERER=native).

The test ids are in conformance-picture.txt beside this script; the tests that cannot pass yet,
and why, are in docs/native/architecture.md ("Phase 2 conformance"). Needs the `ffmpeg` and
`ffprobe` programs on PATH (the tests make and read their own media), SPLICE_NATIVE_CLI (the
`splice` binary) and SPLICE_DATA_DIR (a scratch directory for the media they make).

    python3 native/ci/conformance.py [more test ids ...]
"""
import os
from pathlib import Path
import sys
import unittest

here = Path(__file__).resolve().parent
root = here.parents[1]
sys.path[:0] = [str(root / 'tests'), str(root)]
os.environ.setdefault('SPLICE_RENDERER', 'native')
os.chdir(root)

names = sys.argv[1:] or [
    line.split('#')[0].strip()
    for line in (here / 'conformance-picture.txt').read_text().splitlines()
    if line.split('#')[0].strip()
]
suite = unittest.defaultTestLoader.loadTestsFromNames(names)
result = unittest.TextTestRunner(verbosity=2).run(suite)
sys.exit(0 if result.wasSuccessful() else 1)
