"""The project reader and writer under test for the Premiere and Resolve tests.

By default the tests call the reference (``premiere.open_project``, ``resolve.open_drp`` ...).
With ``SPLICE_NLE_PROJECTS`` set to the path of the native ``splice-nleprojects`` binary
(``native/splice-nleprojects``), the same calls, with the same expectations, run through it:

    SPLICE_NLE_PROJECTS=native/target/release/splice-nleprojects python3 -m unittest tests.test_premiere

Every native call is appended to ``SPLICE_NLE_PROJECTS_LOG`` (when set) as one JSON line naming
the test that made it, so a run can show how many tests really reached the binary.

Resolve media linking (``link_media``) is a caller's callback that probes files; the binary
reports the paths it would link (``--pending-media``), the callback runs here in Python as the
reference runs it, and its results go back to the binary (``--link-results``), which applies
them exactly as ``importer.to_splice`` does.

Tests of the reference's internals (its zstd decoder classes, mocked file-system races in its
snapshot code, its server routes) skip themselves under the switch with ``native_skip``.
"""
import inspect
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ENV = 'SPLICE_NLE_PROJECTS'
ROOT = Path(__file__).resolve().parents[1]


def native():
    """The native binary when it is under test, else None."""
    return os.environ.get(ENV) or None


def native_skip(reason):
    """Skips a test of the reference's internals when the native binary is under test."""
    if native():
        raise unittest.SkipTest(f'reference internals ({reason}); not applicable to {ENV}')


def _test_name():
    for frame in inspect.stack():
        owner = frame.frame.f_locals.get('self')
        if isinstance(owner, unittest.TestCase):
            return owner.id().removeprefix('tests.')
    return '?'


def _log(command):
    path = os.environ.get('SPLICE_NLE_PROJECTS_LOG')
    if path:
        with open(path, 'a') as sink:
            sink.write(json.dumps({'test': _test_name(), 'command': command}) + '\n')


def _run(args, data=None, error=ValueError):
    _log(args[0])
    run = subprocess.run([native(), *args], input=data, capture_output=True, timeout=600)
    if run.returncode == 1:
        raise error(run.stderr.decode('utf-8', 'replace').strip())
    if run.returncode:
        raise RuntimeError(f'{native()} {args[0]} failed ({run.returncode}): {run.stderr.decode("utf-8", "replace")}')
    return run.stdout


def _roots():
    from premiere import MEDIA_ROOT
    return ['--media-root', str(MEDIA_ROOT), '--assets-root', str(ROOT / 'assets')]


# --------------------------------------------------------------------------- Premiere

def open_project(data, index=0):
    if not native():
        import premiere
        return premiere.open_project(data, index)
    return json.loads(_run(['premiere-open', '--index', str(index), *_roots()], bytes(data)))


def save_project(data):
    if not native():
        import premiere
        return premiere.save_project(data)
    return _run(['premiere-save', *_roots()], json.dumps(data).encode('utf-8'))


# --------------------------------------------------------------------------- Resolve

def _resolve_error():
    import resolve
    return resolve.ResolveError


_LIMITS = ('MAX_DRP_BYTES', 'MAX_MEMBERS', 'MAX_MEMBER_BYTES', 'MAX_XML_BYTES', 'MAX_ELEMENTS', 'MAX_DB_BYTES',
           'MAX_ROWS', 'MAX_LOAD_BYTES', 'MAX_VALUE_BYTES', 'MAX_LISTED', 'MAX_SCANNED', 'MAX_LIST_SECONDS')


def _reference_limits():
    from resolve import source
    return {name: getattr(source, name) for name in _LIMITS}


_DEFAULT_LIMITS = _reference_limits()


def _limits():
    """The reference's reading limits a test lowered (``mock.patch.object(source, 'MAX_ROWS', 5)``),
    passed on so the native reader enforces the same bound."""
    return [arg for name, value in _reference_limits().items() if value != _DEFAULT_LIMITS[name]
            for arg in ('--limit', f'{name}={value}')]


def _pick(index, timeline_id):
    return ['--timeline-id', str(timeline_id)] if timeline_id is not None else ['--index', str(index)]


def _resolve_open(args, data, link_media):
    error = _resolve_error()
    if link_media is None:
        return json.loads(_run(args, data, error))
    paths = json.loads(_run([*args, '--pending-media'], data, error))
    results = list(link_media(paths)) if paths else []
    with tempfile.NamedTemporaryFile('w', suffix='.json', delete=False) as sink:
        json.dump(results, sink)
    try:
        return json.loads(_run([*args, '--link-results', sink.name], data, error))
    finally:
        os.unlink(sink.name)


def open_drp(data, index=0, link_media=None, timeline_id=None):
    if not native():
        import resolve
        return resolve.open_drp(data, index, link_media, timeline_id)
    return _resolve_open(['drp-open', *_pick(index, timeline_id), *_limits()], bytes(data), link_media)


def open_library_project(path, index=0, link_media=None, scratch=None, timeline_id=None, keep=None):
    if not native():
        import resolve
        return resolve.open_library_project(path, index, link_media, scratch, timeline_id, keep)
    if keep is not None:
        raise unittest.SkipTest('keeping the snapshot as a save seed is the reference server\'s; not ported')
    args = ['library-open', str(path), *_pick(index, timeline_id), *_limits()]
    if scratch is not None:
        args.append(str(scratch))
    return _resolve_open(args, None, link_media)


def list_library(root):
    if not native():
        import resolve
        return resolve.list_library(root)
    found = json.loads(_run(['library-list', str(root), *_limits()], None, _resolve_error()))
    return found['projects'], found['truncated']


def zstd_decompress(frame, max_output):
    """The bounded zstd decoder under test (the reference's ``zstd.decompress``)."""
    from resolve import zstd
    if not native():
        return zstd.decompress(frame, max_output)
    _log('zstd-decompress')
    run = subprocess.run([native(), 'zstd-decompress', '--index', str(max_output)], input=bytes(frame), capture_output=True, timeout=120)
    if run.returncode == 1:
        raise zstd.ZstdError(run.stderr.decode('utf-8', 'replace').strip())
    if run.returncode:
        raise RuntimeError(run.stderr.decode('utf-8', 'replace'))
    return run.stdout


class _ResolveUnderTest:
    """``resolve`` with its public readers routed through the switch; everything else is the
    reference module's own."""

    def __getattr__(self, name):
        import resolve
        return getattr(resolve, name)

    open_drp = staticmethod(open_drp)
    open_library_project = staticmethod(open_library_project)
    list_library = staticmethod(list_library)


resolve_under_test = _ResolveUnderTest()


class _ZstdUnderTest:
    """``resolve.zstd`` with its two decoders routed through the switch (the native binary has
    one decoder, ``ruzstd`` behind the reference's frame checks)."""

    def __init__(self, module):
        self._module = module

    def __getattr__(self, name):
        return getattr(self._module, name)

    def decompress(self, frame, max_output):
        return zstd_decompress(frame, max_output)

    def decompress_python(self, frame, max_output):
        return zstd_decompress(frame, max_output) if native() else self._module.decompress_python(frame, max_output)


def zstd_under_test(module):
    """The zstd module the tests call: the reference's own, or routed to the binary."""
    return _ZstdUnderTest(module) if native() else module


# --------------------------------------------------------------------------- Resolve saving

_SAVE_ERRORS = {
    'PlaceError': lambda m, c: __import__('resolve.place', fromlist=['PlaceError']).PlaceError(m),
    'WriteError': lambda m, c: __import__('resolve.writer', fromlist=['WriteError']).WriteError(m),
    'ResolveError': lambda m, c: __import__('resolve.source', fromlist=['ResolveError']).ResolveError(m),
    'MediaPoolError': lambda m, c: __import__('resolve.mediapool', fromlist=['MediaPoolError']).MediaPoolError(
        c or 'bad_template', m),
    'ValueError': lambda m, c: ValueError(m),
    'OSError': lambda m, c: OSError(m),
    'DatabaseError': lambda m, c: __import__('sqlite3').DatabaseError(m),
}


def save_resolve(payload, *, originals, scratch, resolve_media, drp_seed=None, remember=None):
    """``resolve.save.run`` (a check or a save of timelines as a new library project). Under the
    switch the callbacks run here first, as the reference runs them: the kept originals of the
    request's seed, and the local file of every media URL the request names; the binary gets their
    answers and does the rest (staging, writing, self-checks, the rename into the library)."""
    if not native():
        from resolve import save
        return save.run(payload, originals=originals, scratch=scratch, resolve_media=resolve_media,
                        drp_seed=drp_seed, remember=remember)
    seed = payload.get('seed') if isinstance(payload, dict) and isinstance(payload.get('seed'), dict) else {}
    sha = seed.get('sha256')
    kept = {'library': None, 'drp': None}
    if isinstance(sha, str) and len(sha) == 64 and all(c in '0123456789abcdef' for c in sha):
        for kind in kept:
            if seed.get('kind') == kind:
                path = originals(kind, sha)
                kept[kind] = str(path) if path is not None else None
    media = {}
    for project in (payload.get('timelines') or []) if isinstance(payload, dict) else []:
        for entry in (project.get('media') or []) if isinstance(project, dict) else []:
            src = entry.get('src') if isinstance(entry, dict) else None
            if isinstance(src, str) and src and src not in media:
                try:
                    media[src] = str(resolve_media(src))
                except (ValueError, OSError):
                    continue
    request = {'payload': payload, 'originals': kept, 'scratch': str(scratch), 'media': media,
               'drpSeed': drp_seed is not None}
    _log('resolve-save')
    run = subprocess.run([native(), 'resolve-save', *_limits()], input=json.dumps(request).encode('utf-8'),
                         capture_output=True, timeout=600)
    if run.returncode == 1:
        try:
            error = json.loads(run.stderr.decode('utf-8', 'replace').strip().splitlines()[-1])
        except (ValueError, IndexError):
            raise RuntimeError(f'{native()} resolve-save failed: {run.stderr!r}') from None
        raise _SAVE_ERRORS.get(error.get('class'), lambda m, c: RuntimeError(m))(error.get('message'), error.get('code'))
    if run.returncode:
        raise RuntimeError(f'{native()} resolve-save failed ({run.returncode}): {run.stderr.decode("utf-8", "replace")}')
    if remember is not None and payload.get('confirm') is True:
        remember(Path(payload['library']).expanduser() / 'Resolve Projects')
    return json.loads(run.stdout)
