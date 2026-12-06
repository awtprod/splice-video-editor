"""The camera RAW developer the RAW tests exercise.

By default this module changes nothing: the tests run the reference (``raw_bayer.py``). With
``SPLICE_RAW_DECODER=native`` the reference's CinemaDNG entry points run the native ``splice``
command instead:

- ``raw_bayer.decode_dng_frame`` / ``decode_dng_bytes`` → ``splice raw develop`` (the GPU
  debayer and colour pipeline, read back as ``rgb48le``);
- ``raw_bayer.parse_dng`` / ``parse_dng_bytes`` → ``splice raw meta`` (the native parser,
  returned in the reference's shape; a refusal is raised as ``RawError`` with the native
  message).

Everything that calls them goes native too: the ingest probe (``raw_decode.probe_raw``), the
preview proxies and the reference's own export developer. With ``SPLICE_RENDERER=native`` as
well (``renderer_under_test``), exports are the native engine's, which develops RAW itself.

``CALLS`` counts native processes actually started (at launch, after every option check), so
a runner can tell which tests ran Rust.

Environment: ``SPLICE_RAW_DECODER`` (``reference`` or ``native``), ``SPLICE_NATIVE_CLI``.
"""

import json
import os
from fractions import Fraction
from pathlib import Path
import subprocess
import tempfile

import raw_bayer
import render_movie

try:
    import renderer_under_test
except ImportError:  # imported as tests.raw_under_test
    from tests import renderer_under_test

NATIVE = os.environ.get('SPLICE_RAW_DECODER', 'reference') == 'native'
CALLS = {'develop': 0, 'meta': 0, 'export': 0}
_REFERENCE = {name: getattr(raw_bayer, name) for name in ('decode_dng_frame', 'decode_dng_bytes', 'parse_dng', 'parse_dng_bytes')}


def _run(args):
    CALLS[args[0]] += 1
    result = subprocess.run([renderer_under_test.native_cli(), 'raw', *args], capture_output=True, text=True, timeout=900)
    if result.returncode == 1:
        message = result.stderr.strip().splitlines()[-1] if result.stderr.strip() else 'refused'
        raise raw_bayer.RawError(message.removeprefix('splice: '))
    if result.returncode != 0:
        raise RuntimeError(f'splice raw {args[0]} failed ({result.returncode}): {result.stderr.strip()}')
    return result.stdout


def decode_dng_frame(path, settings=None, *, scale=1):
    with tempfile.TemporaryDirectory() as tmp:
        out = Path(tmp) / 'frame.rgb48'
        args = ['develop', str(path), str(out), '--scale', str(int(scale)), '--json']
        if settings:
            args += ['--settings', json.dumps(settings)]
        info = json.loads(_run(args))
        return info['width'], info['height'], out.read_bytes()


def _with_file(raw_bytes, name, call):
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / (name or 'frame.dng')
        path.write_bytes(raw_bytes)
        return call(path)


def decode_dng_bytes(raw_bytes, settings=None, *, scale=1, name='frame.dng'):
    return _with_file(raw_bytes, name, lambda p: decode_dng_frame(p, settings, scale=scale))


def _tuple(v):
    return tuple(_tuple(x) for x in v) if isinstance(v, list) else v


def parse_dng(path):
    meta = json.loads(_run(['meta', str(path)]))
    for key in ('cfaPattern', 'blackLevel', 'colorMatrix1', 'colorMatrix2', 'asShotNeutral'):
        if meta.get(key) is not None:
            meta[key] = _tuple(meta[key])
    if meta.get('fps') is not None:
        meta['fps'] = Fraction(*meta['fps'])
    return meta


def parse_dng_bytes(raw_bytes, name='frame.dng'):
    return _with_file(raw_bytes, name, parse_dng)


if NATIVE:
    raw_bayer.decode_dng_frame = decode_dng_frame
    raw_bayer.decode_dng_bytes = decode_dng_bytes
    raw_bayer.parse_dng = parse_dng
    raw_bayer.parse_dng_bytes = parse_dng_bytes

if renderer_under_test.NATIVE:
    _native_export = render_movie.render_to_file

    def _counted(*args, **kwargs):
        # The decoder paths the editor saved (raw-decoders.json, which the tests keep in their
        # own data folder) reach the native process as the editor's data folder would.
        import raw_decode
        saved = {k: os.environ.get(k) for k in ('SPLICE_RAW_DECODERS', 'SPLICE_DATA_DIR')}
        os.environ['SPLICE_RAW_DECODERS'] = json.dumps(raw_decode.load_decoder_config())
        os.environ['SPLICE_DATA_DIR'] = str(raw_decode.config_path().parent)
        try:
            return _native_export(*args, **kwargs)
        finally:
            for k, v in saved.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v

    render_movie.render_to_file = _counted

    # An export counts when `splice export` is started, not when it is asked for (an option
    # the adapter refuses starts nothing).
    _launch = renderer_under_test._run_cancellable

    def _counted_launch(args, cancelled):
        CALLS['export'] += 1
        return _launch(args, cancelled)

    renderer_under_test._run_cancellable = _counted_launch
