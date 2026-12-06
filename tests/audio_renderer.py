"""The renderer under test for the sound tests.

By default the sound tests render through ``render_movie.render_to_file`` (the reference
renderer). With ``SPLICE_AUDIO_RENDERER`` set to the path of the native ``splice-audio``
binary (``native/splice-audio``), the same tests and the same expectations run against the
native mixer instead:

    SPLICE_AUDIO_RENDERER=native/target/release/splice-audio python3 -m unittest tests.test_audio_mixing

The binary renders sound only. For ``wav``, ``stems`` and ``loudness`` deliveries its output is
used as is (a stems directory is zipped with the names the reference uses). For a picture
container (``h264``, ``prores``) its WAV is muxed with a black picture by FFmpeg with the
reference's audio encoders (AAC 320 kb/s for H.264, 24-bit PCM for ProRes), so the tests that
read sound back from those containers check the native mix through the same encoders.

Tests that patch the reference's chunking (``chunk=``, ``events=``) get the same single-pass
render: the native mixer has no chunks. Tests of the reference's internals skip themselves
(``native_skip``).
"""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import zipfile

ENV = 'SPLICE_AUDIO_RENDERER'


def native():
    """The native binary when it is the renderer under test, else None."""
    path = os.environ.get(ENV)
    return path or None


def native_skip(reason):
    """Skips a test of the reference renderer's internals when the native one is under test."""
    if native():
        raise unittest.SkipTest(f'reference internals ({reason}); not applicable to {ENV}')


def _media_root():
    from premiere import MEDIA_ROOT
    return MEDIA_ROOT


def render_to_file(project, output, *, options=None, report=None):
    """Renders ``project`` to ``output`` with the renderer under test (same signature and
    report as ``render_movie.render_to_file`` for sound deliveries)."""
    exe = native()
    options = dict(options or {})
    if not exe:
        import render_movie
        return render_movie.render_to_file(project, output, options=options, report=report)
    output = Path(output)
    codec = options.get('codec', 'wav')
    if codec not in ('wav', 'stems', 'loudness', 'h264', 'prores'):
        raise unittest.SkipTest(f'{ENV} renders sound only (codec {codec})')
    with tempfile.TemporaryDirectory(dir=output.parent) as scratch:
        scratch = Path(scratch)
        body = dict(project)
        body.setdefault('name', 'Sequence')
        project_file = scratch/'project.splice.json'
        project_file.write_text(json.dumps(body))
        target = {'stems': scratch/'stems', 'h264': scratch/'mix.wav', 'prores': scratch/'mix.wav'}.get(codec, output)
        native_options = dict(options)
        if codec in ('h264', 'prores'):
            native_options['codec'] = 'wav'
            native_options['audioCodec'] = 'pcm32f'
        report_file = scratch/'report.json'
        command = [exe, 'render', str(project_file), str(target), '--options', json.dumps(native_options),
                   '--report', str(report_file), '--media-root', str(_media_root())]
        run = subprocess.run(command, capture_output=True, text=True, timeout=1800)
        if run.returncode:
            # The reference raises ValueError for refused settings; keep that contract.
            raise ValueError(run.stderr.strip() or f'{exe} failed ({run.returncode})')
        audio = json.loads(report_file.read_text())
        if codec == 'stems':
            with zipfile.ZipFile(output, 'w', zipfile.ZIP_STORED) as archive:
                for path in sorted(target.iterdir()):
                    archive.write(path, path.name)
        elif codec in ('h264', 'prores'):
            fps = body.get('fps', 25)
            channels = 6 if options.get('audioLayout') == '5.1' else 2
            encode = (['-c:v', 'libx264', '-preset', 'ultrafast', '-pix_fmt', 'yuv420p', '-c:a', 'aac', '-b:a', '320k']
                      if codec == 'h264' else ['-c:v', 'prores_ks', '-profile:v', '0', '-c:a', 'pcm_s24le'])
            subprocess.run(['ffmpeg', '-nostdin', '-y', '-v', 'error', '-f', 'lavfi', '-i',
                            f"color=black:s={body.get('width', 32)}x{body.get('height', 18)}:r={fps}",
                            '-i', str(target), '-map', '0:v', '-map', '1:a', '-shortest', *encode,
                            '-ac', str(channels), str(output)], check=True, timeout=600)
            audio['container'] = 'mp4' if codec == 'h264' else 'mov'
        if report is not None:
            report['audio'] = audio
    return output
