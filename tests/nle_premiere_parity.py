"""Premiere parity of splice-nleprojects with the reference, on every Adobe fixture sequence.

    python3 tests/nle_premiere_parity.py native/target/release/splice-nleprojects

1. Opening: the native project must equal the reference's exactly, after both pass through JSON:
   the same keys, the same values (floats to 1e-9 relative), and the same JSON number type (an int
   where the reference has an int, a float where it has a float).
2. Saving, unedited and with each edit below: the native XML must equal the reference's byte for
   byte, or reopen (in the reference) to the same project with only new marker ids differing; a
   save only native refuses must say the edit is not ported; a save both refuse is fine. Any other
   outcome fails the run.
"""
import copy
import gzip
import json
import math
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
os.chdir(ROOT)
from premiere import MEDIA_ROOT, open_project, save_project  # noqa: E402

EXE = sys.argv[1]
ROOTS = ['--media-root', str(MEDIA_ROOT), '--assets-root', str(ROOT / 'assets')]


def same(a, b, path):
    if isinstance(a, bool) or isinstance(b, bool):
        return [] if a is b else [f'{path}: {a!r} != {b!r}']
    if isinstance(a, (int, float)) and isinstance(b, (int, float)):
        # Exact JSON type first (int vs float), then value.
        if type(a) is not type(b):
            return [f'{path}: type {type(a).__name__} {a!r} vs {type(b).__name__} {b!r}']
        if a == b or (math.isfinite(a) and abs(a - b) <= 1e-9 * max(1, abs(a))):
            return []
        return [f'{path}: {a!r} != {b!r}']
    if isinstance(a, dict) and isinstance(b, dict):
        out = []
        for k in sorted(set(a) | set(b)):
            if k not in a or k not in b:
                out.append(f'{path}.{k}: only in {"reference" if k in a else "native"}: {(a.get(k) if k in a else b.get(k))!r}'[:300]); continue
            out += same(a[k], b[k], f'{path}.{k}')
        return out
    if isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b): return [f'{path}: length {len(a)} vs {len(b)}']
        return [x for i, (p, q) in enumerate(zip(a, b)) for x in same(p, q, f'{path}[{i}]')]
    return [] if a == b else [f'{path}: {a!r} != {b!r}'[:300]]

def native(command, data, index=0):
    args = [EXE, command, *ROOTS] + (['--index', str(index)] if command == 'premiere-open' else [])
    run = subprocess.run(args, input=data, capture_output=True)
    if run.returncode:
        raise ValueError(run.stderr.decode().strip())
    return run.stdout


def xml(b):
    return gzip.decompress(b) if b[:2] == b'\x1f\x8b' else b


def strip(p):
    p = dict(p)
    p.pop('premiereOriginal', None)
    for m in p.get('markers', []):
        m.pop('id', None)
    return p


EDITS = {
  'unedited': lambda p: None,
  'volume+duration': lambda p: [c.update(volume=45, duration=c['duration'] * .5) for c in p['clips'] if c['type'] == 'audio'][:1],
  'move-start': lambda p: [c.update(start=c['start'] + 1) for c in p['clips'][:1]],
  'lock-track': lambda p: p.setdefault('trackState', {}).update({'video:1': {'locked': True, 'syncLocked': False, 'hidden': True}}),
  'timecode': lambda p: p.update(startTimecode=90000, dropFrame=False),
  'marker': lambda p: p.setdefault('markers', []).append({'id': 'new', 'name': 'Added', 'time': 1.5, 'note': 'n', 'duration': .5, 'color': 'blue'}),
  'delete-clip': lambda p: p['clips'].pop(0) if p['clips'] else None,
  'color': lambda p: [c.update(color={**c.get('color', {}), 'saturation': 73, 'contrast': 120}) for c in p['clips'] if c['type'] == 'video'][:1],
  'opacity+transform': lambda p: [c.update(opacity=50, transform={'x': 10, 'y': 0, 'scale': 110, 'rotation': 5}) for c in p['clips'] if c['type'] == 'video'][:1],
  'disable': lambda p: [c.update(enabled=False) for c in p['clips'][:1]],
  'speed': lambda p: [c.update(speed=2.0) for c in p['clips'] if c['type'] == 'video' and not c.get('nativeTimeRemap')][:1],
  'audio-mix': lambda p: p.setdefault('trackMix', {}).update({'-1': {'gain': 80, 'pan': 20, 'mute': True, 'solo': False}}),
  'fades': lambda p: [c.update(fadeIn=.25, fadeOut=.25) for c in p['clips'] if c['type'] == 'audio'][:1],
}

def main():
    problems, opens, outcomes = [], 0, {}
    for fixture in sorted((ROOT / 'tests/fixtures').glob('*.prproj')):
        data = fixture.read_bytes()
        count = max(1, len(open_project(data).get('premiereSequences') or []))
        for index in range(count):
            ref = json.loads(json.dumps(open_project(data, index)))
            nat = json.loads(native('premiere-open', data, index))
            opens += 1
            problems += [f'open {fixture.name}[{index}]{d}' for d in same(ref, nat, '')[:5]]
            for name, edit in EDITS.items():
                p = copy.deepcopy(ref)
                edit(p)
                try:
                    r, r_err = save_project(copy.deepcopy(p)), None
                except Exception as error:
                    r, r_err = None, error
                try:
                    n, n_err = native('premiere-save', json.dumps(p).encode()), None
                except ValueError as error:
                    n, n_err = None, str(error)
                if r_err and n_err:
                    kind = 'both refuse'
                elif n_err:
                    kind = 'only native refuses'
                    if 'not ported' not in n_err:
                        problems.append(f'save {fixture.name}[{index}] {name}: native refused without saying why: {n_err}')
                elif r_err:
                    kind = 'only the reference refuses'
                    problems.append(f'save {fixture.name}[{index}] {name}: native saved what the reference refuses ({r_err})')
                elif xml(r) == xml(n):
                    kind = 'same XML'
                elif strip(open_project(r, index)) == strip(open_project(n, index)):
                    kind = 'same reopened project'
                else:
                    kind = 'different'
                    problems.append(f'save {fixture.name}[{index}] {name}: the saved projects differ')
                outcomes[kind] = outcomes.get(kind, 0) + 1
    print(json.dumps({'opens': opens, 'saves': outcomes, 'problems': problems}, indent=1))
    return 1 if problems else 0


if __name__ == '__main__':
    sys.exit(main())
