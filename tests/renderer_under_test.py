"""The renderer the render tests exercise.

By default this is the reference export, ``render_movie.render_to_file``, and the tests run as
they always have. With ``SPLICE_RENDERER=native`` the same tests drive the native engine's
command line instead: the project is written as JSON, the reference's export options are
mapped to ``splice export`` flags, and a refusal (exit status 1) is raised as ``ValueError``
with the engine's message, as the reference raises it.

Environment:

- ``SPLICE_RENDERER``: ``reference`` (default) or ``native``.
- ``SPLICE_NATIVE_CLI``: the ``splice`` binary (default: ``splice`` on PATH).
- ``SPLICE_NATIVE_H264``: the preset used where a test asks for H.264 and HEVC (default
  ``h264``, which needs a hardware encoder; ``prores_hq`` writes ProRes into the same path, for
  machines without one).
- ``SPLICE_NATIVE_SOUND=1`` (with ``SPLICE_AUDIO_RENDERER``, the ``splice-audio`` binary): the
  sound is native too. ``splice export`` writes the picture (its sound track is silence until the
  mix is plugged into the export), ``splice-audio render`` mixes the same project
  (``tests/audio_renderer.py``), and FFmpeg replaces the silent track with the mix through the
  reference's encoders (24-bit PCM in MOV, AAC 320 kb/s in MP4); an audio-only ``wav`` delivery
  is the mix itself. Without it, ``wav`` raises ``NotImplementedError`` and picture exports carry
  silence.

Options the native export does not have yet (audio-only exports, image sequences, delivery
resizing, burn-ins, loudness limiting) raise ``NotImplementedError``, so a test that needs them
fails with that reason rather than passing by accident.
"""

import copy
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import tempfile

import render_movie

NATIVE = os.environ.get('SPLICE_RENDERER', 'reference') == 'native'
# The reference export itself, kept before the switch below replaces the module attribute.
_REFERENCE = render_movie.render_to_file
# With SPLICE_PARITY=1 every native render is also rendered by the reference, and the two
# decoded pictures must agree frame for frame (same count, mean difference per frame at most
# PARITY_CODES 8-bit codes per channel). Tests that only compare two native renders with each
# other (the reference's window-seam tests) get an independent expectation this way.
PARITY_CODES = 2.0

_PRORES = {'proxy': 'prores_proxy', 'lt': 'prores_lt', 'standard': 'prores', '422': 'prores', 'hq': 'prores_hq',
           '4444': 'prores_4444', '4444xq': 'prores_4444xq'}
_DNXHR = {'lb': 'dnxhr_lb', 'sq': 'dnxhr_sq', 'hq': 'dnxhr_hq', 'hqx': 'dnxhr_hqx', '444': 'dnxhr_444'}
# Options that change only how the reference's encoder is tuned (rate control and quality),
# metadata the native export does not write yet, or bookkeeping.
# The audio limiter only shapes sound, which the native export does not mix yet (it writes
# silence): it is passed by, and a test's audio assertions fail on their own.
_TUNING = {'crf', 'preset', 'speed', 'rateControl', 'videoBitrate', 'level', 'title', 'comment', 'reel',
           'audioBitrate', 'audioCodec', 'timecode', 'limiter', 'limiterCeiling'}
# HDR10 static metadata (mastering display, light levels) is not written yet.
_UNSUPPORTED = {'outputSize', 'fit', 'burnIn', 'burnIns', 'loudness', 'stems', 'captions', 'subtitleLanguage', 'hdr'}


def native_cli():
    return os.environ.get('SPLICE_NATIVE_CLI') or shutil.which('splice') or 'splice'


def _preset(options):
    codec = (options.get('codec') or 'h264').lower()
    profile = str(options.get('profile') or '').lower()
    if codec == 'prores':
        return _PRORES.get(profile or 'hq') or _fail(f'ProRes profile {profile}')
    if codec == 'dnxhr':
        return _DNXHR.get(profile or 'hq') or _fail(f'DNxHR profile {profile}')
    if codec in ('h264', 'hevc'):
        override = os.environ.get('SPLICE_NATIVE_H264')
        if override:
            return override
        if codec == 'hevc':
            # The reference's HEVC default profile is Main 10.
            return 'hevc' if profile == 'main' else 'hevc_10bit'
        return 'h264'
    if codec == 'ffv1':
        return 'ffv1'
    raise NotImplementedError(f'native export: {codec} output is not built yet')


def requested_hdr_capable(options):
    """Whether the format a test asks for can carry HDR, as the reference decides it
    (`delivery.normalize`: an HDR-capable codec at 10 bits or more, with the codec's default
    profile when none is given); None for a codec the reference does not know."""
    import delivery
    codec = str(options.get('codec') or 'h264').lower()
    info = delivery.VIDEO_CODECS.get(codec)
    if info is None:
        return None
    profiles = info.get('profiles') or {}
    profile = str(options.get('profile') or info.get('default_profile') or '').lower()
    return bool(info.get('hdr')) and (profiles.get(profile) or {}).get('depth', 0) >= 10


def colour_space_args(options, stand_in):
    """The `--color-space` arguments for a request. With `stand_in` (ProRes encoding an H.264 or
    HEVC request), the programme is decided for the format the test asked for, not for ProRes:
    a format that cannot carry HDR gets Rec. 709 where the reference would keep a source's HDR,
    and an explicit PQ or HLG request for it, which the reference refuses, is not run."""
    space = options.get('colorSpace')
    if not stand_in:
        return [] if space is None else ['--color-space', str(space)]
    capable = requested_hdr_capable(options)
    if space in (None, 'source'):
        return ['--color-space', 'source' if capable else 'rec709']
    if space in ('pq', 'hlg') and not capable:
        raise NotImplementedError(f'native export: the ProRes stand-in cannot give {options.get("codec")}\'s HDR refusal')
    return ['--color-space', str(space)]


def _fail(what):
    raise ValueError(f'Unsupported {what}')


_AUDIO = {'.wav', '.aif', '.aiff', '.mp3', '.flac', '.m4a', '.aac', '.w64', '.caf'}


def _probe_duration(path):
    try:
        out = subprocess.run(['ffprobe', '-v', 'error', '-show_entries', 'format=duration', '-of', 'csv=p=0', str(path)],
                             capture_output=True, text=True, timeout=60).stdout.strip()
        return float(out)
    except (ValueError, OSError, subprocess.SubprocessError):
        return None


def _resolved(project):
    """A copy in the shape the editor saves (the test fixtures leave out fields the editor
    always writes: a name, clip ids, media names, types and durations, a generator's empty
    `src`), with every media item's file path filled in through the reference's resolver. One
    field a test sets is changed: a picture item's `type: "image"`, which the editor's validator
    refuses, becomes `"video"` with `still` (the reference export reads either the same way)."""
    import premiere
    project = copy.deepcopy(project)

    def fix(p):
        p.setdefault('name', 'Export')
        for item in p.get('media') or []:
            # The editor writes `src` on every item ('' for nests and multicam clips).
            item.setdefault('src', '')
            src = item.get('src') or ''
            path = item.get('path')
            if src and not path:
                try:
                    path = str(premiere._media_path(src))
                    item['path'] = path
                except Exception:
                    path = None
            proxy = item.get('rawAttachedProxy')
            if isinstance(proxy, str) and proxy.startswith('/media/'):
                try:
                    item['rawAttachedProxy'] = str(premiere._media_path(proxy))
                except Exception:
                    pass
            item.setdefault('name', Path(src).name if src else str(item.get('id')))
            if item.get('type') == 'image':
                # The editor keeps a picture file as a video item (its validator refuses
                # 'image'); the reference export reads either the same way.
                item['type'] = 'video'
                item.setdefault('still', True)
            if 'type' not in item:
                item['type'] = 'audio' if Path(src).suffix.lower() in _AUDIO else 'video'
            if 'duration' not in item:
                d = _probe_duration(path) if path else None
                still = Path(src).suffix.lower() in render_movie.RENDER_STILLS
                item['duration'] = 3600 if still or d is None else d
                if still:
                    item.setdefault('still', True)
            if item.get('nestedProject'):
                fix(item['nestedProject'])
        for number, clip in enumerate(p.get('clips') or []):
            clip.setdefault('id', f'clip{number}')
            # The reference draws a clip without a track on track 0 (titles on 4), below every
            # numbered track; the editor always writes one, from 1.
            if 'track' not in clip and clip.get('type') in ('video', 'title', None):
                clip['track'] = 4 if clip.get('type') == 'title' else 1
            clip.setdefault('in', 0)
            if clip.get('type') == 'title':
                clip.setdefault('mediaId', None)
    fix(project)
    return project


def _run_cancellable(args, cancelled):
    """Runs ``splice export``; setting ``cancelled`` interrupts it as Ctrl-C does (the export
    stops, with any RAW decoder it started)."""
    if cancelled is None:
        return subprocess.run(args, capture_output=True, text=True, timeout=1800)
    import signal
    import time
    with tempfile.TemporaryFile('w+') as err:
        proc = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=err, text=True)
        deadline = time.monotonic() + 1800
        while proc.poll() is None:
            if cancelled.is_set():
                proc.send_signal(signal.SIGINT if os.name != 'nt' else signal.CTRL_BREAK_EVENT)
                proc.wait(30)
                break
            if time.monotonic() > deadline:
                proc.kill()
                break
            time.sleep(0.01)
        err.seek(0)
        return subprocess.CompletedProcess(args, proc.wait(), '', err.read())



def native_sound():
    """Whether the sound of native exports is native too (SPLICE_NATIVE_SOUND=1)."""
    if os.environ.get('SPLICE_NATIVE_SOUND') != '1':
        return False
    if not os.environ.get('SPLICE_AUDIO_RENDERER'):
        raise RuntimeError('SPLICE_NATIVE_SOUND=1 needs SPLICE_AUDIO_RENDERER (the splice-audio binary)')
    return True


def _native_mix(project, output_path, options):
    """The native mix of `project` (splice-audio) as a 32-bit float WAV at `output_path`."""
    import audio_renderer
    sound = {key: value for key, value in options.items() if key not in ('codec', 'profile', 'alpha', 'container', 'crf')}
    sound.update(codec='wav', audioCodec=sound.get('audioCodec') if options.get('codec') == 'wav' else 'pcm32f')
    if sound['audioCodec'] is None:
        sound.pop('audioCodec')
    audio_renderer.render_to_file(_resolved(project), output_path, options=sound)


def _mux_native_mix(project, output_path, options):
    """Replaces the picture export's silent sound with the native mix."""
    output_path = Path(output_path)
    with tempfile.TemporaryDirectory(dir=output_path.parent) as tmp:
        mix = Path(tmp) / 'mix.wav'
        _native_mix(project, mix, options)
        muxed = Path(tmp) / ('muxed' + output_path.suffix)
        mp4 = output_path.suffix.lower() == '.mp4'
        codec = ['-c:a', 'aac', '-b:a', '320k'] if mp4 else ['-c:a', 'pcm_s24le']
        channels = 6 if options.get('audioLayout') == '5.1' else 2
        subprocess.run(['ffmpeg', '-nostdin', '-y', '-v', 'error', '-i', str(output_path), '-i', str(mix),
                        '-map', '0:v', '-map', '0:d?', '-map', '1:a', '-c:v', 'copy', '-c:d', 'copy', *codec,
                        '-ac', str(channels), '-map_metadata', '0', str(muxed)], check=True, timeout=600)
        os.replace(muxed, output_path)


def native_render(project, output_path, options=None, cancelled=None):
    options = dict(options or {})
    unsupported = sorted(set(options) & _UNSUPPORTED)
    if unsupported:
        raise NotImplementedError(f'native export: {", ".join(unsupported)} not built yet')
    if (options.get('codec') or '').lower() == 'wav' and native_sound():
        _native_mix(project, output_path, options)
        return {'output': str(output_path), 'native': True}
    preset = _preset(options)
    output_path = Path(output_path)
    args = [native_cli(), 'export', None, str(output_path), '--codec', preset]
    container = options.get('container')
    if container:
        args += ['--container', container]
    elif os.environ.get('SPLICE_NATIVE_H264') and output_path.suffix.lower() == '.mp4' and preset.startswith(('prores', 'dnxhr')):
        args += ['--container', 'mov']
    if options.get('crf') is not None and preset.startswith(('h264', 'hevc')):
        args += ['--quality', str(int(options['crf']))]
    if options.get('alpha'):
        args += ['--alpha']
    if options.get('timecode') is False:
        args += ['--no-timecode']
    stand_in = bool(os.environ.get('SPLICE_NATIVE_H264')) and (options.get('codec') or 'h264').lower() in ('h264', 'hevc')
    args += colour_space_args(options, stand_in)
    rng = options.get('range')
    if rng:
        args += ['--range', f'{float(rng["start"])!r}:{float(rng["end"])!r}']
    import premiere
    args += ['--media-root', str(premiere.MEDIA_ROOT)]
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / 'project.splice.json'
        path.write_text(json.dumps(_resolved(project)))
        args[2] = str(path)
        result = _run_cancellable(args, cancelled)
    if cancelled is not None and cancelled.is_set():
        raise InterruptedError('Export cancelled')
    if result.returncode == 1:
        message = result.stderr.strip().splitlines()[-1] if result.stderr.strip() else 'refused'
        message = message.removeprefix('splice: ')
        # A project the model refuses on opening is printed "invalid: <message> [<code>]"; the
        # reference raises the message alone.
        refused = re.fullmatch(r'invalid: (.*) \[[a-z0-9.-]+\]', message)
        message = refused.group(1) if refused else message
        # The model words an effects refusal as the editor does when it opens a project
        # (engine.js: "This project file has invalid effects: <message>."); the reference export
        # raises the validator's message alone.
        wrapped = re.fullmatch(r'This project file has invalid effects: (.*)\.', message)
        raise ValueError(wrapped.group(1) if wrapped else message)
    if result.returncode != 0:
        raise RuntimeError(f'splice export failed ({result.returncode}): {result.stderr.strip()}')
    if native_sound():
        _mux_native_mix(project, output_path, options)
    return {'output': str(output_path), 'native': True}


def _decoded(path):
    probe = subprocess.run(['ffprobe', '-v', 'error', '-select_streams', 'v:0', '-show_entries', 'stream=width,height',
                            '-of', 'csv=p=0', str(path)], capture_output=True, text=True, check=True).stdout.strip()
    width, height = (int(v) for v in probe.split(',')[:2])
    raw = subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-i', str(path), '-fps_mode', 'passthrough',
                          '-f', 'rawvideo', '-pix_fmt', 'rgb24', 'pipe:1'], capture_output=True, check=True).stdout
    size = width * height * 3
    return (width, height), [raw[i:i + size] for i in range(0, len(raw) - size + 1, size)]


def _parity(project, output_path, options):
    """Renders `project` with the reference beside the native output and compares them."""
    with tempfile.TemporaryDirectory() as tmp:
        reference = Path(tmp) / ('reference' + Path(output_path).suffix)
        _REFERENCE(copy.deepcopy(project), reference, options=dict(options or {}))
        (our_size, ours), (their_size, theirs) = _decoded(output_path), _decoded(reference)
    if our_size != their_size:
        raise AssertionError(f'parity: native frames are {our_size}, reference frames {their_size}')
    if len(ours) != len(theirs):
        raise AssertionError(f'parity: {len(ours)} native frames, {len(theirs)} reference frames')
    for number, (a, b) in enumerate(zip(ours, theirs)):
        mean = sum(abs(x - y) for x, y in zip(a, b)) / max(1, len(a))
        if mean > PARITY_CODES:
            raise AssertionError(f'parity: frame {number} differs from the reference by {mean:.2f} codes on average')


def render_to_file(project, output_path, *, options=None, progress=None, cancelled=None, heartbeat=None,
                   work_directory=None, report=None, **kwargs):
    if not NATIVE:
        return render_movie.render_to_file(project, output_path, options=options, progress=progress,
                                           cancelled=cancelled, heartbeat=heartbeat,
                                           work_directory=work_directory, report=report, **kwargs)
    ignored = sorted(set(kwargs))
    if ignored:
        raise NotImplementedError(f'native export: {", ".join(ignored)}')
    if progress:
        progress(0.0)
    result = native_render(project, output_path, options, cancelled)
    if os.environ.get('SPLICE_PARITY') == '1':
        _parity(project, output_path, options)
    if progress:
        progress(1.0)
    return result


if NATIVE:
    # Tests that reach the renderer through the module attribute get the same switch.
    render_movie.render_to_file = render_to_file
