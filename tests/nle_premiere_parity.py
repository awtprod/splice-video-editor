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

def _camera():
    """A 6 s camera file with sound (tiny), in Splice's media folder as /media/... ."""
    folder = MEDIA_ROOT / 'nle-parity'
    folder.mkdir(parents=True, exist_ok=True)
    path = folder / 'camera.mp4'
    if not path.exists():
        subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-f', 'lavfi', '-i', 'color=c=blue:s=64x36:r=25:d=6', '-f', 'lavfi', '-i',
                        'sine=frequency=440:sample_rate=48000:duration=6', '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-c:a', 'aac',
                        '-shortest', str(path)], check=True)
    return '/media/' + str(path.relative_to(MEDIA_ROOT))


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
  'add-title': lambda p: p['clips'].append(dict(type='title', title='Added', start=0.5, duration=1, track=3)),
  'add-clip': lambda p: (p['media'].append(dict(id='new-ridge', src='assets/ridge.mp4')),
                         p['clips'].append(dict(type='video', mediaId='new-ridge', start=30, duration=1, track=3, **{'in': 0}))),
  'title-text': lambda p: [c.update(title='Retitled') for c in p['clips'] if c['type'] == 'title'][:1],
  'dissolve-on-cut': lambda p: [c.update(transition='dissolve', transitionDuration=.2, transitionBefore=.1) for c in p['clips'][1:2] if c['type'] == 'video'],
}

def _new_projects(camera):
    """New projects (no original): the reference's test shapes and a few more."""
    media = [dict(id=n, src=f'assets/{n}.mp4') for n in ('ridge', 'valley')]
    cam = [dict(id='camera', type='video', src=camera, duration=6)]
    two = [dict(type='video', mediaId=m['id'], start=2 * i, duration=2, track=1, **{'in': 1}) for i, m in enumerate(media)]
    yield 'wipe', dict(name='Wipe', fps=25, media=media, clips=[two[0], dict(two[1], transition='wipe', transitionDuration=.8)])
    yield 'dissolve+title', dict(name='Cut', fps=25, media=media, clips=[dict(c, color={'saturation': 73}, transition='dissolve' if i else 'none') for i, c in enumerate(two)] + [dict(type='title', title='Test title', start=.4, duration=1, track=2)])
    for fps, start, drop in ((30000 / 1001, 107892, True), (30000 / 1001, 108000, False), (25, 90000, None), (24000 / 1001, 0, None), (50, 0, None), (60000 / 1001, 0, False)):
        yield f'rate {fps:.3f}', dict(name='Rate', fps=fps, media=media[:1], clips=[dict(two[0], start=0)], startTimecode=start, **({} if drop is None else {'dropFrame': drop}))
    yield 'states', dict(name='States', fps=25, media=media, clips=[dict(two[0], track=2, enabled=False)], trackState={'video:2': {'locked': True, 'syncLocked': False, 'hidden': True}}, markers=[{'id': 'm', 'name': 'Mark', 'time': 1, 'note': 'n', 'duration': .5, 'color': 'red'}])
    yield 'camera', dict(name='Camera', fps=25, media=cam, clips=[dict(type='video', mediaId='camera', start=0, duration=2, track=1, **{'in': 0}), dict(type='video', mediaId='camera', start=2, duration=2, track=1, transition='dissolve', transitionDuration=.4, **{'in': 2})])
    yield 'split', dict(name='Split', fps=25, media=cam, clips=[
        dict(id='v1', type='video', mediaId='camera', start=0, duration=2, track=1, embeddedAudio=False, linkGroup='a', **{'in': 1}),
        dict(id='a1', type='audio', mediaId='camera', start=0, duration=3, track=-1, linkGroup='a', volume=50, fadeIn=.5, **{'in': 1}),
        dict(id='v2', type='video', mediaId='camera', start=2, duration=2, track=1, embeddedAudio=False, linkGroup='b', opacity=50, transform={'x': 10, 'y': 0, 'scale': 110, 'rotation': 5}, **{'in': 3}),
        dict(id='a2', type='audio', mediaId='camera', start=3, duration=1, track=-2, linkGroup='b', **{'in': 4})])


def _normal(p):
    """``p`` with the identifiers each side draws numbered in first-seen order: media item UIDs
    in media order, link groups in clip order. Which clips share a group, and which media share a
    UID, still has to match (one value for every group hid a wrong link)."""
    p = strip(p)
    uids, groups = {}, {}
    for m in p.get('media', []):
        if m.get('premiereItemUID'):
            m['premiereItemUID'] = uids.setdefault(m['premiereItemUID'], f'<uid{len(uids) + 1}>')
    for c in p.get('clips', []):
        if c.get('linkGroup'):
            c['linkGroup'] = groups.setdefault(c['linkGroup'], f'<group{len(groups) + 1}>')
    return p


def main():
    problems, opens, outcomes = [], 0, {}
    camera = _camera()
    for name, project in _new_projects(camera):
        try:
            r, r_err = save_project(copy.deepcopy(project)), None
        except Exception as error:
            r, r_err = None, error
        try:
            n, n_err = native('premiere-save', json.dumps(project).encode()), None
        except ValueError as error:
            n, n_err = None, str(error)
        if r_err or n_err:
            kind = 'new project: both refuse' if r_err and n_err else 'new project: DIFFERENT outcome'
            if kind.endswith('DIFFERENT outcome'):
                problems.append(f'new project {name}: reference {r_err!r}, native {n_err!r}')
        else:
            a, b = _normal(open_project(r)), _normal(open_project(n))
            diffs = same(json.loads(json.dumps(a)), json.loads(json.dumps(b)), '')
            kind = 'new project: same reopened project' if not diffs else 'new project: different'
            problems += [f'new project {name}{d}' for d in diffs[:6]]
        outcomes[kind] = outcomes.get(kind, 0) + 1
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
