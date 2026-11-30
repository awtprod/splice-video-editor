"""Consolidate with handles: one mono Broadcast WAV per source channel per used region.

Every clip's source range, widened by the handles on both sides (cut at the start and end of the
source), is merged with the other clips' ranges of the same source; each merged region becomes
one mono 24-bit BWF per channel at the session rate, its ``bext`` TimeReference set to the region's
original source time (start timecode plus offset), so the DAW shows original timecode and the
mixer can open up every edit by the handle length.
"""
from __future__ import annotations

import math
import os
import re
import subprocess
from dataclasses import dataclass, field
from datetime import datetime
from fractions import Fraction
from pathlib import Path

import splice_platform

from ..cut import InterchangeError
from . import bwf

BITS = 24
#: seconds before a region that ffmpeg seeks to; the region itself is cut by sample count
SEEK_LEAD = 2
EXTRACT_TIMEOUT = 3600


@dataclass
class Region:
    media: object
    first: int                     # session samples from the source's first sample
    length: int
    name: str
    channels: set = field(default_factory=set)
    files: dict = field(default_factory=dict)  # channel -> (url, WAVEDescriptor summary, file name)


def _safe(text: str, limit=60) -> str:
    text = re.sub(r'[\\/:*?"<>|\x00-\x1f]+', '-', text).strip(' .-')
    return text[:limit] or 'sound'


def plan_regions(plan, handle_samples: int) -> list:
    """Merged, handle-widened source ranges per sound, in sound and time order."""
    if handle_samples < 0:
        raise InterchangeError('Handles cannot be negative')
    spans = {}
    for track in plan.tracks:
        for clip in track.clips:
            available = clip.media.samples(plan.rate)
            low = max(0, clip.source - handle_samples)
            high = clip.source + clip.length + handle_samples
            if available is not None:
                high = min(high, available)
            spans.setdefault(id(clip.media), (clip.media, []))[1].append((low, high, clip.channel))
    regions = []
    used_names = set()
    for media, ranges in spans.values():
        ranges.sort()
        merged = []
        for low, high, channel in ranges:
            if merged and low <= merged[-1][1]:
                merged[-1][1] = max(merged[-1][1], high)
                merged[-1][2].add(channel)
            else:
                merged.append([low, high, {channel}])
        for number, (low, high, channels) in enumerate(merged, 1):
            stem = _safe(Path(media.name).stem or media.name)
            name = stem if len(merged) == 1 else f'{stem}_{number:02d}'
            while name.lower() in used_names:
                name += '_'
            used_names.add(name.lower())
            regions.append(Region(media=media, first=low, length=high - low, name=name, channels=set(channels)))
    return regions


def file_name(region, channel) -> str:
    media = region.media
    suffix = f'.A{channel + 1}' if media.channels > 1 else ''
    return f'{region.name}{suffix}.wav'


def time_reference(region, rate: int) -> int:
    """The region's first sample counted from midnight at ``rate`` (BWF TimeReference)."""
    source = region.media.source
    start = source.start if source.timecode_state == 'embedded' else Fraction(0)
    return max(0, math.floor(start * rate + Fraction(1, 2)) + region.first)


def extract(plan, regions, folder: Path, *, url_for=None, progress=None, cancelled=None, when=None) -> list:
    """Write every region's mono BWF files into ``folder``; fills ``region.files``. Returns the
    paths written. ``url_for(path)`` names each file in the AAF (default: its file: URL)."""
    from ..media import file_url
    created = not folder.exists()
    folder.mkdir(parents=True, exist_ok=True)
    written, scratch = [], []
    try:
        _extract(plan, regions, folder, written, scratch, url_for or (lambda path: file_url(str(path))), progress, cancelled,
                 when or datetime.now())
    except BaseException:
        # a failure part way (FFmpeg, cancel, a full disk) leaves none of this run's files behind
        clean_up(written + scratch)
        if created:
            try:
                folder.rmdir()
            except OSError:
                pass
        raise
    return written


def _extract(plan, regions, folder, written, scratch, url_for, progress, cancelled, when):
    total = sum(len(r.channels) for r in regions) or 1
    done = 0
    for region in regions:
        media = region.media
        source = media.source
        if source.local is None or not Path(source.local).is_file():
            raise InterchangeError(f'{media.name}: the source file is not on this machine, so it cannot be consolidated. '
                                   'Relink it, or export a linked AAF.')
        reference = time_reference(region, plan.rate)
        for channel in sorted(region.channels):
            if cancelled is not None and cancelled():
                raise InterchangeError('AAF consolidation was cancelled')
            stream, index = media.channel(channel)
            name = file_name(region, channel)
            target = folder / name
            raw = folder / (name + '.pcm')
            scratch.append(raw)
            _decode(source.local, media.rate, plan.rate, stream, index, region.first, region.length, raw)
            got = raw.stat().st_size // 3
            if got != region.length:
                raw.unlink(missing_ok=True)
                raise InterchangeError(f'{media.name}: FFmpeg returned {got} samples for a {region.length}-sample region')
            description = f'Splice AAF turnover: {media.name} channel {channel + 1}'
            head = bwf.header(1, plan.rate, BITS, region.length,
                              bwf.bext_chunk(description, 'Splice', name[:32], reference, when,
                                             f'A=PCM,F={plan.rate},W={BITS},M=mono,T=Splice consolidate\r\n'))
            written.append(target)
            with open(target, 'wb') as out, open(raw, 'rb') as data:
                out.write(head)
                while chunk := data.read(1 << 20):
                    out.write(chunk)
                if region.length * 3 % 2:
                    out.write(b'\0')
            raw.unlink(missing_ok=True)
            region.files[channel] = (url_for(target), bwf.summary(head), name)
            done += 1
            if progress:
                progress(done / total)


def _decode(path, source_rate, rate, stream, channel, first, length, output: Path):
    """Exactly ``length`` session samples of one source channel from session sample ``first``."""
    start_source = Fraction(first) * source_rate / rate        # in source samples (may be fractional)
    whole = math.floor(start_source)
    # seek to a whole second (exact in FFmpeg's microsecond clock), then cut by sample count
    seek_seconds = max(0, whole // source_rate - SEEK_LEAD)
    seek_samples = seek_seconds * source_rate
    from media_proxy import describe_path
    from media_exec import source_clock
    clock = source_clock(describe_path(path).get('containerStart'), seek_seconds)
    filters = [clock, f'aresample={source_rate}:first_pts=0', f'pan=mono|c0=c{channel}', f'atrim=start_sample={whole - seek_samples}']
    if source_rate != rate:
        filters.append(f'aresample={rate}:resampler=soxr' if _has_soxr() else f'aresample={rate}')
    filters += [f'apad=whole_len={length}', f'atrim=end_sample={length}']
    command = ['ffmpeg', '-copyts', '-nostdin', '-v', 'error', '-y']
    if seek_samples:
        command += ['-ss', str(seek_seconds)]
    command += ['-i', str(path), '-map', f'0:a:{stream}', '-af', ','.join(filters), '-c:a', 'pcm_s24le', '-f', 's24le',
                str(output)]
    try:
        result = splice_platform.run(command, stdin=subprocess.DEVNULL, capture_output=True, timeout=EXTRACT_TIMEOUT)
    except FileNotFoundError:
        raise InterchangeError('FFmpeg is needed to consolidate sound and was not found') from None
    except subprocess.TimeoutExpired:
        raise InterchangeError(f'FFmpeg took longer than {EXTRACT_TIMEOUT} s to read {Path(path).name}') from None
    if result.returncode != 0:
        output.unlink(missing_ok=True)
        message = result.stderr.decode('utf-8', 'replace').strip().splitlines()[-1:] or ['unknown error']
        raise InterchangeError(f'FFmpeg could not read the sound of {Path(path).name}: {message[0][:300]}')


_SOXR = None


def _has_soxr():
    global _SOXR
    if _SOXR is None:
        try:
            result = splice_platform.run(['ffmpeg', '-hide_banner', '-h', 'filter=aresample'], capture_output=True, timeout=20)
            _SOXR = b'soxr' in result.stdout
        except (OSError, subprocess.SubprocessError):
            _SOXR = False
    return _SOXR


def clean_up(paths):
    for path in paths:
        try:
            os.unlink(path)
        except OSError:
            pass
