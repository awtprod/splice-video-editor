"""The AAF writer under test for the AAF tests.

By default the AAF tests run the reference writer (``interchange.aaf``). With ``SPLICE_AAF_WRITER``
set to the path of the native ``splice-aaf`` binary (``native/splice-aaf``), the same tests and the
same expectations run against the native writer instead:

    SPLICE_AAF_WRITER=native/target/release/splice-aaf python -m unittest tests.test_aaf_export

Every AAF and Broadcast WAV a test reads back is then written by the binary (``splice-aaf export``),
and the container and Broadcast WAV unit tests build their files through ``splice-aaf internal``.
The tests read the results with the same independent readers (pyaaf2, olefile, the strict CFB
reader in ``tests/test_aaf_container.py``, the ``wave`` module).

What stays reference code under the switch, by design: the render queue's job handling and zip
packaging around the AAF (``RenderQueue.add_turnover``), the header of a queued turnover's report
(the queue formats it from the reference's cut; the AAF lines in it come from the binary), and the
other timeline formats of a mixed export (FCPXML, EDL, ...). The tests that patch the reference's
decoder (``consolidate._decode``) ask the binary to fail at the same file instead (``--fail-at``).

``SPLICE_AAF_LOG``: a file each binary invocation appends a line to (the conformance count).
"""
from __future__ import annotations

import base64
import contextlib
import json
import os
import re
import subprocess
import tempfile
from pathlib import Path
from types import SimpleNamespace

from interchange import aaf as reference
from interchange.cut import InterchangeError, Report

ENV = 'SPLICE_AAF_WRITER'
# the reference entry points, kept before queue_writer() patches the package
_reference_options_from = reference.options_from


def native():
    """The native binary when it is the writer under test, else None."""
    return os.environ.get(ENV) or None


def _log(arguments):
    path = os.environ.get('SPLICE_AAF_LOG')
    if path:
        with open(path, 'a') as log:
            command = arguments[:2] if arguments[:1] == ['internal'] else arguments[:1]
            log.write(json.dumps({'test': os.environ.get('SPLICE_AAF_TEST', ''), 'command': command}) + '\n')


def run(*arguments, error=InterchangeError):
    """Runs the binary; a refusal (status 2) raises ``error`` with its message."""
    arguments = [str(a) for a in arguments]
    _log(arguments)
    result = subprocess.run([native(), *arguments], capture_output=True, text=True, timeout=1800)
    if result.returncode == 2:
        raise error(result.stderr.strip())
    if result.returncode:
        raise RuntimeError(f'splice-aaf {arguments[0]} failed ({result.returncode}): {result.stderr.strip()}')
    return result.stdout


def _media_root():
    from premiere import MEDIA_ROOT
    return MEDIA_ROOT


def _plan(project, options, report):
    """What the tests and the render queue read of a plan: ``plan.cut`` with the native report.
    The cut itself is the reference's (the queue formats its report header from it)."""
    built = Report(general=list(report['general']), by_format={k: list(v) for k, v in report['byFormat'].items()})
    try:
        from interchange.cut import build_cut
        cut = build_cut(project, options)
    except (InterchangeError, ValueError, TypeError):
        cut = SimpleNamespace()
    cut.report = built
    return SimpleNamespace(cut=cut, native=report)


_FAIL_AT = []


@contextlib.contextmanager
def failing_decoder(at: int, message: str):
    """Makes the ``at``-th source decode of the next consolidation fail (the reference's decoder is
    patched; the binary is asked to fail at that file)."""
    if not native():
        from unittest import mock
        from interchange.aaf import consolidate
        real, calls = consolidate._decode, []

        def failing(*args, **kwargs):
            calls.append(args)
            if len(calls) == at:
                raise InterchangeError(message)
            return real(*args, **kwargs)
        with mock.patch.object(consolidate, '_decode', failing):
            yield
        return
    _FAIL_AT.append(at)
    try:
        yield
    finally:
        _FAIL_AT.clear()


def _export(project, options, out: Path, *extra):
    with tempfile.TemporaryDirectory() as scratch:
        scratch = Path(scratch)
        body = dict(project) if isinstance(project, dict) else project
        (scratch / 'project.json').write_text(json.dumps(body))
        report_file = scratch / 'report.json'
        run('export', scratch / 'project.json', out, '--options', json.dumps(options or {}), '--report', report_file,
            '--media-root', _media_root(), *extra)
        return json.loads(report_file.read_text())


def linked(project, options, cut=None):
    """``(aaf bytes, plan)`` of a linked AAF, by the writer under test."""
    if not native():
        return reference.linked(project, options, cut=cut)
    with tempfile.TemporaryDirectory() as scratch:
        out = Path(scratch) / 'out.aaf'
        report = _export(project, options, out)
        return out.read_bytes(), _plan(project, options, report)


def consolidated(project, options, folder: Path, *, media_folder: str, picture=None, progress=None, cancelled=None,
                 cut=None):
    """``(aaf bytes, plan, [wav paths])`` of a consolidated AAF, by the writer under test."""
    if not native():
        return reference.consolidated(project, options, folder, media_folder=media_folder, picture=picture,
                                      progress=progress, cancelled=cancelled, cut=cut)
    if cancelled is not None and cancelled():
        raise InterchangeError('AAF consolidation was cancelled')
    extra = ['--consolidate', folder, '--media-folder', media_folder]
    if picture:
        extra += ['--picture', json.dumps(picture)]
    if _FAIL_AT:
        extra += ['--fail-at', _FAIL_AT[0]]
    with tempfile.TemporaryDirectory() as scratch:
        out = Path(scratch) / 'out.aaf'
        report = _export(project, options, out, *extra)
        data = out.read_bytes()
    if progress:
        progress(1.0)
    return data, _plan(project, options, report), [Path(p) for p in report['wavs']]


def options_from(raw):
    """Validated AAF options (the render queue checks them when a turnover is queued)."""
    if not native():
        return _reference_options_from(raw)
    run('internal', 'options', json.dumps(raw if raw is not None else {}))
    return _reference_options_from(raw)     # the same settings, in the shape the queue keeps


def _safe(name: str) -> str:
    return re.sub(r'[^A-Za-z0-9_-]+', '-', name).strip('-')[:80] or 'timeline'


def export_timeline(project, options):
    """``interchange.api.export_timeline`` with the AAF written by the writer under test. Other
    formats asked for alongside come from the reference; the report is the AAF turnover report."""
    from interchange.api import export_timeline as reference_export
    if not native():
        return reference_export(project, options)
    formats = list(options.get('formats') or [])
    if 'aaf' not in formats:
        return reference_export(project, options)
    others = [f for f in formats if f != 'aaf']
    files = reference_export(project, dict(options, formats=others))['files'] if others else []
    name = _safe(str(project.get('name') or 'Untitled'))
    with tempfile.TemporaryDirectory() as scratch:
        out = Path(scratch) / f'{name}.aaf'
        report = _export(project, {k: v for k, v in options.items() if k != 'formats'}, out)
        files.append({'name': out.name, 'base64': base64.b64encode(out.read_bytes()).decode('ascii')})
    return {'files': files, 'report': report['reportText'],
            'issues': len(report['general']) + sum(len(v) for v in report['byFormat'].values())}


@contextlib.contextmanager
def queue_writer():
    """While active, the render queue's turnovers write their AAF with the writer under test."""
    if not native():
        yield
        return
    from unittest import mock
    import interchange.aaf as package
    with mock.patch.multiple(package, linked=linked, consolidated=consolidated, options_from=options_from):
        yield


def url(path: str) -> str:
    """The URL the writer under test writes for ``path``."""
    if not native():
        from interchange.aaf.writer import _url
        return _url(path)
    return run('internal', 'url', path).rstrip('\n')


# ---- the container and Broadcast WAV layers, for tests/test_aaf_container.py ----

class CFBError(ValueError):
    pass


class Storage:
    """``interchange.aaf.cfb.Storage`` for the writer under test: names are checked by the binary
    as they are added, and :func:`cfb_write` has the binary write the file."""

    def __init__(self, name: str = 'Root Entry', clsid: bytes = bytes(16)):
        self.name, self.clsid, self.children = name, clsid, []

    def _add(self, name, child):
        if native():
            run('internal', 'check-names', json.dumps([n for n, _c in self.children] + [name]), error=CFBError)
        self.children.append((name, child))
        return child

    def storage(self, name: str, clsid: bytes = bytes(16)) -> 'Storage':
        return self._add(name, Storage(name, clsid))

    def stream(self, name: str, data: bytes):
        self._add(name, bytes(data))

    def spec(self, folder: Path):
        """The tree for ``splice-aaf internal cfb-write``; streams over 1 MB go in files beside it."""
        out = []
        for name, child in self.children:
            if isinstance(child, bytes) and len(child) > 1 << 20:
                path = folder / f'stream-{len(list(folder.iterdir()))}'
                path.write_bytes(child)
                out.append({'name': name, 'file': str(path)})
            elif isinstance(child, bytes):
                out.append({'name': name, 'stream': child.hex()})
            else:
                out.append({'name': name, 'clsid': child.clsid.hex(), 'children': child.spec(folder)})
        return out

    def reference(self):
        from interchange.aaf import cfb
        root = cfb.Storage(self.name, self.clsid)

        def fill(target, node):
            for name, child in node.children:
                if isinstance(child, bytes):
                    target.stream(name, child)
                else:
                    fill(target.storage(name, child.clsid), child)
        fill(root, self)
        return root


def cfb_storage(name: str = 'Root Entry', clsid: bytes = bytes(16)):
    if not native():
        from interchange.aaf import cfb
        return cfb.Storage(name, clsid)
    return Storage(name, clsid)


def cfb_error():
    if not native():
        from interchange.aaf import cfb
        return cfb.CFBError
    return CFBError


def cfb_write(root, header_clsid: bytes = bytes(16)) -> bytes:
    if not native():
        from interchange.aaf import cfb
        return cfb.write(root, header_clsid)
    with tempfile.TemporaryDirectory() as scratch:
        spec, out = Path(scratch) / 'spec.json', Path(scratch) / 'out.cfb'
        spec.write_text(json.dumps({'clsid': root.clsid.hex(), 'headerClsid': header_clsid.hex(),
                                    'children': root.spec(Path(scratch))}))
        run('internal', 'cfb-write', spec, out, error=CFBError)
        return out.read_bytes()


def cfb_module():
    """``interchange.aaf.cfb`` as the writer under test provides it."""
    return SimpleNamespace(Storage=cfb_storage, write=cfb_write, CFBError=cfb_error())


def bwf_module():
    """``interchange.aaf.bwf`` as the writer under test provides it."""
    return SimpleNamespace(bext_chunk=bext_chunk, header=bwf_header, summary=bwf_summary, read_header=bwf_read_header)


class _Bext:
    def __init__(self, args):
        self.args = args


def bext_chunk(description, originator, reference_name, time_reference, when, history=''):
    if not native():
        from interchange.aaf import bwf
        return bwf.bext_chunk(description, originator, reference_name, time_reference, when, history)
    args = dict(description=description, originator=originator, reference=reference_name, timeReference=time_reference,
                when=[when.year, when.month, when.day, when.hour, when.minute, when.second], history=history)
    run('internal', 'bwf-header', json.dumps(dict(args, channels=1, rate=48000, bits=24, samples=0)), error=ValueError)
    return _Bext(args)


def bwf_header(channels, rate, bits, samples, bext) -> bytes:
    if not native():
        from interchange.aaf import bwf
        return bwf.header(channels, rate, bits, samples, bext)
    out = json.loads(run('internal', 'bwf-header', json.dumps(dict(bext.args, channels=channels, rate=rate, bits=bits,
                                                                   samples=samples)), error=ValueError))
    return bytes.fromhex(out['header'])


def bwf_summary(head: bytes) -> bytes:
    if not native():
        from interchange.aaf import bwf
        return bwf.summary(head)
    return bytes.fromhex(run('internal', 'bwf-summary', head.hex(), error=ValueError).strip())


def bwf_read_header(path) -> dict:
    if not native():
        from interchange.aaf import bwf
        return bwf.read_header(path)
    out = json.loads(run('internal', 'bwf-read', path, error=ValueError))
    out['summary'] = bytes.fromhex(out['summary'])
    return out
