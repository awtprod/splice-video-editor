"""Differential check of the native interchange port against the reference package.

Runs the same exports (writer text and loss reports, per format) and the same imports (the
synthetic fixture's exported files and seeded fuzz mutants of them, see ``interchange_fuzz``)
through ``interchange/`` and through ``splice-interchange call``, and lists every difference:
a project that differs, a file that differs, or an error with another message.

    python3 tests/interchange_native_diff.py native/target/release/splice-interchange [mutants] [seed]

Exit status 1 when anything differs. ``--formats fcpxml,edl`` limits the formats checked.

Clip markers are a recorded divergence (docs/native/architecture.md): the reference puts one on a
neighbouring frame, or leaves it out, where its clip is reversed, ramped or not at the sequence's
rate and speed, or the clip starts between two frames. An export that differs is exported again by
both without the markers of such clips, those of the others staying; only when those files and
reports are equal is it counted as recorded, not as a difference. Where the native markers belong is
tested in native/splice-interchange/tests/clip_markers.rs. The comment by which the native FCP 7 XML
says how it counts them is expected at its place in files with clip markers, and nowhere else.

An EDL that declares ``FCM: DROP FRAME`` and is read at a rate without drop frames is another
recorded divergence: the reference starts its sequence at the hour less the frames a drop-frame
count would skip (every clip 3.6 s late at 25 fps), the native import counts plainly. Such an import
that differs is read again by the reference as ``NON-DROP FRAME``; only when that is what the native
import gave is it counted as recorded.
"""
import json
import math
import os
import random
import re
import subprocess
import sys
import tempfile
import warnings
from fractions import Fraction
from pathlib import Path
from xml.etree import ElementTree

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / 'tests'))

import interchange_fuzz  # noqa: E402
from interchange_fixtures import alpine_project, make_media, synthetic_project  # noqa: E402

CLIENT_ERRORS = (ValueError, KeyError, TypeError)
WRITTEN = '2026-01-01 00:00'


def native_batch(exe, requests):
    from premiere import MEDIA_ROOT
    run = subprocess.run([exe, 'call', '--media-root', str(MEDIA_ROOT), '--app-root', str(ROOT)],
                         input=json.dumps({'op': 'batch', 'requests': requests, 'written': WRITTEN}),
                         capture_output=True, text=True, encoding='utf-8', timeout=3600)
    if run.returncode:
        raise SystemExit(f'native failed: {run.stderr[-2000:]}')
    return json.loads(run.stdout)['ok']


def reference(fn):
    try:
        return {'ok': json.loads(json.dumps(fn()))}
    except CLIENT_ERRORS as error:
        return {'error': str(error), 'type': type(error).__name__}
    except RecursionError as error:
        return {'error': f'RecursionError {error}', 'type': 'RecursionError'}


XML_REFUSAL = 'The timeline file is not well-formed XML:'


DECLARED_VERSION = re.compile(r'<\?xml[ \t\r\n]+version[ \t\r\n]*=[ \t\r\n]*(["\'])(.*?)\1')


def loose_version(text):
    """An XML declaration whose version is not ``1.`` and digits: expat builds differ on it."""
    found = DECLARED_VERSION.match(text or '')
    return bool(found) and not re.fullmatch(r'1\.[0-9]+', found.group(2))


#: The native FCP 7 import reads a title's movement, which the reference drops without a word, and so
#: says when it cannot be read (a recorded divergence).
TITLE_MOVES = re.compile(r'Title ".*": its movement and opacity could not be read ', re.S)
REEL_SUFFIX = re.compile(r'^(\* REEL \S+ = .*?) \(reel [^\n]*\)$', re.M)


def intended(nat):
    """The native answer with its intended additions taken out (recorded divergences): an EDL
    mapping comment that also names a shortened reel, and the report line saying so."""
    def strip(value):
        if isinstance(value, str):
            value = REEL_SUFFIX.sub(r'\1', value)
            return '\n'.join(line for line in value.split('\n') if not re.search(r'^(  - )?Source .*: its reel .* is written as ', line))
        if isinstance(value, list):
            return [strip(v) for v in value if not (isinstance(v, str) and (re.match(r'Source .*: its reel .* is written as ', v)
                                                                            or TITLE_MOVES.match(v)))]
        if isinstance(value, dict):
            out = {k: strip(v) for k, v in value.items()}
            if isinstance(value.get('compatibilityWarnings'), list):
                # A title farther off the frame than a clip can be: the reference holds it at the
                # frame's edge without a word (a recorded divergence).
                for clip in out['clips']:
                    far = [f'{clip.get("name") or clip.get("title")}: {side} position % ' for side in ('horizontal', 'vertical')]
                    kept = [w for w in out['compatibilityWarnings'] if not w.startswith(tuple(far))]
                    if clip.get('type') == 'title' and 'transform' in clip and kept != out['compatibilityWarnings']:
                        out['compatibilityWarnings'] = kept
                        del clip['transform']
            if isinstance(value.get('report'), str) and isinstance(value.get('issues'), int):
                out['issues'] -= len(re.findall(r'^  - Source .*: its reel .* is written as ', value['report'], re.M))
            return out
        return value
    return strip(nat)


def same(ref, nat, text=None):
    """Equal results. Both refusing a document as not well-formed XML counts as equal: the
    native parser words those details differently from expat (a recorded divergence)."""
    if 'ok' in ref and 'ok' in nat:
        return ref['ok'] == intended(nat['ok'])
    # a declared version outside 1.x: refused as the XML specification says (and as the strict
    # expat builds do); a looser expat reads on (recorded divergence)
    if nat.get('error', '').startswith(XML_REFUSAL + ' XML declaration') and loose_version(text):
        return True
    if 'error' in ref and 'error' in nat:
        if ref['error'].startswith(XML_REFUSAL) and nat['error'].startswith(XML_REFUSAL):
            return True
        # JSON nested past Python's C stack: the reference's refusal names the stack it used; the
        # native parser has no recursion and refuses for the file's next fault (recorded divergence)
        if 'Stack overflow (used' in ref['error'] or 'maximum recursion depth' in ref['error']:
            return True
        # encoding="idna": the reference fails inside Python's codec machinery (a UnicodeError
        # about error handlers); the native port refuses the encoding by name (recorded divergence)
        if ref['error'] == 'Unsupported error handling: replace' and nat['error'].startswith(
                'The timeline file declares a character encoding'):
            return True
        return ref['error'] == nat['error']
    return False


def drop_frame_at_plain_rate(request):
    """An EDL import with ``FCM: DROP FRAME`` at a rate that has no drop-frame counting."""
    from interchange.timecode import DROP_FRAME_RATES, sequence_rate
    if request['op'] != 'import' or not request['filename'].endswith('.edl'):
        return False
    first = re.search(r'^FCM:.*$', request['text'], re.M | re.I)
    if not first or 'NON' in first.group(0).upper() or 'DROP' not in first.group(0).upper():
        return False
    try:
        return sequence_rate(request['options'].get('fps', 25)) not in DROP_FRAME_RATES
    except (ValueError, TypeError, ArithmeticError, ZeroDivisionError):
        return False


def plainly_counted(request):
    """What the reference reads from an EDL whose ``FCM`` lines say non-drop."""
    from interchange import api
    text = re.sub(r'^FCM:.*$', 'FCM: NON-DROP FRAME', request['text'], flags=re.M | re.I)
    return reference(lambda: api.import_timeline(request['filename'], text, request['options']))


def first_difference(a, b, path='$'):
    if type(a) is not type(b) and not (isinstance(a, (int, float)) and isinstance(b, (int, float))):
        return f'{path}: {type(a).__name__} {str(a)[:200]!r} != {type(b).__name__} {str(b)[:200]!r}'
    if isinstance(a, dict):
        for key in list(dict.fromkeys([*a, *b])):
            if key not in a or key not in b:
                return f'{path}.{key}: only in {"reference" if key in a else "native"}: {str(a.get(key, b.get(key)))[:200]!r}'
            found = first_difference(a[key], b[key], f'{path}.{key}')
            if found:
                return found
        if list(a) != list(b):
            return f'{path}: key order {list(a)} != {list(b)}'
        return None
    if isinstance(a, list):
        for index, (x, y) in enumerate(zip(a, b)):
            found = first_difference(x, y, f'{path}[{index}]')
            if found:
                return found
        if len(a) != len(b):
            return f'{path}: length {len(a)} != {len(b)}'
        return None
    if isinstance(a, str) and a != b:
        lines_a, lines_b = a.splitlines(), b.splitlines()
        for number, (x, y) in enumerate(zip(lines_a, lines_b), 1):
            if x != y:
                return f'{path} line {number}:\n    ref {x[:300]!r}\n    nat {y[:300]!r}'
        return f'{path}: {len(lines_a)} lines != {len(lines_b)} lines'
    if a != b:
        return f'{path}: {a!r} != {b!r}'
    return None


def report_of(cut):
    return {'general': cut.report.general, 'by_format': cut.report.by_format}


def export_cases(media_dir):
    real = make_media(media_dir)
    fake = {name: Path('/fuzz/card') / f'{name}.mov' for name in real}
    synthetic, offline = synthetic_project(real), synthetic_project(fake)
    zero = {'unknownTimecode': 'zero'}
    ranged = dict(zero, range={'start': 1.5, 'end': 9.25})
    mapped = dict(zero, pathMap=[{'from': str(media_dir), 'to': 'X:\\cards'}, {'from': '/fuzz', 'to': '/Volumes/card'}])
    cases = [('synthetic', synthetic, {}), ('synthetic-range', synthetic, {'range': {'start': 2, 'end': 8.5}}),
             ('synthetic-df', dict(synthetic, fps=29.97), {'startTimecode': '00:59:00;02', 'dropFrame': True}),
             ('offline', offline, zero), ('offline-range', offline, ranged), ('offline-mapped', offline, mapped),
             ('alpine', alpine_project(ROOT), {}), ('alpine-25-start', alpine_project(ROOT), {'startTimecode': 90000})]
    rich = json.loads(json.dumps(offline))
    rich['media'] += [
        {'id': 'sub', 'name': 'Subclip of A', 'type': 'video', 'parentMediaId': 'camera_a', 'subclipIn': 1.5, 'duration': 4,
         'inputLut': {'title': 'Subclip LUT'}},
        {'id': 'subsub', 'name': '', 'type': 'video', 'parentMediaId': 'sub', 'subclipIn': 0.25, 'duration': 2},
        {'id': 'loop', 'name': 'loop', 'type': 'video', 'parentMediaId': 'loop2'}, {'id': 'loop2', 'type': 'video', 'parentMediaId': 'loop'},
        {'id': 'nest', 'name': 'Nested', 'type': 'video', 'nestedSequence': 'seq2', 'duration': 5},
        {'id': 'mc', 'name': 'Multicam', 'type': 'video', 'multicam': {'angles': []}, 'duration': 5},
        {'id': 'gen', 'name': 'Bars', 'type': 'video', 'nativeGenerator': {'kind': 'bars'}, 'duration': 5},
        {'id': 'adj', 'name': 'Adjust', 'type': 'video', 'nativeGenerator': {}, 'adjustment': True, 'duration': 5},
        {'id': 'raw', 'name': 'A001.R3D', 'type': 'video', 'raw': True, 'rawEstimated': ['timecode', 'iso', 'kelvin'],
         'rawCapabilities': {'settings': ['iso', 'kelvin'], 'tool': 'REDline', 'colorSpaces': ['REDWideGamutRGB']},
         'rawMetadata': {'isSequence': True, 'missingFrames': 3}, 'sourcePath': '/fuzz/card/A001.R3D', 'timecode': '01:00:00:00',
         'rate': '24000/1001', 'audioStreams': 0, 'width': 4096, 'height': 2160, 'duration': 8, 'inputLut': {'title': 'Log to 709'},
         'colorMatrix': 'bt601', 'scene': '12', 'take': '3'},
        {'id': 'multi', 'name': 'Multi.mxf', 'type': 'video', 'sourcePath': '/fuzz/card/multi.mxf', 'timecode': '10:00:00:00',
         'rate': 25, 'audioStreamDetails': [{'index': 0, 'channels': 1, 'layout': 'mono', 'codec': 'pcm'},
                                            {'index': 1, 'channels': 1, 'layout': 'mono', 'codec': 'pcm'}],
         'width': 1920, 'height': 1080, 'duration': 10, 'reel': 'A&B <reel>'},
        {'id': 'still', 'name': 'card.png', 'type': 'video', 'sourcePath': '/fuzz/card/card.png', 'still': True, 'duration': 5}]
    rich['clips'] += [
        {'id': 's1', 'mediaId': 'sub', 'type': 'video', 'track': 5, 'start': 0.5, 'duration': 1.25, 'in': 0.1,
         'markers': [{'name': 'sub marker', 'time': 1.7, 'color': 'cyan', 'duration': 0.2, 'note': 'n'}]},
        {'id': 's2', 'mediaId': 'subsub', 'type': 'video', 'track': 5, 'start': 2, 'duration': 1, 'in': 0},
        {'id': 's3', 'mediaId': 'loop', 'type': 'video', 'track': 5, 'start': 3.5, 'duration': 1, 'in': 0},
        {'id': 'n1', 'mediaId': 'nest', 'type': 'video', 'track': 6, 'start': 0, 'duration': 1, 'in': 0},
        {'id': 'n2', 'mediaId': 'mc', 'type': 'video', 'track': 6, 'start': 1, 'duration': 1, 'in': 0},
        {'id': 'n3', 'mediaId': 'gen', 'type': 'video', 'track': 6, 'start': 2, 'duration': 1, 'in': 0},
        {'id': 'n4', 'mediaId': 'adj', 'type': 'video', 'track': 6, 'start': 3, 'duration': 1, 'in': 0},
        {'id': 'r1', 'mediaId': 'raw', 'type': 'video', 'track': 7, 'start': 0, 'duration': 2, 'in': 0.3333,
         'rawSettings': {'decodeUsing': 'clip', 'iso': 1600, 'exposure': 0.5, 'kelvin': 4300.4, 'tint': -2, 'colorSpace': 'P3',
                         'gamma': 'Log3G10', 'highlightRecovery': True},
         'color': {'brightness': 110, 'lut': {'title': 'x'}, 'grade': {'lift': [0, 0, 0, .1], 'curves': {'r': [[0, 0]]},
                                                                        'hueSat': [[0, 1]], 'pivot': .4, 'bypass': True}},
         'keyframes': {'exposure': [{'time': 0, 'value': 1}], 'speed': [{'time': 0, 'value': 1}], 'crop': [],
                       'x': [{'time': 0, 'value': 5, 'interp': 'bezier'}, {'time': 1, 'value': -5}]},
         'effects': {'crop': {'left': 2}, 'masks': [{}], 'key': {}, 'blend': 'screen', 'stabilize': {'smoothing': 1}, 'bypass': True},
         'transitionClock': {'rate': 1}, 'fadeClock': {'rate': 1}, 'pan': 30, 'audioFx': {'eq': {'bands': [1]}, 'comp': {}},
         'channelMap': 'left', 'audioTransition': 'cut', 'nativeTimeRemap': True, 'nativeVolumeOutsideTrim': True,
         'transition': 'native', 'transitionMatchName': 'AE.ADBE Push', 'speed': 0.333333},
        {'id': 'r2', 'mediaId': 'multi', 'type': 'video', 'track': 7, 'start': 2, 'duration': 2, 'in': 0.02, 'audioStream': 1,
         'transition': 'wipe', 'transitionDuration': 0.5, 'transitionBefore': 0.25, 'speed': 40, 'enabled': False,
         'keyframes': {'volume': [{'time': 0, 'value': 100, 'ease': True}, {'time': 1, 'value': 50}],
                       'scale': [{'time': 0.5, 'value': 120}, {'time': 0, 'value': 90}], 'rotation': [{'time': 1, 'value': 45}],
                       'y': [{'time': 0.2, 'value': 3}], 'opacity': [{'time': 0, 'value': 150}]},
         'transform': {'x': 120, 'y': '3', 'scale': 'big', 'rotation': -200}, 'opacity': 40},
        {'id': 'r3', 'mediaId': 'still', 'type': 'video', 'track': 7, 'start': 4, 'duration': 3, 'in': 2, 'transition': 'fade',
         'transitionDuration': 0, 'transitionMatchName': 'Constant Power'},
        {'id': 'r4', 'mediaId': 'multi', 'type': 'audio', 'track': -5, 'start': 1, 'duration': 3, 'in': 1, 'transition': 'fade',
         'transitionDuration': 0.3, 'transitionMatchName': 'Constant Power', 'fadeIn': 0.5, 'fadeOut': 0.25, 'volume': 0},
        {'id': 't2', 'mediaId': None, 'type': 'title', 'track': 8, 'start': 1, 'duration': 2, 'in': 0, 'transition': 'dissolve',
         'title': 'Two\nlines & <tags>', 'titleStyle': {'x': 20, 'y': 90, 'fontSize': 12, 'color': '#ff8000', 'align': 'left',
                                                    'fontFamily': 'Avenir'}, 'opacity': 80, 'keyframes': {'opacity': [{'time': 0, 'value': 10}]}},
        {'id': 't3', 'mediaId': None, 'type': 'title', 'track': 8, 'start': 3.5, 'duration': 1, 'in': 0, 'title': '',
         'titleStyle': {'color': 'red'}},
        {'id': 'bad', 'mediaId': 'missing', 'type': 'video', 'track': 9, 'start': 0, 'duration': 1},
        {'id': 'none', 'mediaId': 'camera_a', 'type': 'shape', 'track': 9, 'start': 1, 'duration': 1},
        {'id': 'zero', 'mediaId': 'camera_a', 'type': 'video', 'track': 9, 'start': 1, 'duration': 0},
        {'id': 'over', 'mediaId': 'camera_b', 'type': 'video', 'track': 1, 'start': 0.5, 'duration': 1, 'in': 0}]
    rich['trackMix'] = {'-1': {'gain': 80, 'pan': 10, 'fx': {'gate': {}}, 'keyframes': {'volume': [1], 'pan': [1]}, 'stem': 'DX',
                               'route': 'center', 'channels': 'mono'}, '-2': {'gain': 100}}
    rich['masterFx'] = {'eq': {'bands': [1], 'enabled': True}, 'comp': {'enabled': False}, 'denoise': {}}
    rich['captions'] = [{'text': 'Hello there, this caption is long enough to be cut at forty', 'start': 2}]
    rich['markers'] += [{'id': 'far', 'name': 'past the end', 'time': 999}, {'id': 'c', 'name': 'coloured', 'time': 1.0,
                                                                            'color': 'purple', 'note': 'note\nline', 'duration': 0.5}]
    cases += [('rich', rich, zero), ('rich-range', rich, dict(zero, range={'start': 0.7, 'end': 3.9})),
              ('rich-df', dict(rich, fps=29.97, dropFrame=False), dict(zero, startTimecode=107892)),
              ('rich-50', dict(rich, fps='50', width=3840, height=2160), dict(zero, pathMap=[{'from': '/fuzz', 'to': '\\\\nas\\share'}])),
              ('rich-vertical', dict(rich, width=1080, height=1920, fps=60), zero)]
    rng = random.Random(7)
    for n in range(12):
        project = json.loads(json.dumps(offline))
        for clip in project['clips']:
            if rng.random() < .3:
                clip['speed'] = rng.choice([.25, .5, 1.5, 3, 20, 0.05])
            if rng.random() < .2:
                clip['reverse'] = True
            if rng.random() < .2:
                clip['markers'] = [{'id': f'm{n}', 'name': 'clip marker', 'time': rng.uniform(0, 8), 'duration': rng.choice([0, .5]),
                                    'color': rng.choice(['red', 'blue', 'nope'])}]
            if rng.random() < .2:
                clip['start'] = clip['start'] + rng.choice([0.001, 0.02, -0.01])
        project['markers'].append({'id': 'r', 'name': 'range marker', 'time': rng.uniform(0, 11), 'duration': 1.0, 'color': 'green',
                                   'note': 'a note'})
        cases.append((f'mutated-{n}', project, dict(zero, range={'start': rng.uniform(0, 3), 'end': rng.uniform(5, 11)})
                      if n % 3 == 0 else zero))
    # Clip markers on frames of a plain clip, which both put on the same one, beside a reversed clip's.
    marked = json.loads(json.dumps(offline))
    plain, reverse = [c for c in marked['clips'] if c['type'] == 'video'][:2]
    for clip in (plain, reverse):
        clip['markers'] = [{'id': f'{clip["id"]}{n}', 'name': f'on frame {n}', 'time': round(clip.get('in', 0) * marked['fps'] + n) / marked['fps']}
                           for n in (0, 1, 9)]
    reverse['reverse'] = True
    cases.append(('marked', marked, zero))
    return cases


COUNTED = '<!-- Splice: clip markers count from the in point of their clip -->\n'


def with_plain_clip_markers(project):
    """``project`` with the markers of those clips alone where the two must put them on the same
    frame: forward at 100 %, the In on a frame, the source at the sequence's rate."""
    from interchange.timecode import sequence_rate
    try:
        rate = sequence_rate(project['fps'])
    except (KeyError, TypeError, ValueError):
        return project
    media = {m.get('id'): m for m in project['media']}

    def whole(seconds):
        frames = Fraction(repr(seconds)) * rate if isinstance(seconds, (int, float)) and math.isfinite(seconds) else Fraction(1, 2)
        return abs(frames - round(frames)) < Fraction(1, 1000)

    def plain(clip):
        source = media.get(clip.get('mediaId')) or {}
        fps = source.get('fps')
        try:
            same = fps is None or sequence_rate(fps) == rate
        except (TypeError, ValueError):
            same = False
        return (same and not clip.get('reverse') and clip.get('speed', 1) == 1 and not source.get('subclipIn')
                and not (clip.get('keyframes') or {}).get('speed') and whole(clip.get('in', 0)) and whole(clip.get('start', 0)))

    def kept(clip):
        return clip if plain(clip) else {k: v for k, v in clip.items() if k != 'markers'}
    return dict(project, clips=[kept(clip) for clip in project['clips']])


def with_comment(text):
    """The reference's FCP 7 XML ``text`` with the comment the native one has: once, right after the
    head, in a file with clip markers. A comment missing there, or anywhere else, is a difference."""
    head = '<!DOCTYPE xmeml>\n'
    before, found, after = text.partition(head)
    if not found or not any(item.find('marker') is not None for item in ElementTree.fromstring(text).iter('clipitem')):
        return text
    return before + head + COUNTED + after


def export_differences(exe, cases, formats, modules):
    """(name, first difference) of each export the two write differently."""
    from interchange.cut import build_cut
    differences = []
    requests, refs, names = [], [], []
    for name, project, options in cases:
        for fmt in formats:
            def run(project=project, options=options, fmt=fmt):
                cut = build_cut(project, options)
                text = modules[fmt].write(cut, **({'audio': True} if fmt == 'edl' else {}))
                return {'text': [list(p) for p in text] if fmt == 'edl' else text, 'report': report_of(cut)}
            refs.append(reference(run))
            extra = {'audio': True} if fmt == 'edl' else {}
            requests.append({'op': 'write', 'format': fmt, 'project': project, 'options': options, **extra})
            names.append(f'export {name} {fmt}')
        from interchange import api

        def whole(project=project, options=options):
            result = api.export_timeline(project, dict(options, formats=formats))
            result['report'] = '\n'.join(line for line in result['report'].splitlines() if not line.startswith('Written '))
            return result
        refs.append(reference(whole))
        requests.append({'op': 'export', 'project': project, 'options': dict(options, formats=formats)})
        names.append(f'export {name} all')
    results = native_batch(exe, requests)
    for name, ref, nat, request in zip(names, refs, results, requests):
        if 'ok' in nat and request['op'] == 'write':
            nat = {'ok': {'text': nat['ok']['text'], 'report': {'general': nat['ok']['cut']['report']['general'],
                                                                 'by_format': dict(nat['ok']['cut']['report']['by_format'])}}}
        if 'ok' in nat and request['op'] == 'export':
            nat['ok'].pop('cut', None)
            nat['ok']['report'] = '\n'.join(l for l in nat['ok']['report'].splitlines() if not l.startswith('Written '))
            nat['ok'].pop('package', None)
            ref.get('ok', {}).pop('package', None)
        if 'ok' in ref and request.get('format') == 'xmeml':
            ref['ok']['text'] = with_comment(ref['ok']['text'])
        for file in ref.get('ok', {}).get('files', []):
            if file['name'].endswith('.xml'):
                file['content'] = with_comment(file['content'])
        if not same(ref, nat):
            differences.append((name, first_difference(ref, nat) or f'{ref.get("error")} != {nat.get("error")}'))
    return differences


def main():
    args = [a for a in sys.argv[1:] if not a.startswith('--')]
    exe = args[0]
    count = int(args[1]) if len(args) > 1 else 40
    seed = int(args[2]) if len(args) > 2 else 1
    formats = next((a.split('=', 1)[1].split(',') for a in sys.argv if a.startswith('--formats=')),
                   ['fcpxml', 'edl', 'otio', 'xmeml'])
    from interchange import edl, fcpxml, otio, xmeml
    modules = {'fcpxml': fcpxml, 'edl': edl, 'otio': otio, 'xmeml': xmeml}
    differences, recorded, recorded_edl = [], [], []
    checked = 0
    with tempfile.TemporaryDirectory() as scratch:
        cases = export_cases(Path(scratch) / 'media')
        # ---- exports: each writer's text and the cut report after it, then the whole export
        for name, difference in export_differences(exe, cases, formats, modules):
            unmarked = [(n, with_plain_clip_markers(p), o) for n, p, o in cases if name.startswith(f'export {n} ')]
            if not export_differences(exe, unmarked, formats, modules):
                recorded.append(name)
            else:
                differences.append((name, difference))
        checked += len(cases) * (len(formats) + 1)
        # ---- imports: the exported files and fuzz mutants of them
        seeds = interchange_fuzz.seeds_from_export()
        rng = random.Random(seed)
        requests, refs, names = [], [], []
        from interchange import api
        with warnings.catch_warnings():
            warnings.simplefilter('ignore', DeprecationWarning)
            for kind, text in seeds.items():
                if kind not in formats:
                    continue
                mutants = [text, *interchange_fuzz._regressions(text, kind), *interchange_fuzz.mutants(text, kind, count, rng)]
                for index, mutant in enumerate(mutants):
                    options = {'fps': rng.choice(['23.976', '25', '29.97', '1e-300', 'nan', '0', '60']),
                               'width': rng.choice([None, 1920, '1e308', 'nan', 16])} if kind == 'edl' else {}
                    filename = interchange_fuzz.FILENAMES[kind]
                    refs.append(reference(lambda: api.import_timeline(filename, mutant, options)))
                    requests.append({'op': 'import', 'filename': filename, 'text': mutant, 'options': options})
                    names.append(f'import {kind} #{index}')
        results = native_batch(exe, requests)
        for name, ref, nat, request in zip(names, refs, results, requests):
            checked += 1
            if not same(ref, nat, request["text"]):
                if drop_frame_at_plain_rate(request) and same(plainly_counted(request), nat, request["text"]):
                    recorded_edl.append(name)
                    continue
                differences.append((name, (first_difference(ref, nat) or f'{ref.get("error")!r}\n    != {nat.get("error")!r}')
                                    + f'\n    input {request["text"][:160]!r}'))
    for name, difference in differences:
        print(f'DIFF {name}: {difference}')
    if recorded:
        print(f'recorded divergence (clip markers) in {len(recorded)} exports: {", ".join(recorded)}')
    if recorded_edl:
        print(f'recorded divergence (FCM: DROP FRAME at a rate without drop frames) in {len(recorded_edl)} imports')
    print(f'{len(differences)} differences in {checked} comparisons')
    return 1 if differences else 0


if __name__ == '__main__':
    sys.exit(main())
