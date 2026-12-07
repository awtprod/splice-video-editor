"""Resolve-save parity of splice-nleprojects with the reference, row for row.

    python3 tests/nle_resolve_write_parity.py native/target/release/splice-nleprojects

Each scenario edits the synthetic seed library of ``tests/resolve_fixtures.py`` (made fresh per
side), saves it with the reference (``resolve.save.run``) and with the binary, and compares:
the report (every line's status, text, count and places, the opt-ins needed, the operations, the
notes, the self-check), and every row of every table of the two written ``Project.db`` files,
with the random ids each side draws (uuids, in text and inside blobs) masked. New media are
stamped with the same time on both sides. Any difference fails the run.
"""
import copy
import json
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / 'tests'))
import resolve_fixtures as F  # noqa: E402
from resolve import importer, save, source  # noqa: E402

EXE = sys.argv[1]
PIC, SND = 'E:\\Show\\pic.mov', 'E:\\Show\\snd.wav'
NOW = 1_780_000_000
UUID = re.compile(r'[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}')
UUID_B = re.compile(rb'[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}')
_HEX, _DASH = rb'\x00[0-9a-f]', rb'\x00-'
UUID_16 = re.compile(_HEX * 8 + _DASH + _HEX * 4 + _DASH + rb'\x004' + _HEX * 3 + _DASH + rb'\x00[89ab]' + _HEX * 3
                     + _DASH + _HEX * 12)


def mask(value):
    if isinstance(value, str):
        return UUID.sub('<id>', value)
    if isinstance(value, bytes):
        return UUID_16.sub(b'<id16>', UUID_B.sub(b'<id>', value))
    return value


def _relabel(value, label):
    """``value`` with every random id (text, bytes, UTF-16 bytes) replaced by ``label(id)``."""
    if isinstance(value, str):
        return UUID.sub(lambda m: label(m.group(0)), value)
    if isinstance(value, bytes):
        value = UUID_16.sub(lambda m: label(m.group(0).decode('utf-16-be', 'replace')).encode('utf-16-be'), value)
        return UUID_B.sub(lambda m: label(m.group(0).decode()).encode(), value)
    return value


# The most refinements one canonical numbering may take (individualising tied ids); past it the
# comparison fails rather than guess.
MAX_REFINEMENTS = 20_000


class CanonicalTooHard(RuntimeError):
    pass


def canonical(raw):
    """Every table's rows with the random ids numbered by their wiring (``<id1>``, ``<id2>``,
    ...; the same id in text, bytes and UTF-16 blobs gets the same number). Equal ids stay equal
    and different ids stay different, so a row pointing at the wrong id differs (a single
    ``<id>`` for every id hid that).

    The numbering does not depend on the order of the rows (SQL gives none). Ids are told apart
    by the masked content of the rows that hold them, then by those rows with the other ids they
    hold told apart the same way, round after round until nothing more separates (colour
    refinement, as Weisfeiler-Leman). Refinement cannot break a symmetry (a cycle of references
    looks the same from each of its ids), so where ids are still tied, each id of the first tied
    class is set apart in turn and the rest refined again, down to no ties; of all the numberings
    reached, the one giving the smallest tables (as text) is the answer, whatever order the rows
    came in. That search is capped (``MAX_REFINEMENTS``): past it the comparison fails loudly."""
    rows = [(name, row) for name in sorted(raw) for row in raw[name]]
    holders = {}
    for i, (_, row) in enumerate(rows):
        for v in row:
            _relabel(v, lambda text, i=i: holders.setdefault(text, set()).add(i) or text)
    work = [0]

    def seen(colour, i, me=None):
        name, row = rows[i]
        return repr((name, tuple(_relabel(v, lambda t: '<self>' if t == me else f'<{colour[t]}>') for v in row)))

    def refine(colour):
        while True:
            work[0] += 1
            if work[0] > MAX_REFINEMENTS:
                raise CanonicalTooHard(f'canonical numbering needed more than {MAX_REFINEMENTS} refinements '
                                       f'({len(holders)} ids in {len(rows)} rows): too symmetric to compare this way')
            signature = {t: (colour[t], tuple(sorted(seen(colour, i, t) for i in holders[t]))) for t in holders}
            ranks = {s: str(n) for n, s in enumerate(sorted(set(signature.values())))}
            refined = {t: ranks[signature[t]] for t in holders}
            if len(set(refined.values())) == len(set(colour.values())):
                return refined
            colour = refined

    def tables_for(colour):
        # Rows in an order fixed by their content (ids as their colours), then ids numbered as met.
        numbers = {}

        def number(text):
            return numbers.setdefault(text, f'<id{len(numbers) + 1}>')

        out = {name: [] for name in sorted(raw)}
        for i in sorted(range(len(rows)), key=lambda i: (rows[i][0], seen(colour, i))):
            name, row = rows[i]
            out[name].append(tuple(_relabel(v, number) for v in row))
        for name in out:
            out[name].sort(key=repr)
        return out

    def search(colour):
        classes = {}
        for t, c in colour.items():
            classes.setdefault(c, []).append(t)
        tied = sorted(c for c, members in classes.items() if len(members) > 1)
        if not tied:
            out = tables_for(colour)
            return repr(out), out
        best = None
        for t in classes[tied[0]]:
            # Set apart: the same new colour whichever member it is, so the result depends only
            # on the wiring.
            apart = dict(colour)
            apart[t] = colour[t] + '*'
            found = search(refine(apart))
            if best is None or found[0] < best[0]:
                best = found
        return best

    return search(refine(dict.fromkeys(holders, '')))[1]


def tables(db):
    conn = sqlite3.connect(f'file:{db}?mode=ro&immutable=1', uri=True)
    try:
        raw = {}
        for (name,) in conn.execute("SELECT name FROM sqlite_master WHERE type='table'"):
            raw[name] = conn.execute(f'SELECT * FROM "{name}"').fetchall()
        return canonical(raw)
    finally:
        conn.close()


class Side:
    def __init__(self, base, media, with_grade):
        self.dir = Path(tempfile.mkdtemp(prefix='splice-rw-parity-', dir=base))
        self.library = self.dir / 'library'
        self.pic, self.snd = media
        self.shared = Path(base) / 'shared'
        self.db, self.ids = F.seed_library(self.library, (PIC, str(self.pic)), (SND, str(self.snd)), with_grade=with_grade)
        self.kept = self.dir / 'kept.db'
        shutil.copyfile(self.db, self.kept)
        self.drp = None

    def opened(self):
        model = importer.read(source.load_library(self.db, self.dir))
        project = importer.to_splice(model, 0, None, {'format': 'library', 'path': str(self.db)})
        for m in project['media']:
            local = {PIC: self.pic, SND: self.snd}.get(m.get('path'))
            if local:
                m.update(src='file:' + str(local), offline=False)
        return project

    def payload(self, project, name, **extra):
        out = {'library': str(self.library), 'name': name, 'timelines': [project],
               'seed': {'kind': 'library', 'sha256': project['resolveSource']['sha256'],
                        'path': project['resolveSource']['path']},
               'pathMap': [{'from': str(self.dir), 'to': 'E:\\Show'}, {'from': str(self.shared), 'to': 'E:\\Show'}],
               'confirm': True}
        out.update(extra)
        return out


def reference(side, payload):
    from resolve import drp_seed
    with mock.patch('resolve.writer.time.time', return_value=NOW):
        return save.run(payload, originals=lambda kind, sha: side.kept if kind == 'library' else side.drp,
                        scratch=side.dir, resolve_media=lambda src: src[5:], drp_seed=drp_seed.make_seed)


def native(side, payload):
    media = {m['src']: m['src'][5:] for t in payload['timelines'] for m in t.get('media') or []
             if isinstance(m.get('src'), str) and m['src'].startswith('file:')}
    request = {'payload': payload, 'originals': {'library': str(side.kept), 'drp': side.drp and str(side.drp)},
               'scratch': str(side.dir), 'media': media, 'drpSeed': True, 'now': NOW}
    run = subprocess.run([EXE, 'resolve-save'], input=json.dumps(request).encode(), capture_output=True, timeout=600)
    if run.returncode:
        error = json.loads(run.stderr.decode().strip().splitlines()[-1])
        return {'error': {k: v for k, v in error.items() if v is not None}}
    return json.loads(run.stdout)


def outcome(result):
    if 'error' in result:
        return result
    keep = {k: result.get(k) for k in ('ok', 'needs', 'operations', 'selfCheck', 'written', 'seed')}
    keep['notes'] = [mask(n) for n in result.get('notes') or []]
    keep['lines'] = [{k: (mask(v) if isinstance(v, str) else [mask(x) for x in v] if isinstance(v, list) else v)
                      for k, v in line.items()} for line in result.get('lines') or []]
    return keep


# --------------------------------------------------------------------------- scenarios

def untouched(project, side):
    return {}


def edited(project, side):
    fps = project['fps']
    frame = 1 / fps
    v = [c for c in project['clips'] if c['type'] == 'video']
    a = [c for c in project['clips'] if c['type'] == 'audio']
    for clip in (v[0], a[0]):
        clip['start'] += 2 * frame
        clip['in'] += 2 * frame
        clip['duration'] -= 2 * frame
    for x, y in ((v[1], v[2]), (a[1], a[2])):
        y['start'], x['start'] = x['start'], x['start'] + y['duration']
    a[1]['transition'] = 'none'
    v[2]['enabled'] = False
    project['trackState'] = {'video:2': {'hidden': True}, 'audio:-1': {'locked': True}}
    end = max(c['start'] + c['duration'] for c in project['clips'])
    pic = next(m['id'] for m in project['media'] if m.get('path') == PIC)
    snd = next(m['id'] for m in project['media'] if m.get('path') == SND)
    project['clips'] += [
        {'id': 'p4', 'type': 'video', 'track': 1, 'start': end, 'duration': 6 * frame, 'in': 4 * frame,
         'mediaId': pic, 'speed': 1, 'linkGroup': 'g4'},
        {'id': 's4', 'type': 'audio', 'track': -1, 'start': end, 'duration': 6 * frame, 'in': 4 * frame,
         'mediaId': snd, 'speed': 1, 'linkGroup': 'g4', 'transition': 'dissolve',
         'transitionDuration': 4 * frame, 'transitionBefore': 2 * frame, 'transitionMatchName': 'Constant Power'}]
    new = side.shared / 'new.wav'
    project['media'].append({'id': 'mnew', 'name': 'new.wav', 'src': 'file:' + str(new), 'type': 'audio'})
    project['clips'].append({'id': 'n1', 'type': 'audio', 'track': -2, 'start': 0.0, 'duration': 15 * frame,
                             'in': 0, 'mediaId': 'mnew', 'speed': 1, 'volume': 50})
    return {'allow': {'unproven': True}}


def effects(project, side):
    v = [c for c in project['clips'] if c['type'] == 'video']
    a = [c for c in project['clips'] if c['type'] == 'audio']
    a[0]['volume'] = 200
    a[2]['volume'] = 0
    v[0]['transform'] = {'x': 10.0, 'y': 0, 'scale': 100, 'rotation': 0}
    v[1]['transform'] = {'x': 0, 'y': 10, 'scale': 120, 'rotation': 0}
    v[1]['keyframes'] = {'opacity': [[0, 100], [1, 0]]}
    v[2]['color'] = {'exposure': 0.5}
    v[2]['fadeIn'] = 0.5
    project['clips'].append({'id': 't1', 'type': 'title', 'track': 1, 'start': 2.0, 'duration': 1.0, 'title': 'Hello'})
    project['clips'].append({'id': 'v3', 'type': 'video', 'track': 3, 'start': 0.0, 'duration': 10 / project['fps'],
                             'in': 0, 'mediaId': v[0]['mediaId'], 'speed': 1})
    project['clips'].append({'id': 'sp', 'type': 'video', 'track': 2, 'start': 0.0, 'duration': 10 / project['fps'],
                             'in': 0, 'mediaId': v[0]['mediaId'], 'speed': 2})
    project['markers'] = [{'time': 1.0, 'name': 'Here'}]
    project['trackNames'] = {'video:1': 'Pictures'}
    project['name'] = 'Renamed cut'
    project['startTimecode'] = 108000 + 30
    return {}


def unproven_off(project, side):
    effects(project, side)
    project['trackState'] = {'video:1': {'locked': True}}
    return {}


def crossfade(project, side):
    fps = project['fps']
    carrier = next(c for c in project['clips'] if c.get('resolveTransitionId'))
    carrier.update(transitionDuration=12 / fps, transitionBefore=6 / fps)
    return {}


def crossfade_kind(project, side):
    carrier = next(c for c in project['clips'] if c.get('resolveTransitionId'))
    carrier['transitionMatchName'] = 'Constant Gain' if carrier['transitionMatchName'] == 'Constant Power' \
        else 'Constant Power'
    return {}


def crossfade_out_of_evidence(project, side):
    fps = project['fps']
    carrier = next(c for c in project['clips'] if c.get('resolveTransitionId'))
    carrier.update(transitionDuration=18 / fps, transitionBefore=9 / fps)
    return {}


def deleted(project, side):
    project['clips'] = [c for c in project['clips'] if c['resolveItemId'] not in
                        (side.ids['pictures'][0], side.ids['sounds'][2])]
    return {}


def check_only(project, side):
    effects(project, side)
    return {'confirm': False}


def template(project, side):
    fps = project['fps']
    for key in ('resolveSource', 'resolveTimelineIds', 'resolveTimelines'):
        project.pop(key, None)
    new = side.shared / 'take.wav'
    keep = next(dict(m) for m in project['media'] if m.get('path') == SND)
    project['media'] = [{'id': 'm9', 'name': 'take.wav', 'src': 'file:' + str(new), 'type': 'audio'}, keep]
    project['clips'] = [{'id': 'a', 'type': 'audio', 'track': -1, 'start': 0.0, 'duration': 30 / fps, 'in': 0,
                         'mediaId': 'm9', 'speed': 1}]
    project['resolveSource'] = {'sha256': '0' * 64, 'path': ''}
    return {'seed': {'kind': 'template', 'path': str(side.db)}}


def from_drp(project, side, unproven=True):
    """The seed project as a .drp (the reader's own layout of its rows): saved as a new library
    project whose seed the .drp is converted into, the library's project the schema donor."""
    import hashlib
    side.drp = side.dir / 'seed.drp'
    F.drp_from_db(side.db, side.drp)
    sha = hashlib.sha256(side.drp.read_bytes()).hexdigest()
    a = [c for c in project['clips'] if c['type'] == 'audio']
    a[0]['volume'] = 200
    project['resolveSource'] = dict(project['resolveSource'], sha256=sha)
    out = {'seed': {'kind': 'drp', 'sha256': sha}}
    if unproven:
        out['allow'] = {'unproven': True}
    return out


def from_drp_refused(project, side):
    return from_drp(project, side, unproven=False)


SCENARIOS = [('untouched', untouched, False), ('edited', edited, False), ('effects', effects, False),
             ('unproven off', unproven_off, False), ('crossfade length', crossfade, False),
             ('crossfade kind', crossfade_kind, False), ('crossfade out of evidence', crossfade_out_of_evidence, False),
             ('deleted, graded kept', deleted, True), ('check only', check_only, False),
             ('template', template, False), ('drp seed', from_drp, False),
             ('drp seed without the opt-in', from_drp_refused, False)]


def main():
    base = Path(tempfile.mkdtemp(prefix='splice-rw-parity-'))
    problems = []
    try:
        media = F.make_media(base)
        (base / 'shared').mkdir()
        for name in ('new.wav', 'take.wav'):
            shutil.copyfile(media[1], base / 'shared' / name)
        for label, scenario, graded in SCENARIOS:
            results = []
            for run in (reference, native):
                side = Side(base, media, graded)
                project = side.opened()
                extra = scenario(project, side)
                payload = side.payload(copy.deepcopy(project), 'Parity', **extra)
                if extra.get('seed', {}).get('kind') in ('template', 'drp'):
                    payload['seed'] = extra['seed']
                try:
                    result = run(side, payload)
                except Exception as error:  # noqa: BLE001 - a refusal is part of the outcome
                    result = {'error': {'class': type(error).__name__, 'message': str(error)}}
                db = (result.get('project') or {}).get('path')
                results.append((outcome(result), tables(db) if db else None))
            (ref, ref_db), (nat, nat_db) = results
            diffs = []
            if ref != nat:
                for key in sorted(set(ref) | set(nat)):
                    if ref.get(key) == nat.get(key):
                        continue
                    if key == 'lines' and isinstance(ref.get(key), list) and isinstance(nat.get(key), list):
                        for n, (x, y) in enumerate(zip(ref[key], nat[key])):
                            if x != y:
                                diffs.append(f'report line {n}: reference {json.dumps(x)[:700]}\n    native {json.dumps(y)[:700]}')
                                break
                        if len(ref[key]) != len(nat[key]):
                            diffs.append(f'report: {len(ref[key])} lines vs {len(nat[key])}')
                    else:
                        diffs.append(f'report {key}: reference {json.dumps(ref.get(key))[:700]} native {json.dumps(nat.get(key))[:700]}')
            if ref_db != nat_db:
                for table in sorted(set(ref_db or {}) | set(nat_db or {})):
                    a, b = (ref_db or {}).get(table), (nat_db or {}).get(table)
                    if a != b:
                        only_a = [r for r in a or [] if r not in (b or [])][:2]
                        only_b = [r for r in b or [] if r not in (a or [])][:2]
                        diffs.append(f'table {table}: reference-only {repr(only_a)[:600]} native-only {repr(only_b)[:600]}')
            status = 'same' if not diffs else 'DIFFERENT'
            print(f'{label}: {status}' + ('' if ref_db is None else f' ({sum(len(r) for r in ref_db.values())} rows)'))
            for d in diffs:
                print('   ', d)
            problems += diffs
    finally:
        shutil.rmtree(base, ignore_errors=True)
    print(f'{len(SCENARIOS)} scenarios, {len(problems)} differences')
    return 1 if problems else 0


if __name__ == '__main__':
    sys.exit(main())
