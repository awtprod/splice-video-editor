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

Tests that patch the reference's chunking (``chunk=``, ``events=``) read the native mix in
blocks of that size instead (``pullFrames``), so "the result does not depend on chunking" is
tested on the native side too. The algorithm tests (EQ design, effect validation, impulse
response, the stretch and varispeed) go through ``splice-audio dsp``. Tests of the reference's
internals skip themselves (``native_skip``) or keep the reference-only part behind it.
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

def pull_frames(chunk, events):
    """The native read size standing for a reference chunking patch: the chunk's length in
    milliseconds as frames (1.3 s → 1,300 frames), or an odd 997 for an event-count limit.
    Every value is smaller than the native readers' own blocks (4,800 frames measuring, 8,192
    writing), so a patched render really reads the mix differently from an unpatched one; the
    report's ``reads`` proves it."""
    if chunk:
        return max(1, round(chunk*1000))
    return 997 if events else None


def _media_root():
    from premiere import MEDIA_ROOT
    return MEDIA_ROOT


def render_to_file(project, output, *, options=None, report=None, chunk_frames=None):
    """Renders ``project`` to ``output`` with the renderer under test (same signature and
    report as ``render_movie.render_to_file`` for sound deliveries). ``chunk_frames``: the
    native mix is read that many frames at a time (the reference's chunking tests)."""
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
        if chunk_frames:
            # The reference's chunking patches become different read sizes of the native mix.
            native_options['pullFrames'] = chunk_frames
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
        reads = audio.get('reads') or {}
        if chunk_frames and reads.get('largestRead') != chunk_frames:
            raise AssertionError(f'the native mix was read {reads} frames at a time, not {chunk_frames}')
        if not chunk_frames and reads.get('largestRead', 0) and reads['largestRead'] <= 4096:
            raise AssertionError(f'an unpatched render read the mix only {reads} frames at a time')
        if os.environ.get('SPLICE_AUDIO_PULL_LOG'):
            with open(os.environ['SPLICE_AUDIO_PULL_LOG'], 'a') as log:
                log.write(json.dumps({'output': output.name, 'reads': reads}) + '\n')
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


# ---- The DSP alone (the algorithm tests), through the renderer under test ----

def _dsp(*arguments):
    run = subprocess.run([native(), 'dsp', *map(str, arguments)], capture_output=True, timeout=600)
    if run.returncode:
        raise ValueError(run.stderr.decode('utf-8', 'replace').strip())
    return run.stdout


def validate_fx(fx):
    """Validated effect settings: ValueError with the reference's message when refused."""
    if not native():
        import audio_dsp
        return audio_dsp.normalize(fx)
    _dsp('validate', json.dumps(fx))


def eq_sections(eq, rate):
    """EQ biquad sections [(b0, b1, b2, a1, a2), ...] as the renderer under test designs them."""
    if not native():
        import audio_dsp
        return audio_dsp.eq_sections(eq, rate)
    return [tuple(section) for section in json.loads(_dsp('eq-sections', rate, json.dumps({'eq': eq})))]


def impulse_response(fx, rate, length):
    """The effects' impulse response (``length`` samples) as the renderer under test runs them."""
    from array import array
    if not native():
        import audio_dsp
        chain = ','.join(audio_dsp.ffmpeg_filters(audio_dsp.normalize(fx)))
        return array('d', subprocess.check_output(
            ['ffmpeg', '-v', 'error', '-f', 'lavfi', '-i', f"aevalsrc='if(eq(n,0),1,0)':s={rate}:d={length/rate}",
             '-af', chain, '-f', 'f64le', '-c:a', 'pcm_f64le', '-'], timeout=60))[:length]
    return array('d', array('f', _dsp('impulse', rate, length, json.dumps(fx))))[:length]


def stretch(source, count, place, mode='pitch'):
    """Mono ``source`` (float array, 48 kHz) played along ``place`` = (c0, c1, c2): output frame
    n plays source frame c0 + c1·n + c2·n², pitch kept (``pitch``) or not (``varispeed``);
    exactly ``count`` frames."""
    from array import array
    c0, c1, c2 = place
    if not native():
        import effects_engine as E
        at = lambda n: c0+c1*n+c2*n*n          # noqa: E731
        speed = lambda n: c1+2*c2*n            # noqa: E731
        if mode == 'varispeed':
            blocks = []
            E._varispeed(E._SourceReader(1, len(source), 48000, data=source), count, 48000, at, speed, blocks.append)
            out = array('f')
            for block in blocks:
                out.extend(block)
            return out
        return E._stretch_along(source, 1, len(source), count, 48000, at, speed, lambda n: True)
    with tempfile.TemporaryDirectory() as scratch:
        scratch = Path(scratch)
        (scratch/'in.f32').write_bytes(array('f', source).tobytes())
        _dsp('stretch', mode, repr(float(c0)), repr(float(c1)), repr(float(c2)), count, scratch/'in.f32', scratch/'out.f32')
        out = array('f')
        out.frombytes((scratch/'out.f32').read_bytes())
        return out
