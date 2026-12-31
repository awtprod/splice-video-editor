"""Runs the reference application's render tests that the native engine passes, against the
`splice` command (tests/renderer_under_test.py, SPLICE_RENDERER=native).

The test ids are in conformance-picture.txt beside this script; the tests that cannot pass yet,
and why, are in docs/native/architecture.md ("Phase 2 conformance"). Needs the `ffmpeg` and
`ffprobe` programs on PATH (the tests make and read their own media), SPLICE_NATIVE_CLI (the
`splice` binary) and SPLICE_DATA_DIR (a scratch directory for the media they make).

    python3 native/ci/conformance.py [--only plain,parity,sound] [more test ids ...]

`--only` runs those groups of the list (CI runs them as separate jobs, so each has its own
time limit): `plain` (plain and `unix:` entries), `parity`, `sound`. Every listed test is in
exactly one group, so the groups together are the whole list.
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

args = sys.argv[1:]
only = None
if args[:1] == ['--only']:
    if len(args) < 2:
        sys.exit('--only needs a comma-separated list of groups: plain, parity, sound')
    only = set(args[1].split(','))
    unknown = only - {'plain', 'parity', 'sound'}
    if unknown or not only:
        sys.exit(f'--only: unknown groups {sorted(unknown)} (plain, parity, sound)')
    args = args[2:]
entries = args or [
    line.split('#')[0].strip()
    for line in (here / 'conformance-picture.txt').read_text().splitlines()
    if line.split('#')[0].strip()
]
# "parity: <test id>" runs the test with SPLICE_PARITY=1: every native render is also rendered
# by the reference and must match it (tests/renderer_under_test.py).
# "sound: <test id>" runs it with SPLICE_NATIVE_SOUND=1: the sound is mixed by splice-audio too
# (needs SPLICE_AUDIO_RENDERER, the splice-audio binary).
unix = [e.split(':', 1)[1].strip() for e in entries if e.startswith('unix:')]
if sys.platform == 'win32' and unix:
    print(f'NOTE: {len(unix)} tests skipped on Windows (their module needs Unix): ' + ', '.join(unix), flush=True)
    unix = []
plain = [e for e in entries if not e.startswith(('parity:', 'unix:', 'sound:'))] + unix
parity = [e.split(':', 1)[1].strip() for e in entries if e.startswith('parity:')]
sound = [e.split(':', 1)[1].strip() for e in entries if e.startswith('sound:')]
if sound and (only is None or 'sound' in only) and not os.environ.get('SPLICE_AUDIO_RENDERER'):
    print(f'ERROR: {len(sound)} tests need SPLICE_AUDIO_RENDERER (the splice-audio binary)', flush=True)
    sys.exit(1)
# SPLICE_PARITY=1 from outside compares every test with the reference, not only the marked ones.
everything = os.environ.get('SPLICE_PARITY') == '1'
if os.environ.get('SPLICE_NATIVE_H264'):
    print(f"NOTE: H.264/HEVC requests are encoded as {os.environ['SPLICE_NATIVE_H264']} "
          '(no hardware encoder here); test names that say H.264 are checking ProRes output.', flush=True)
ok = True
groups = (('plain', plain, '1' if everything else '0', '0'), ('parity', parity, '1', '0'),
          ('sound', sound, '1' if everything else '0', '1'))
for group, names, mode, mixed in groups:
    if not names or (only is not None and group not in only):
        continue
    os.environ['SPLICE_PARITY'] = mode
    os.environ['SPLICE_NATIVE_SOUND'] = mixed
    print(f'== {len(names)} tests' + (' compared with the reference export (parity)' if mode == '1' else '')
          + (' with the sound mixed by splice-audio' if mixed == '1' else ''), flush=True)
    suite = unittest.defaultTestLoader.loadTestsFromNames(names)
    ok &= unittest.TextTestRunner(verbosity=2).run(suite).wasSuccessful()
sys.exit(0 if ok else 1)
