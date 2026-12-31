"""The implementation under test for the timeline interchange tests.

By default the interchange tests call the reference package (``interchange/``). With
``SPLICE_INTERCHANGE_RENDERER`` set to the path of the native ``splice-interchange`` binary
(``native/splice-interchange``), the same tests and the same expectations run against the Rust
port instead:

    SPLICE_INTERCHANGE_RENDERER=native/target/release/splice-interchange python3 -m unittest tests.test_interchange

The binary is driven through its JSON surface (``splice-interchange call``): an export returns
the reference's result dict, an import the reference-shaped project, a writer or reader call the
file text or project, and ``build_cut`` a cut list rebuilt here as plain objects with exact
``Fraction`` times. Errors come back typed, so ``InterchangeError``, ``xmlsafe.UnsafeXML`` and
``BudgetExceeded`` are raised as the tests expect.

Tests of the reference's internals that the binary cannot stand for (patching module globals,
mutating a cut list before writing it, the server's link-in-place registry) call
:func:`native_skip`, which skips them when the native port is under test.

``SPLICE_INTERCHANGE_TRACE`` (a file path): every call that reaches the binary appends the id of
the test that made it, so a run can count the tests that really ran Rust.
"""
from __future__ import annotations

import inspect
import json
import os
import subprocess
import unittest
from fractions import Fraction
from types import SimpleNamespace

ENV = 'SPLICE_INTERCHANGE_RENDERER'
TRACE = 'SPLICE_INTERCHANGE_TRACE'


def native():
    """The native binary when it is the implementation under test, else None."""
    return os.environ.get(ENV) or None


def native_skip(reason):
    """Skips a test of the reference's internals when the native port is under test."""
    if native():
        raise unittest.SkipTest(f'reference internals ({reason}); not applicable to {ENV}')


def _test_id():
    for frame in inspect.stack():
        candidate = frame.frame.f_locals.get('self')
        if isinstance(candidate, unittest.TestCase):
            return candidate.id()
    return '?'


def _roots():
    from premiere import MEDIA_ROOT, ROOT
    return ['--media-root', str(MEDIA_ROOT), '--app-root', str(ROOT)]


def call(request: dict):
    """One request to the binary; the ``ok`` value, or the reference's exception raised."""
    exe = native()
    if os.environ.get(TRACE):
        with open(os.environ[TRACE], 'a') as log:
            log.write(json.dumps({'test': _test_id(), 'op': request.get('op'), 'format': request.get('format')}) + '\n')
    # the binary answers in UTF-8 whatever the console's code page (Windows)
    run = subprocess.run([exe, 'call', *_roots()], input=json.dumps(request), capture_output=True, text=True,
                         encoding='utf-8', timeout=600)
    if run.returncode:
        raise RuntimeError(f'{exe} failed ({run.returncode}): {run.stderr.strip()}')
    return _unwrap(json.loads(run.stdout))


def _unwrap(response: dict):
    """A response's ``ok`` value, or its error raised as the reference's exception. An op the
    binary does not have yet is a RuntimeError, never a ValueError a test could take for a refusal."""
    if 'error' in response:
        message = response['error']
        if response.get('type') == 'UnsafeXML':
            from interchange.xmlsafe import UnsafeXML
            raise UnsafeXML(message)
        if response.get('type') == 'BudgetExceeded':
            from interchange.budget import BudgetExceeded
            raise BudgetExceeded(message)
        if message.startswith('unknown op'):
            raise RuntimeError(f'{native()}: {message}')
        from interchange.cut import InterchangeError
        raise InterchangeError(message)
    return response['ok']


def _data(data):
    """File bytes for a request: ASCII as a string (a 20 MB file stays small), else a byte list."""
    if isinstance(data, str):
        return data
    data = bytes(data)
    return data.decode('ascii') if data.isascii() else list(data)


# ---- the entry points ------------------------------------------------------------------------

def export_timeline(project, options=None):
    if not native():
        from interchange import api
        return api.export_timeline(project, options)
    result = call({'op': 'export', 'project': project, 'options': options})
    result.pop('cut', None)
    return result


def import_timeline(filename, text, options=None):
    if not native():
        from interchange import api
        return api.import_timeline(filename, text, options)
    return call({'op': 'import', 'filename': filename, 'text': text, 'options': options})


def _rational(text):
    return None if text is None else Fraction(text)


def _cut(data):
    """A cut list from the binary as plain objects: the attributes the tests read."""
    sources = []
    for s in data['sources']:
        sources.append(SimpleNamespace(**{**s, 'rate': _rational(s['rate']), 'tc_rate': _rational(s['tc_rate']),
                                          'start': Fraction(s['start']), 'duration': Fraction(s['duration']),
                                          'sar': _rational(s['sar'])}))

    def marker(m):
        return SimpleNamespace(**{**m, 'source': _rational(m['source'])})
    events = []
    for e in data['events']:
        event = SimpleNamespace(**e)
        event.source = sources[e['source']] if e['source'] is not None else None
        event.source_in, event.speed, event.rate = Fraction(e['source_in']), Fraction(e['speed']), Fraction(e['rate'])
        event.sound_in = _rational(e['sound_in'])
        event.transition = SimpleNamespace(**e['transition']) if e['transition'] else None
        event.keyframes = {key: [tuple(point) for point in points] for key, points in e['keyframes']}
        event.markers = [marker(m) for m in e['markers']]
        event.record_out = event.record_in + event.frames
        event.source_span = Fraction(event.frames) / event.rate * event.speed
        events.append(event)
    report = SimpleNamespace(general=data['report']['general'], by_format={k: v for k, v in data['report']['by_format']})
    cut = SimpleNamespace(**{**data, 'rate': Fraction(data['rate']), 'events': events, 'markers': [marker(m) for m in data['markers']],
                             'report': report, 'path_rules': [tuple(r) for r in data['path_rules']],
                             'sources': {s.id: s for s in sources}})
    return cut


def build_cut(project, options=None):
    if not native():
        from interchange.cut import build_cut as reference
        return reference(project, options)
    return _cut(call({'op': 'cut', 'project': project, 'options': options}))


def write(fmt, project, options=None, **extra):
    """``<fmt>.write(build_cut(project, options))``: the file text (a list of ``(suffix, text)``
    for EDL)."""
    if not native():
        from interchange import edl, fcpxml, otio, xmeml
        from interchange.cut import build_cut as reference
        module = {'fcpxml': fcpxml, 'edl': edl, 'otio': otio, 'xmeml': xmeml}[fmt]
        return module.write(reference(project, options), **extra)
    text = call({'op': 'write', 'format': fmt, 'project': project, 'options': options, **extra})['text']
    return [tuple(pair) for pair in text] if fmt == 'edl' else text


def write_with_cut(fmt, project, options=None, **extra):
    """``(text, cut)``: the writer's output and the cut list after it (its report included)."""
    if not native():
        from interchange import edl, fcpxml, otio, xmeml
        from interchange.cut import build_cut as reference
        module = {'fcpxml': fcpxml, 'edl': edl, 'otio': otio, 'xmeml': xmeml}[fmt]
        cut = reference(project, options)
        return module.write(cut, **extra), cut
    result = call({'op': 'write', 'format': fmt, 'project': project, 'options': options, **extra})
    text = [tuple(pair) for pair in result['text']] if fmt == 'edl' else result['text']
    return text, _cut(result['cut'])


def read(fmt, data, budget=None, options=None):
    """``<fmt>.read(data, budget)`` (EDL: ``edl.read(data, options, budget)``): the project."""
    if isinstance(data, str):
        data = data.encode('utf-8')
    if not native():
        from interchange import edl, fcpxml, otio, xmeml
        if fmt == 'edl':
            return edl.read(data, options or {}, budget)
        return {'fcpxml': fcpxml, 'otio': otio, 'xmeml': xmeml}[fmt].read(data, budget)
    request = {'op': 'read', 'format': fmt, 'data': _data(data), 'options': options or {}}
    if budget is not None:
        request['budget'] = {'seconds': budget.seconds, 'visits': budget.visits, 'what': budget.what}
    return call(request)


def xml_parse(data, max_elements=None):
    """``xmlsafe.parse(data)``: the root's tag (the native parser builds its own tree)."""
    if not native():
        from interchange import xmlsafe
        root = xmlsafe.parse(data) if max_elements is None else xmlsafe.parse(data, max_elements=max_elements)
        return root.tag
    request = {'op': 'xml_parse', 'data': _data(data)}
    if max_elements is not None:
        request['maxElements'] = max_elements
    return call(request)['tag']


def map_path(path, rules):
    if not native():
        from interchange import media
        return media.map_path(path, rules)
    result = call({'op': 'map_path', 'path': path, 'rules': [list(r) for r in rules]})
    return result[0], result[1]


def invalid_on_target(path, rule):
    if not native():
        from interchange import media
        return media.invalid_on_target(path, rule)
    return call({'op': 'invalid_on_target', 'path': path, 'rule': list(rule) if rule else None})


def path_rules(value):
    if not native():
        from interchange import media
        return media.path_rules(value)
    return [tuple(r) for r in call({'op': 'path_rules', 'value': value})]


def file_url(path):
    if not native():
        from interchange.media import file_url as reference
        return reference(path)
    return call({'op': 'file_url', 'path': path})


def path_from_url(value):
    if not native():
        from interchange.media import path_from_url as reference
        return reference(value)
    return call({'op': 'path_from_url', 'value': value})


def handle(action, payload):
    """The server entry (``api.handle``): the native port has no link-in-place registry, so an
    import through it arrives offline (``linkMedia`` is the server's)."""
    if not native():
        from interchange import api
        return api.handle(action, payload)
    if action == 'export':
        return export_timeline(payload.get('project'), payload.get('options'))
    if action == 'import':
        return {'project': import_timeline(payload.get('filename', ''), payload.get('text', ''), payload.get('options'))}
    if action == 'cancel':
        return call({'op': 'cancel', 'jobId': payload.get('jobId')})
    from interchange.cut import InterchangeError
    raise InterchangeError('Unknown interchange action')


def xml_parse_tree(data):
    """``xmlsafe.parse(data)`` as an element tree: the native parser's own tree, serialised by the
    binary and read back here, for tests that look past the root's tag (its text, say)."""
    if not native():
        from interchange import xmlsafe
        return xmlsafe.parse(data)
    import xml.etree.ElementTree as ET
    return ET.fromstring(call({'op': 'xml_parse', 'data': _data(data)})['xml'])


# ---- pure functions ----------------------------------------------------------------------------

def _q(value):
    """A rational argument as the binary reads it (``n`` or ``n/d``)."""
    return str(Fraction(value))


def frames_timecode(frames, rate, drop=False):
    if not native():
        from interchange.timecode import frames_timecode as reference
        return reference(frames, rate, drop)
    return call({'op': 'frames_timecode', 'frames': frames, 'rate': _q(rate), 'drop': drop})


def _inject(op, value):
    """``SPLICE_INTERCHANGE_INJECT=timecode_frames`` corrupts one native answer (1439 becomes -1),
    so the conformance runner's self-test can prove it catches a wrong result in a subtest."""
    if os.environ.get('SPLICE_INTERCHANGE_INJECT') == op and value == 1439:
        return -1
    return value


def timecode_frames(text, rate, drop=None):
    if not native():
        from interchange.timecode import timecode_frames as reference
        return reference(text, rate, drop)
    return _inject('timecode_frames', call({'op': 'timecode_frames', 'text': text, 'rate': _q(rate), 'drop': drop}))


def _batch(requests):
    """Many requests in one process (``batch``): each answer, or the first error raised."""
    return [_unwrap(answer) for answer in call({'op': 'batch', 'requests': requests})]


def frames_timecodes(frames, rate, drop=False):
    """``[frames_timecode(n, rate, drop) for n in frames]`` (one process for the lot when native)."""
    if not native():
        return [frames_timecode(n, rate, drop) for n in frames]
    return _batch([{'op': 'frames_timecode', 'frames': n, 'rate': _q(rate), 'drop': drop} for n in frames])


def timecodes_frames(labels, rate, drop=None):
    """``[timecode_frames(label, rate, drop) for label in labels]`` (one process when native)."""
    if not native():
        return [timecode_frames(label, rate, drop) for label in labels]
    return _batch([{'op': 'timecode_frames', 'text': label, 'rate': _q(rate), 'drop': drop} for label in labels])


def snap_rate(value):
    if not native():
        from interchange.timecode import snap_rate as reference
        return reference(value)
    result = call({'op': 'snap_rate', 'value': value if isinstance(value, (str, int, float)) else str(value)})
    return None if result is None else Fraction(result)


def fcpxml_time(seconds, rate=None):
    if not native():
        from interchange.timecode import fcpxml_time as reference
        return reference(seconds, rate)
    return call({'op': 'fcpxml_time', 'seconds': _q(seconds), 'rate': None if rate is None else _q(rate)})


def parse_fcpxml_time(value):
    if not native():
        from interchange.timecode import parse_fcpxml_time as reference
        return reference(value)
    return Fraction(call({'op': 'parse_fcpxml_time', 'value': value}))


def otio_rt(value, what):
    """``otio._rt(value, what)``: ``(amount, rate)`` as exact fractions. Native op ``otio_rt``."""
    if not native():
        from interchange import otio
        return otio._rt(value, what)
    amount, rate = call({'op': 'otio_rt', 'value': value, 'what': what})
    return Fraction(amount), Fraction(rate)


def fcpxml_percent(text):
    """``fcpxml.percent(text)``: a dB level as Splice's volume percent. Native op ``fcpxml_percent``."""
    if not native():
        from interchange import fcpxml
        return fcpxml.percent(text)
    return call({'op': 'fcpxml_percent', 'value': text})


def xmeml_pathurl(path):
    """``xmeml.pathurl(path)``. Native op ``xmeml_pathurl``."""
    if not native():
        from interchange import xmeml
        return xmeml.pathurl(path)
    return call({'op': 'xmeml_pathurl', 'path': path})


def xmeml_path_from_pathurl(value):
    """``xmeml.path_from_pathurl(value)``. Native op ``xmeml_path_from_pathurl``."""
    if not native():
        from interchange import xmeml
        return xmeml.path_from_pathurl(value)
    return call({'op': 'xmeml_path_from_pathurl', 'value': value})


def build_project(name, rate, width, height, media, clips, markers, warnings, start_frames=None, drop=None):
    """``project.build_project(...)``: a project from reader records."""
    if not native():
        from interchange import project
        return project.build_project(name, rate, width, height, media, clips, markers, warnings,
                                     start_frames=start_frames, drop=drop)
    return call({'op': 'build_project', 'name': name, 'rate': _q(rate), 'width': width, 'height': height, 'media': media,
                 'clips': clips, 'markers': markers, 'warnings': list(warnings),
                 'start_frames': None if start_frames is None else _q(start_frames), 'drop': drop})


def clean_effects(clip, warnings):
    """``project._clean_effects(clip, warnings)``: the cleaned fields; ``warnings`` is extended."""
    if not native():
        from interchange import project
        return project._clean_effects(clip, warnings)
    result = call({'op': 'clean_effects', 'clip': clip})
    warnings.extend(result['warnings'])
    return result['out']


def counted(warnings, limit=500):
    """``project.counted(warnings)``."""
    if not native():
        from interchange import project
        return project.counted(warnings, limit)
    return call({'op': 'counted', 'warnings': list(warnings)})[:limit]
