"""AAF for sound post (Pro Tools, Fairlight, Nuendo), in the Python standard library only.

``cfb`` writes the Compound File Binary container, ``objects`` the AAF object model in it,
``plan`` turns a Splice cut into mono tracks of sample-exact clips, ``writer`` makes the Edit
Protocol mob chains, ``bwf`` and ``consolidate`` write Broadcast WAVs with handles.

Two deliveries:

* :func:`linked` - an AAF whose clips point at the original camera and sound files;
* :func:`consolidated` - one mono BWF per channel per used region, with handles and the original
  source time in ``bext``, and an AAF that points at those WAVs (what most mixers ask for).

Verified by reading every file back with pyaaf2 and olefile in the test suite (test-only tools,
never imported here). Not yet opened in Pro Tools.
"""
from __future__ import annotations

import uuid
from pathlib import Path

from . import bwf, consolidate as _consolidate, plan as _plan, writer
from ..cut import InterchangeError

DEFAULT_HANDLE_SECONDS = 2
MAX_HANDLE_SECONDS = 60
#: what an AAF turnover never carries, whatever the clip (each also appears per clip where it applies)
GENERAL_LOSSES = (
    'Clip and track effects (EQ, compressor, gate, de-noise) and master-bus processing are not in the AAF; '
    'the mixer rebuilds them, or deliver stems for reference.',
    'Speed changes, reverse and speed ramps are not carried for sound: such clips are written forward at normal '
    'speed from their In point (listed per clip); render them to WAV first if they must play as edited.',
    'Clip and track names, original file names (as master clip comments) and source timecode are carried; Splice '
    'markers, stems, 5.1 routing, mute and solo are not.',
)


def options_from(raw) -> dict:
    """Validated AAF options: ``sampleRate`` (48000/96000), ``handleFrames``, ``aafFades``:
    'transition' (default: a dissolve to silence, as Media Composer and Premiere write fades) or
    'gain' (in the clip-gain envelope). 'clip' (SourceClip fade properties) is a hidden legacy mode:
    no other application was seen to write or read them."""
    raw = raw if isinstance(raw, dict) else {}
    rate = raw.get('sampleRate', 48000)
    if rate not in _plan.SAMPLE_RATES:
        raise InterchangeError('The AAF sample rate is 48000 or 96000 Hz')
    fades = raw.get('fades', 'transition')
    if fades not in _plan.FADE_MODES:
        raise InterchangeError('AAF fades are "transition" (a dissolve to silence) or "gain" (in the clip-gain envelope)')
    handles = raw.get('handleFrames')
    if handles is not None and (type(handles) is not int or handles < 0):
        raise InterchangeError('AAF handles are a whole number of frames, 0 or more')
    return {'sampleRate': rate, 'aafFades': fades, 'handleFrames': handles}


def build_plan(project, options, cut=None):
    aaf = options_from(options.get('aaf'))
    return _plan.build(project, {**options, 'sampleRate': aaf['sampleRate'], 'aafFades': aaf['aafFades']}, cut=cut), aaf


def _wav_headers(plan):
    headers = {}
    for media in plan.media:
        local = media.source.local
        headers[media.key] = None
        if media.wav and local is not None and Path(local).is_file():
            try:
                headers[media.key] = bwf.read_header(local)
            except (OSError, ValueError):
                headers[media.key] = None
    return headers


def _report(plan, mode, extra=()):
    cut = plan.cut
    for line in GENERAL_LOSSES:
        cut.report.add('AAF', line)
    headers = _wav_headers(plan) if mode == 'linked' else {}
    if mode == 'linked':
        others = sorted({m.name for m in plan.media if headers.get(m.key) is None})
        if others:
            shown = ', '.join(others[:8]) + (f' and {len(others) - 8} more' if len(others) > 8 else '')
            cut.report.add('AAF', f'Linked AAF: {shown} {"is not a" if len(others) == 1 else "are not"} readable WAV '
                                  'file(s) on this machine; Pro Tools links WAV/AIFF sound only, so export a consolidated '
                                  'AAF for camera files.')
    markers = _marker_loss(cut)
    if markers:
        cut.report.add('AAF', markers)
    for line in extra:
        cut.report.add('AAF', line)
    return headers


def _marker_loss(cut):
    """The markers of this cut, by count and name: Splice writes no AAF markers (DescriptiveMarker
    in an EventMobSlot), so the report names what the mixer will not see."""
    sequence = list(cut.markers)
    clip = [marker for event in cut.events for marker in event.markers]
    if not sequence and not clip:
        return ''
    parts = [f'{len(sequence)} sequence marker{"" if len(sequence) == 1 else "s"}'] if sequence else []
    if clip:
        parts.append(f'{len(clip)} clip marker{"" if len(clip) == 1 else "s"}')
    names = [marker.name for marker in [*sequence, *clip]]
    shown = ', '.join(f'"{name[:60]}"' for name in names[:8]) + (f' and {len(names) - 8} more' if len(names) > 8 else '')
    return (f'Markers: {" and ".join(parts)} ({shown}) {"is" if len(names) == 1 else "are"} not in the AAF. '
            'Send an EDL (locators) or FCP 7 XML with it to pass them on.')


def linked(project, options, cut=None):
    """``(aaf bytes, plan)`` for an AAF that links the original files."""
    plan, _aaf = build_plan(project, options, cut=cut)
    headers = _report(plan, 'linked')
    if not plan.tracks:
        plan.cut.report.add('AAF', 'The timeline has no enabled sound to put in the AAF.')
    data = writer.write(plan, sources=writer.link_sources(plan, headers), seed=uuid.uuid4())
    return data, plan


def consolidated(project, options, folder: Path, *, media_folder: str, picture=None, progress=None, cancelled=None,
                 cut=None):
    """Consolidate with handles into ``folder``: ``media_folder``/ holds the BWFs. Returns
    ``(aaf bytes, plan, [wav paths])``; WAV locators are relative (``<media_folder>/<name>.wav``),
    the way an AAF and its media folder travel together."""
    plan, aaf = build_plan(project, options, cut=cut)
    handles = aaf['handleFrames']
    if handles is None:
        handles = round(DEFAULT_HANDLE_SECONDS * plan.cut.rate)
    if handles > MAX_HANDLE_SECONDS * plan.cut.rate:
        raise InterchangeError(f'AAF handles are at most {MAX_HANDLE_SECONDS} s')
    handle_samples = plan.sample(handles)
    regions = _consolidate.plan_regions(plan, handle_samples)
    target = Path(folder) / media_folder
    written = []
    try:
        written = _consolidate.extract(plan, regions, target, progress=progress, cancelled=cancelled,
                                       url_for=lambda path: f'{_quote(media_folder)}/{_quote(path.name)}')
        _report(plan, 'consolidated', [
            f'Consolidated with {handles} frames ({handles / float(plan.cut.rate):.2f} s) of handles where the source has '
            f'them: {len(written)} mono 24-bit Broadcast WAV files at {plan.rate} Hz in {media_folder}/, each with the '
            'original source time in its bext TimeReference.'])
        data = writer.write(plan, sources=writer.consolidated_sources(plan, regions), picture=picture, seed=uuid.uuid4())
    except BaseException:
        _consolidate.clean_up(written)
        raise
    return data, plan, written


def _quote(name: str) -> str:
    from urllib.parse import quote
    return quote(name, safe='')
