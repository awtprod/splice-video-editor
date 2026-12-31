"""Media and timelines for the AAF tests: counter-signal sound, so every exported sample names the
source sample and channel it came from.

Sample ``n`` of channel ``c`` holds ``(n * 8 + c) mod 2**23`` as 24-bit PCM, so a WAV sample read
back from a consolidated AAF decodes to ``(n mod 2**20, c)``. Everything is generated here (WAV
bytes by hand, camera files by FFmpeg copying that PCM): nothing comes from a real production.
"""
from __future__ import annotations

import struct
import subprocess
from fractions import Fraction
from pathlib import Path

PERIOD = 1 << 20


def counter_pcm(samples: int, channels: int, start: int = 0) -> bytes:
    from array import array
    import sys
    values = array('I', [((n * 8) + c) & 0x7FFFFF for n in range(start, start + samples) for c in range(channels)])
    if sys.byteorder == 'big':
        values.byteswap()
    raw = values.tobytes()
    out = bytearray(len(values) * 3)
    out[0::3], out[1::3], out[2::3] = raw[0::4], raw[1::4], raw[2::4]
    return bytes(out)


def decode(sample: bytes):
    """``(source sample mod 2**20, channel)`` of one 24-bit counter sample."""
    value = int.from_bytes(sample, 'little') & 0x7FFFFF
    return value >> 3, value & 7


def write_wav(path: Path, seconds: float, rate: int = 48000, channels: int = 2, time_reference: int | None = None):
    """A 24-bit PCM WAV of the counter signal, with a bext TimeReference when given."""
    samples = int(seconds * rate)
    data = counter_pcm(samples, channels)
    chunks = b''
    if time_reference is not None:
        body = bytes(256) + b'fixture'.ljust(32, b'\0') + bytes(32) + b'2026-01-01' + b'00:00:00' + \
            struct.pack('<IIH', time_reference & 0xFFFFFFFF, time_reference >> 32, 1) + bytes(64 + 10 + 180)
        chunks += b'bext' + struct.pack('<I', len(body)) + body
    fmt = struct.pack('<HHIIHH', 1, channels, rate, rate * channels * 3, channels * 3, 24)
    chunks += b'fmt ' + struct.pack('<I', len(fmt)) + fmt + b'data' + struct.pack('<I', len(data)) + data
    if len(data) % 2:
        chunks += b'\0'
    path.write_bytes(b'RIFF' + struct.pack('<I', 4 + len(chunks)) + b'WAVE' + chunks)
    return path


def write_camera(path: Path, seconds: float, rate: Fraction, timecode: str, channels: int = 2, sample_rate: int = 48000):
    """A tiny picture file whose sound is the counter signal (24-bit PCM, copied unchanged)."""
    wav = path.with_suffix('.src.wav')
    write_wav(wav, seconds, sample_rate, channels)
    subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-y', '-f', 'lavfi', '-i',
                    f'testsrc=size=64x36:rate={rate.numerator}/{rate.denominator}', '-i', str(wav), '-t', str(seconds),
                    '-map', '0:v', '-map', '1:a', '-c:v', 'mpeg4', '-q:v', '12', '-c:a', 'pcm_s24le',
                    '-timecode', timecode, str(path)], check=True, timeout=120)
    wav.unlink()
    return path


def seconds(frames, rate) -> float:
    return float(Fraction(frames) / Fraction(rate))


def media_item(identity, path: Path, kind, seconds_long, **extra):
    return {'id': identity, 'name': extra.pop('name', path.name), 'src': '', 'type': kind, 'duration': seconds_long,
            'path': path.name, 'sourcePath': str(path), **extra}


def clip(identity, media, start, length, source_in, rate, track=-1, kind='audio', **extra):
    """Frames at the sequence ``rate`` for record times; ``source_in`` in seconds."""
    return {'id': identity, 'mediaId': media, 'type': kind, 'track': track, 'start': seconds(start, rate),
            'duration': seconds(start + length, rate) - seconds(start, rate), 'in': source_in, 'title': '',
            'volume': 100, 'transition': 'none', **extra}


def project(name, rate, media, clips, **extra):
    return {'name': name, 'width': 1920, 'height': 1080, 'fps': float(Fraction(rate)), 'media': media, 'clips': clips,
            **extra}
