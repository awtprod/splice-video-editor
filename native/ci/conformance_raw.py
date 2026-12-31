"""Runs the reference application's camera RAW tests against the native `splice` command
(tests/raw_under_test.py with SPLICE_RAW_DECODER=native, and tests/renderer_under_test.py with
SPLICE_RENDERER=native for exports).

The test ids are in conformance-raw.txt beside this script. A test counts only if it passes
**and** called the native command (develop, parse or export) at least once: a listed test that
ran no Rust fails here, so no test can pass by not exercising the port. `--all` runs every test
of the four RAW modules instead and prints which pass, fail, or never reach native code (the
survey behind docs/native/architecture.md, "Phase 3d conformance").

Needs `ffmpeg` and `ffprobe` on PATH, SPLICE_NATIVE_CLI (the `splice` binary) and
SPLICE_DATA_DIR (a scratch directory).

    python3 native/ci/conformance_raw.py [--all] [more test ids ...]
"""
import os
from pathlib import Path
import sys
import unittest

here = Path(__file__).resolve().parent
root = here.parents[1]
sys.path[:0] = [str(root / 'tests'), str(root)]
os.environ.setdefault('SPLICE_RENDERER', 'native')
os.environ.setdefault('SPLICE_RAW_DECODER', 'native')
os.chdir(root)

MODULES = ['tests.test_camera_raw', 'tests.test_camera_raw_hardening', 'tests.test_camera_raw_editorial',
           'tests.test_effects_raw']
args = sys.argv[1:]
survey = '--all' in args
args = [a for a in args if a != '--all']
if survey:
    names = MODULES
else:
    names = args or [
        line.split('#')[0].strip()
        for line in (here / 'conformance-raw.txt').read_text().splitlines()
        if line.split('#')[0].strip()
    ]
unix = [n.split(':', 1)[1].strip() for n in names if n.startswith('unix:')]
if sys.platform == 'win32' and unix:
    print(f'NOTE: {len(unix)} tests skipped on Windows (they need Unix): ' + ', '.join(unix), flush=True)
    unix = []
names = [n for n in names if not n.startswith('unix:')] + unix

from tests import raw_under_test  # noqa: E402  (after the environment is set)


class Counting(unittest.TextTestResult):
    """Records, per test, how many native calls it made."""

    def __init__(self, *a, **k):
        super().__init__(*a, **k)
        self.native = {}
        self.outcome = {}

    def startTest(self, test):
        self._before = dict(raw_under_test.CALLS)
        super().startTest(test)

    def stopTest(self, test):
        delta = {k: raw_under_test.CALLS[k] - self._before.get(k, 0) for k in raw_under_test.CALLS}
        self.native[test.id()] = delta
        self.outcome.setdefault(test.id(), 'ok')
        super().stopTest(test)

    def addFailure(self, test, err):
        self.outcome[test.id()] = 'FAIL'
        super().addFailure(test, err)

    def addError(self, test, err):
        self.outcome[test.id()] = 'ERROR'
        super().addError(test, err)

    def addSkip(self, test, reason):
        self.outcome[test.id()] = 'skip'
        super().addSkip(test, reason)


suite = unittest.defaultTestLoader.loadTestsFromNames(names)
result = unittest.TextTestRunner(verbosity=2, resultclass=Counting).run(suite)
print('\n== per test: outcome, native calls (develop/meta/export)')
ok = True
rust_passed = 0
for test_id, outcome in result.outcome.items():
    calls = result.native.get(test_id, {})
    ran_rust = sum(calls.values()) > 0
    rust_passed += outcome == 'ok' and ran_rust
    tag = 'native' if ran_rust else 'reference only'
    print(f"{outcome:5} {tag:15} {calls.get('develop', 0):3}/{calls.get('meta', 0):3}/{calls.get('export', 0):3}  {test_id}")
    if not survey and (outcome != 'ok' or not ran_rust):
        ok = False
total = len(result.outcome)
print(f'\n{rust_passed} of {total} tests passed with native calls; '
      f'{sum(o == "ok" for o in result.outcome.values())} passed in all.')
sys.exit(0 if ok or survey else 1)
