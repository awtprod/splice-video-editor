"""From a Splice cut to an audio turnover plan: mono tracks of sample-exact clip placements.

Every sound a clip plays becomes one clip per source channel on a mono track, the way Pro Tools,
Fairlight and Nuendo take an AAF from picture editorial: a stereo source is two mono tracks
(``A1 L``, ``A1 R``), a 5.1 source six. Times are samples at the session rate, counted from the
export's first frame: a frame edge ``f`` is sample ``round(f * rate / fps)``, so butted clips stay
butted at 29.97 too, where a frame is not a whole number of samples.

Clip level, clip keyframes, track level and track volume automation multiply into one clip-gain
envelope (track automation can only travel as clip-gain breakpoints). Fades are dissolves to
silence (a Mono Audio Dissolve Transition against Filler, as Media Composer and Premiere write them
and AS-01 7.10.1 describes a fade), or part of the envelope when asked; a fade that cannot be a
transition (it meets a crossfade, or the clip's two fades overlap) goes into the envelope. Splice
crossfades between butted clips become AAF transitions. Pan that is the same for a whole track is
the track's pan (AS-01 12.18.3); pan that changes from clip to clip stays on the clips. Whatever an
AAF cannot carry is listed in the report, clip by clip.
"""
from __future__ import annotations

import copy
import math
from dataclasses import dataclass, field
from fractions import Fraction
from pathlib import Path

from ..cut import Cut, Event, InterchangeError, build_cut
from ..media import base_name

SAMPLE_RATES = (48000, 96000)
MAX_NESTING = 4
LAYOUT_LABELS = {1: ('',), 2: ('L', 'R'), 6: ('L', 'R', 'C', 'LFE', 'Ls', 'Rs')}
MAX_LEVEL = 4.0     # +12 dB; Splice itself stops at 200 % (+6 dB) per stage
#: how fades travel: 'transition' (default), 'gain' (the clip-gain envelope) or 'clip' (legacy, hidden:
#: SourceClip FadeInLength/FadeOutLength, which no other application was seen to write or read)
FADE_MODES = ('transition', 'gain', 'clip')
#: the clip-gain envelope follows Splice's own level to within this (dB), where it is above -60 dB
ENVELOPE_TOLERANCE_DB = 0.02
MAX_ENVELOPE_POINTS = 2000
#: SMPTE 320M Assignment B: six-channel sound is numbered 1-6 (L R C LFE Ls Rs), AS-01 7.8
SURROUND_TRACK_NUMBERS = (1, 2, 3, 4, 5, 6)


@dataclass
class Media:
    """One source sound: a source file and the audio streams a clip plays from it."""
    key: tuple
    source: object                 # interchange.media.Source
    streams: list                  # [(audio stream index, channel count)]
    rate: int                      # the file's sample rate
    name: str
    wav: bool = False

    @property
    def channels(self) -> int:
        return sum(count for _stream, count in self.streams)

    def channel(self, number: int):
        """``(audio stream index, channel within the stream)`` of channel ``number`` (0-based)."""
        for stream, count in self.streams:
            if number < count:
                return stream, number
            number -= count
        raise IndexError(number)

    def label(self, number: int) -> str:
        labels = LAYOUT_LABELS.get(self.channels)
        return labels[number] if labels else str(number + 1)

    def samples(self, rate: int) -> int | None:
        """The source's length in samples at ``rate``, when known."""
        duration = self.source.duration
        return math.floor(duration * rate) if duration and duration > 0 else None


@dataclass
class Clip:
    event: Event
    media: Media
    channel: int                   # channel of ``media`` (0-based)
    record: int                    # session samples from the export's first frame
    length: int
    source: int                    # session samples from the source file's first sample
    name: str
    fade_in: int = 0               # samples; a Transition, or SourceClip fade properties ('clip' mode)
    fade_out: int = 0
    envelope: list = field(default_factory=list)   # [(sample offset in the clip, linear level)]
    pan: list = field(default_factory=list)        # [(sample offset, 0 left .. 1 right)] mono sources only
    crossfade: tuple | None = None                 # (transition length, cut point) with the clip before


@dataclass
class Track:
    number: int                    # 1-based, the AAF physical track number
    name: str
    clips: list
    pan: float | None = None       # the track's constant pan (0 left .. 1 right) when every clip shares it


@dataclass
class Plan:
    cut: Cut
    rate: int
    tracks: list
    media: list
    length: int                    # session samples of the exported range
    fade_mode: str = 'transition'

    @property
    def fades_as_gain(self) -> bool:
        return self.fade_mode == 'gain'

    def sample(self, frame) -> int:
        """Session sample at sequence frame ``frame`` (a whole or fractional frame count)."""
        return math.floor(Fraction(frame) * self.rate / self.cut.rate + Fraction(1, 2))


def _note(cut, message):
    cut.report.add('AAF', message)


# -- nested sequences and multicam, flattened to their source clips -----------------------------

def flatten(project: dict, notes: list) -> dict:
    """A copy of ``project`` whose nested-sequence and multicam sound is plain clips of source media."""
    project = copy.deepcopy(project)
    for _depth in range(MAX_NESTING):
        if not _flatten_nested_once(project, notes):
            break
    if any(isinstance(m, dict) and m.get('multicam') for m in project.get('media') or []):
        from render_movie import _expand_editorial_clips
        try:
            expanded = _expand_editorial_clips(project)
        except ValueError as error:
            raise InterchangeError(f'Multicam clips could not be flattened for the AAF: {error}') from None
        multicam_ids = {m.get('id') for m in project['media'] if isinstance(m, dict) and m.get('multicam')}
        count = sum(1 for c in project['clips'] if isinstance(c, dict) and c.get('mediaId') in multicam_ids)
        if count:
            notes.append(f'{count} multicam clip{"s" if count != 1 else ""} flattened to the angles they play; '
                         'multicam sound that plays all angles arrives on the "MC sound" tracks.')
        project = expanded
    return project


def _flatten_nested_once(project, notes) -> bool:
    media = [m for m in project.get('media') or [] if isinstance(m, dict)]
    nested = {m.get('id'): m for m in media if isinstance(m.get('nestedProject'), dict)}
    if not nested:
        return False
    clips = [c for c in project.get('clips') or [] if isinstance(c, dict)]
    audio_tracks = [int(c.get('track', -1)) for c in clips if c.get('type') == 'audio' and isinstance(c.get('track'), (int, float))]
    base = max([abs(t) for t in audio_tracks if t < 0], default=0)
    kept, changed = [], False
    child_tracks = {}
    for clip in clips:
        item = nested.get(clip.get('mediaId'))
        if item is None or clip.get('type') == 'title':
            kept.append(clip)
            continue
        changed = True
        child = item['nestedProject']
        label = str(item.get('name') or 'Nested sequence')[:80]
        if clip.get('enabled') is False or clip.get('disabled') is True or (clip.get('type') == 'video' and clip.get('embeddedAudio') is False):
            continue
        speed = float(clip.get('speed') or 1)
        if abs(speed - 1) > 1e-9 or clip.get('reverse') or (clip.get('keyframes') or {}).get('speed'):
            notes.append(f'{label}: a nested sequence played at another speed or reversed is not flattened into the AAF; '
                         'render it to a file and place that instead.')
            continue
        lost = [name for name, present in (('volume keyframes', bool((clip.get('keyframes') or {}).get('volume'))),
                                           ('fades', bool(clip.get('fadeIn') or clip.get('fadeOut'))),
                                           ('pan', bool(clip.get('pan'))), ('audio effects', bool(clip.get('audioFx'))))
                if present]
        start, offset, duration = float(clip.get('start') or 0), float(clip.get('in') or 0), float(clip.get('duration') or 0)
        level = float(clip.get('volume', 100)) / 100
        child_media = {m.get('id'): m for m in child.get('media') or [] if isinstance(m, dict)}
        count = 0
        for inner in child.get('clips') or []:
            if not isinstance(inner, dict) or inner.get('type') not in ('audio', 'video'):
                continue
            if inner.get('type') == 'video' and inner.get('embeddedAudio') is False:
                continue
            if inner.get('enabled') is False or inner.get('disabled') is True:
                continue
            i_start, i_dur = float(inner.get('start') or 0), float(inner.get('duration') or 0)
            lo, hi = max(i_start, offset), min(i_start + i_dur, offset + duration)
            if hi <= lo + 1e-9:
                continue
            out = copy.deepcopy(inner)
            out['id'] = f"{clip.get('id')}/{inner.get('id')}"
            out['type'] = 'audio'
            out.pop('linkGroup', None)
            key = (clip.get('mediaId'), int(inner.get('track', -1)), inner.get('type'))
            if key not in child_tracks:
                child_tracks[key] = -(base + len(child_tracks) + 1)
            out['track'] = child_tracks[key]
            inner_speed = float(inner.get('speed') or 1)
            out['in'] = float(inner.get('in') or 0) + (lo - i_start) * inner_speed
            out['start'] = start + (lo - offset)
            out['duration'] = hi - lo
            out['volume'] = float(inner.get('volume', 100)) * level
            if lo > i_start + 1e-9:
                out.pop('fadeIn', None)
                out['transition'] = 'none'
            if hi < i_start + i_dur - 1e-9:
                out.pop('fadeOut', None)
            if (lo > i_start + 1e-9 or hi < i_start + i_dur - 1e-9) and (out.get('keyframes') or {}).get('volume'):
                # the window keeps the level the child plays at its edges: points are interpolated there
                out['keyframes'] = _window_volume(out['keyframes']['volume'], lo - i_start, hi - lo, label)
            new_id = _copy_child_media(project, item.get('id'), child_media, inner.get('mediaId'))
            if new_id is None:
                continue
            out['mediaId'] = new_id
            kept.append(out)
            count += 1
        notes.append(f'{label}: nested sequence flattened to {count} source clip{"s" if count != 1 else ""} on their own tracks'
                     + (f'; its {", ".join(lost)} on the nested clip are not carried' if lost else '') + '; the nested '
                     'sequence\'s own track mixer is not carried.')
    project['clips'] = kept
    if not changed:
        return False
    used = {c.get('mediaId') for c in kept}
    project['media'] = [m for m in project['media'] if not (isinstance(m, dict) and m.get('id') in nested and m.get('id') not in used)]
    return True


def _window_volume(points, offset, length, label):
    """Volume keyframes of the child clip seen through the window ``offset .. offset + length``
    (clip seconds), with points at both window edges carrying the level played there."""
    from render_movie import _slice_keyframes
    try:
        sliced = _slice_keyframes({'volume': [p for p in points if isinstance(p, dict)]}, offset, length)
    except ValueError as error:
        raise InterchangeError(f'{label}: the volume keyframes of a clip in the nested sequence are invalid ({error})') from None
    return {'volume': sliced.get('volume') or []}


def _copy_child_media(project, nest_id, child_media, media_id, seen=None):
    """Copy a child sequence's media item into ``project`` as ``<nest>/<id>``, with the media it
    references (multicam angles, the parent of a subclip) copied and remapped the same way.
    Returns the new id, or None when the child has no such item."""
    source = child_media.get(media_id)
    if source is None:
        return None
    new_id = f'{nest_id}/{media_id}'
    seen = set() if seen is None else seen
    if new_id in seen or any(isinstance(m, dict) and m.get('id') == new_id for m in project['media']):
        return new_id
    seen.add(new_id)
    copied = copy.deepcopy(source)
    copied['id'] = new_id
    project['media'].append(copied)
    multicam = copied.get('multicam')
    if isinstance(multicam, dict) and isinstance(multicam.get('angles'), list):
        for angle in multicam['angles']:
            if isinstance(angle, dict) and angle.get('mediaId') in child_media:
                angle['mediaId'] = _copy_child_media(project, nest_id, child_media, angle['mediaId'], seen)
    if copied.get('parentMediaId') in child_media:
        copied['parentMediaId'] = _copy_child_media(project, nest_id, child_media, copied['parentMediaId'], seen)
    return new_id


# -- the plan -----------------------------------------------------------------------------------

def _interp(points, at, default):
    if not points:
        return default
    if at <= points[0][0]:
        return points[0][1]
    for (t0, v0), (t1, v1) in zip(points, points[1:]):
        if at <= t1:
            return v1 if t1 == t0 else v0 + (v1 - v0) * (at - t0) / (t1 - t0)
    return points[-1][1]


def _track_mix(cut, track):
    mix = cut.track_mix.get(str(track))
    return mix if isinstance(mix, dict) else {}


def _keys(points, offset_seconds, rate):
    out = []
    for point in points or []:
        if isinstance(point, dict):
            try:
                time, value = float(point.get('time')), float(point.get('value'))
            except (TypeError, ValueError):
                continue
            if math.isfinite(time) and math.isfinite(value):
                out.append((math.floor((Fraction(repr(time)) - offset_seconds) * rate + Fraction(1, 2)), value))
    return sorted(out)


def _channels(cut, event: Event, media_cache: dict, rate_hint: int):
    source = event.source
    streams = [(int(s.get('index', n)), int(s.get('channels') or 0)) for n, s in enumerate(source.audio_streams)]
    streams = [(index, count) for index, count in streams if count > 0]
    if not streams:
        streams = [(0, 2 if source.has_audio else 0)]
    if event.audio_stream is not None:
        chosen = [s for s in streams if s[0] == event.audio_stream]
        streams = chosen or streams[:1]
    key = (source.id, tuple(streams))
    if key not in media_cache:
        path = source.path or ''
        media_cache[key] = Media(key=key, source=source, streams=streams, rate=source.audio_rate or rate_hint,
                                 name=source.name, wav=Path(base_name(path)).suffix.lower() in ('.wav', '.bwf'))
    media = media_cache[key]
    total = media.channels
    mapping = event.channel_map
    if total >= 2 and mapping == 'left':
        return media, [0]
    if total >= 2 and mapping == 'right':
        return media, [1]
    if total == 2 and mapping == 'swap':
        return media, [1, 0]
    if mapping == 'mono' and total >= 2:
        _note(cut, f'{cut.label(event)}: its mono fold-down is not carried; the AAF carries the {total} source channels.')
    return media, list(range(total))


def _needs_flattening(project) -> bool:
    return any(isinstance(m, dict) and (isinstance(m.get('nestedProject'), dict) or m.get('multicam'))
               for m in project.get('media') or [])


def build(project: dict, options: dict | None = None, cut: Cut | None = None) -> Plan:
    """The cut (with nested and multicam sound flattened) and its audio turnover plan. ``cut``,
    the timeline's own cut, is reused when there is nothing to flatten."""
    options = dict(options or {})
    rate = options.get('sampleRate', 48000)
    if rate not in SAMPLE_RATES:
        raise InterchangeError('The AAF session sample rate is 48 kHz or 96 kHz')
    if not isinstance(project, dict) or not isinstance(project.get('media'), list) or not isinstance(project.get('clips'), list):
        raise InterchangeError('Invalid project')
    notes = []
    if cut is None or _needs_flattening(project):
        cut = build_cut(flatten(project, notes), options)
    for note in notes:
        _note(cut, note)
    fade_mode = options.get('aafFades') or 'transition'
    if fade_mode not in FADE_MODES:
        raise InterchangeError('AAF fades are "transition" (a dissolve to silence) or "gain" (in the clip-gain envelope)')
    plan = Plan(cut=cut, rate=rate, tracks=[], media=[], length=0, fade_mode=fade_mode)
    plan.length = plan.sample(cut.frames)
    origin = Fraction(cut.range_start) / cut.rate
    media_cache = {}
    groups = {}
    for event in cut.events:
        sound = event.kind == 'audio' or (event.kind == 'video' and event.embedded_audio)
        if not sound or event.source is None or event.source.still:
            continue
        if event.kind == 'audio' and not event.source.has_audio:
            _note(cut, f'{cut.label(event)}: its source has no sound; not in the AAF.')
            continue
        if not event.enabled:
            _note(cut, f'{cut.label(event)}: disabled in Splice, so it is left out of the AAF.')
            continue
        media, channels = _channels(cut, event, media_cache, rate)
        if not channels:
            continue
        label = cut.label(event)
        if event.speed != 1 or event.reverse:
            what = ' and '.join(filter(None, [f'speed {float(event.speed):g}x' if event.speed != 1 else '',
                                              'reverse' if event.reverse else '']))
            _note(cut, f'{label}: {what} is not carried by AAF sound; the clip is written forward at normal speed from '
                       'its In point. Render it to a WAV and place that if it must play as edited.')
        mix = _track_mix(cut, event.track)
        group = ('audio', -event.track) if event.kind == 'audio' else ('picture', event.track)
        groups.setdefault(group, []).append((event, media, channels, mix))
        record = plan.sample(event.record_in)
        length = plan.sample(event.record_out) - record
        exact = event.sound_in if event.sound_in is not None else event.source_in
        if exact != event.source_in and not getattr(plan, '_exact_noted', False):
            plan._exact_noted = True
            _note(cut, 'Sound starts at each clip\'s exact In point, to the sample: the frame snapping listed above for '
                       'the timeline formats does not apply to the AAF.')
        source = math.floor(exact * rate + Fraction(1, 2))
        available = media.samples(rate)
        if available is not None and source + length > available:
            short = source + length - max(source, available)
            _note(cut, f'{label}: the clip runs {short / rate:.3f} s past the end of its source; the AAF clip stops '
                       'where the source ends (silence after it).')
            length = max(0, available - source)
        if length <= 0:
            _note(cut, f'{label}: no source sound under the clip; not in the AAF.')
            groups[group].pop()
            continue
        event._aaf = dict(record=record, length=length, source=source, media=media, channels=channels)
    numbered = []
    for (kind, number), entries in sorted(groups.items(), key=lambda item: (item[0][0] != 'audio', item[0][1])):
        if not entries:
            continue
        width = max(len(channels) for _e, _m, channels, _mx in entries)
        mix = entries[0][3]
        stem = str(mix.get('stem') or '').strip()
        base = ('MC sound' if number == 64 else f'A{number}') if kind == 'audio' else f'V{number} sound'
        if stem:
            base = f'{base} {stem}'
        for lane in range(width):
            clips = []
            for event, media, channels, mix in entries:
                if lane >= len(channels):
                    continue
                info = event._aaf
                clips.append(Clip(event=event, media=media, channel=channels[lane], record=info['record'],
                                  length=info['length'], source=info['source'], name=event.name or media.name))
            channel_label = entries[0][1].label(entries[0][2][lane]) if width > 1 else ''
            labels = {LAYOUT_LABELS.get(len(ch), ('',) * len(ch))[lane] if lane < len(ch) and len(ch) in LAYOUT_LABELS
                      else str(lane + 1) for _e, _m, ch, _mx in entries if lane < len(ch)}
            if width > 1:
                channel_label = labels.pop() if len(labels) == 1 else str(lane + 1)
            surround = width == 6 and all(len(ch) == 6 for _e, _m, ch, _mx in entries)
            numbered.append((f'{base} {channel_label}'.strip(), sorted(clips, key=lambda c: c.record), kind, number,
                             SURROUND_TRACK_NUMBERS[lane] if surround else None))
    for index, (name, clips, kind, number, surround) in enumerate(numbered, 1):
        track = Track(number=surround or index, name=name, clips=clips)
        _crossfades(plan, track)
        for position, clip in enumerate(clips):
            following = clips[position + 1] if position + 1 < len(clips) else None
            _levels(plan, clip, origin, tail_crossfade=following is not None and following.crossfade is not None)
        _track_pan(plan, track)
        plan.tracks.append(track)
    plan.media = list(media_cache.values())
    _track_notes(plan)
    return plan


def _crossfades(plan: Plan, track: Track):
    cut = plan.cut
    previous = None
    for clip in track.clips:
        transition = clip.event.transition
        if transition is not None and transition.kind in ('dissolve', 'fade', 'wipe'):
            begin = clip.event.record_in - transition.before
            length = plan.sample(begin + transition.frames) - plan.sample(begin)
            cut_point = clip.record - plan.sample(begin)
            available = previous.media.samples(plan.rate) if previous is not None else None
            butted = previous is not None and previous.record + previous.length == clip.record
            fits = butted and 0 <= cut_point <= length and clip.source - cut_point >= 0 and (
                available is None or previous.source + previous.length + (length - cut_point) <= available) and \
                length <= clip.length + cut_point and length <= previous.length + (length - cut_point)
            if fits:
                previous.length += length - cut_point
                clip.record -= cut_point
                clip.source -= cut_point
                clip.length += cut_point
                clip.crossfade = (length, cut_point)
            elif not butted:
                inside = max(0, length - cut_point)
                clip.fade_in = max(clip.fade_in, min(inside, clip.length))
                _note(cut, f'{cut.label(clip.event)}: its sound transition follows silence and is written as a '
                           f'{inside / plan.rate:.3f} s fade-in.')
            else:
                _note(cut, f'{cut.label(clip.event)}: its crossfade needs source sound beyond the clips\' media; '
                           'written as a cut.')
        previous = clip


def _refined(level, marks, limit=MAX_ENVELOPE_POINTS):
    """``[(at, level(at))]`` at ``marks`` and wherever else a straight line between two points would
    stray more than ENVELOPE_TOLERANCE_DB from ``level`` (products of ramps, a fade over keys)."""
    points = sorted(marks)
    out = [(points[0], level(points[0]))]

    def close(line, true):
        if abs(line - true) <= 1e-4:
            return True
        return line > 0 and true > 0 and abs(20 * math.log10(line / true)) <= ENVELOPE_TOLERANCE_DB

    def fill(a, va, b, vb, depth):
        if b - a >= 4 and depth < 16 and len(out) < limit:
            probes = [a + (b - a) * k // 4 for k in (1, 2, 3)]
            if not all(close(va + (vb - va) * (t - a) / (b - a), level(t)) for t in probes):
                mid = probes[1]
                vm = level(mid)
                fill(a, va, mid, vm, depth + 1)
                fill(mid, vm, b, vb, depth + 1)
                return
        out.append((b, vb))

    for a, b in zip(points, points[1:]):
        fill(a, out[-1][1], b, level(b), 0)
    return out


def _levels(plan: Plan, clip: Clip, origin: Fraction, tail_crossfade=False):
    """The clip-gain envelope (clip level and keys x track level and automation), fades and pan."""
    cut, event, rate = plan.cut, clip.event, plan.rate
    fade_in = plan.sample(event.record_in + event.fade_in) - plan.sample(event.record_in) if event.fade_in else 0
    fade_out = plan.sample(event.record_out) - plan.sample(event.record_out - event.fade_out) if event.fade_out else 0
    clip.fade_in = max(clip.fade_in, min(fade_in, clip.length))
    clip.fade_out = min(fade_out, clip.length)
    clip_keys = [(plan.sample(event.record_in + frame) - clip.record, value / 100)
                 for frame, value in event.keyframes.get('volume') or []]
    mix = _track_mix(cut, event.track)
    track_points = [(position - clip.record, value / 100) for position, value in
                    _keys((mix.get('keyframes') or {}).get('volume'), origin, rate)]
    try:
        track_gain = min(200.0, max(0.0, float(mix.get('gain', 100)))) / 100
    except (TypeError, ValueError):
        track_gain = 1.0
    # fades the envelope carries: all of them in 'gain' mode; in 'transition' mode those that cannot
    # be a dissolve to silence (the edge is a crossfade, or the two fades overlap)
    gain_in = gain_out = 0
    if plan.fade_mode == 'gain':
        gain_in, gain_out = clip.fade_in, clip.fade_out
    elif plan.fade_mode == 'transition':
        reasons = []
        if clip.fade_in and clip.crossfade is not None:
            gain_in = clip.fade_in
            reasons.append('its fade-in starts under a crossfade')
        if clip.fade_out and tail_crossfade:
            gain_out = clip.fade_out
            reasons.append('its fade-out ends under a crossfade')
        if (clip.fade_in - gain_in) + (clip.fade_out - gain_out) > clip.length:
            gain_in, gain_out = clip.fade_in, clip.fade_out
            reasons.append('its fade-in and fade-out overlap')
        if reasons:
            _note(cut, f'{cut.label(event)}: {" and ".join(reasons)}, so the fade is written into the clip gain '
                       '(breakpoints) instead of as a transition.')
    length = clip.length
    # Splice fades from the clip's own cut: under a crossfade the clip reaches past it (the lead-in
    # of an incoming clip, the tail of an outgoing one), silent there once it has a fade on that edge
    first = plan.sample(event.record_in) - clip.record
    last = plan.sample(event.record_out) - clip.record

    def level(at):
        value = _interp(clip_keys, at, event.volume / 100) * _interp(track_points, at, track_gain)
        # Splice's fade: the lower of the fade-in and fade-out ramps (linear amplitude)
        ramp = 1.0
        if gain_in and at < first + gain_in:
            ramp = min(ramp, max(0, at - first) / gain_in)
        if gain_out and at > last - gain_out:
            ramp = min(ramp, max(0, last - at) / gain_out)
        return min(MAX_LEVEL, max(0.0, value * ramp))

    marks = {0, length}
    marks.update(t for t, _v in clip_keys if 0 < t < length)
    marks.update(t for t, _v in track_points if 0 < t < length)
    if gain_in:
        marks.update(t for t in (first, first + gain_in) if 0 < t < length)
    if gain_out:
        marks.update(t for t in (last - gain_out, last) if 0 < t < length)
    if gain_in and gain_out and gain_in + gain_out > last - first:
        crossing = first + gain_in * (last - first) // (gain_in + gain_out)
        marks.update(t for t in (crossing, crossing + 1) if 0 < t < length)
    clip.envelope = _refined(level, marks)
    if gain_in:
        clip.fade_in = 0
    if gain_out:
        clip.fade_out = 0
    # pan: mono sources only (a stereo or 5.1 source arrives as hard-assigned mono tracks)
    if clip.media.channels == 1 or event.channel_map in ('left', 'right'):
        try:
            track_pan = float(mix.get('pan', 0))
        except (TypeError, ValueError):
            track_pan = 0.0
        pan_keys = _keys((mix.get('keyframes') or {}).get('pan'), origin, rate)
        points = sorted({0, clip.length, *(t - clip.record for t, _v in pan_keys if 0 < t - clip.record < clip.length)})
        local = [(t - clip.record, v) for t, v in pan_keys]
        values = [(at, min(1.0, max(0.0, (max(-100.0, min(100.0, event.pan + _interp(local, at, track_pan))) + 100) / 200)))
                  for at in points]
        if any(abs(v - .5) > 1e-9 for _a, v in values):
            clip.pan = values
            if event.pan and (track_pan or pan_keys):
                _note(cut, f'{cut.label(event)}: clip pan and track pan are added into one AAF pan.')


def _track_pan(plan: Plan, track: Track):
    """A pan shared by every clip of the track (constant, the same value) becomes the track's pan,
    as AS-01 12.18.3 asks; a pan that moves or differs from clip to clip stays on the clips."""
    values = set()
    for clip in track.clips:
        pans = {round(value, 9) for _at, value in clip.pan} if clip.pan else {0.5}
        values.add(next(iter(pans)) if len(pans) == 1 else None)
    if not any(clip.pan for clip in track.clips):
        return
    if len(values) == 1 and None not in values:
        track.pan = float(next(iter(track.clips[0].pan))[1])
        for clip in track.clips:
            clip.pan = []
        return
    _note(plan.cut, f'Track {track.name}: its pan moves or differs from clip to clip, so it is written on each clip (AS-01 '
                    'asks for track pan; a DAW that reads only track pan centres these clips).')


def _track_notes(plan: Plan):
    cut = plan.cut
    for key, mix in cut.track_mix.items():
        if not isinstance(mix, dict):
            continue
        name = f'A{abs(int(key))}' if str(key).lstrip('-').isdigit() and int(key) < 0 else f'V{key} sound'
        if (mix.get('keyframes') or {}).get('volume') or mix.get('gain', 100) != 100:
            _note(cut, f'Track {name}: its level and volume automation are written into each clip\'s gain '
                       '(AAF clip-gain breakpoints); the DAW track faders stay at 0 dB.')
        if mix.get('mute'):
            _note(cut, f'Track {name} is muted in Splice; its clips are in the AAF (mute the track in the DAW if wanted).')
        if mix.get('solo'):
            _note(cut, f'Track {name} is soloed in Splice; solo is not carried.')
        if mix.get('pan') or (mix.get('keyframes') or {}).get('pan'):
            _note(cut, f'Track {name}: track pan is written as clip pan on mono sources only; stereo and 5.1 sources '
                       'arrive as mono tracks hard-assigned to their channels.')
    stereo = sum(1 for media in plan.media if media.channels == 2)
    surround = sum(1 for media in plan.media if media.channels == 6)
    if stereo:
        _note(cut, 'Stereo sources are written as two mono tracks (L and R); stereo balance (clip pan on a stereo '
                   'source) is not carried.')
    if surround:
        _note(cut, '5.1 sources are written as six mono tracks (L R C LFE Ls Rs, SMPTE order); assign them to a 5.1 '
                   'track in the DAW.')
