"""Broadcast WAV (EBU Tech 3285 v1) files for an AAF turnover: PCM ``fmt``, ``bext``, ``data``.

The ``bext`` TimeReference is the file's first sample counted from midnight, which is how Pro Tools,
Fairlight and Nuendo place a file at its original source timecode.
"""
from __future__ import annotations

import struct
from datetime import datetime

BEXT_FIXED = 602
MAX_RIFF = 0xFFFFFFFF


def fmt_chunk(channels: int, rate: int, bits: int) -> bytes:
    block = channels * bits // 8
    body = struct.pack('<HHIIHH', 1, channels, rate, rate * block, block, bits)
    return b'fmt ' + struct.pack('<I', len(body)) + body


def _ascii(text: str, size: int) -> bytes:
    return str(text).encode('ascii', 'replace')[:size].ljust(size, b'\0')


def bext_chunk(description: str, originator: str, reference: str, time_reference: int, when: datetime,
               history: str = '') -> bytes:
    if not 0 <= time_reference < 2 ** 64:
        raise ValueError('The Broadcast WAV time reference must be 0 or more samples after midnight')
    body = (_ascii(description, 256) + _ascii(originator, 32) + _ascii(reference, 32) +
            when.strftime('%Y-%m-%d').encode() + when.strftime('%H:%M:%S').encode() +
            struct.pack('<IIH', time_reference & 0xFFFFFFFF, time_reference >> 32, 1) + bytes(64) +
            bytes(10) + bytes(180))
    assert len(body) == BEXT_FIXED
    body += history.encode('ascii', 'replace')
    if len(body) % 2:
        body += b'\0'
    return b'bext' + struct.pack('<I', len(body)) + body


def header(channels: int, rate: int, bits: int, samples: int, bext: bytes) -> bytes:
    """Everything before the sample data: RIFF/WAVE, ``bext``, ``fmt `` and the ``data`` chunk header."""
    data_size = samples * channels * bits // 8
    fmt = fmt_chunk(channels, rate, bits)
    riff_size = 4 + len(bext) + len(fmt) + 8 + data_size + (data_size & 1)
    if riff_size > MAX_RIFF:
        raise ValueError('A Broadcast WAV region is larger than 4 GB; shorten the handles or the clip')
    return b'RIFF' + struct.pack('<I', riff_size) + b'WAVE' + bext + fmt + b'data' + struct.pack('<I', data_size)


def summary(head: bytes) -> bytes:
    """The AAF WAVEDescriptor Summary: the RIFF header, the ``fmt `` chunk and the ``data`` chunk
    header of the file (the 44-byte form Premiere and Resolve write for 16-byte PCM ``fmt``)."""
    fmt = data = None
    offset = 12
    while offset + 8 <= len(head):
        kind, size = head[offset:offset + 4], struct.unpack('<I', head[offset + 4:offset + 8])[0]
        if kind == b'fmt ' and fmt is None:
            fmt = head[offset:offset + 8 + size]
        elif kind == b'data':
            data = head[offset:offset + 8]
            break
        offset += 8 + size + (size & 1)
    if fmt is None or data is None:
        raise ValueError('The WAV header has no fmt or data chunk')
    return head[:12] + fmt + data


def read_header(path) -> dict:
    """``{'channels', 'rate', 'bits', 'samples', 'summary', 'time_reference'}`` of a PCM WAV file
    (RIFF only; RF64 and compressed WAV are refused)."""
    with open(path, 'rb') as handle:
        head = handle.read(12)
        if head[:4] != b'RIFF' or head[8:12] != b'WAVE':
            raise ValueError(f'{path} is not a RIFF WAVE file')
        fmt = None
        reference = None
        data_size = None
        chunks = bytearray(head)
        for _ in range(64):
            top = handle.read(8)
            if len(top) < 8:
                break
            kind, size = top[:4], struct.unpack('<I', top[4:])[0]
            if kind == b'data':
                data_size = size
                chunks += top
                break
            body = handle.read(size + (size & 1))
            if kind == b'fmt ':
                fmt = struct.unpack('<HHIIHH', body[:16])
                chunks += top + body[:size]
            elif kind == b'bext' and len(body) >= 346:
                low, high = struct.unpack('<II', body[338:346])
                reference = low | high << 32
        if fmt is None or data_size is None:
            raise ValueError(f'{path} has no fmt or data chunk')
        tag, channels, rate, _bytes, block, bits = fmt
        if tag not in (1, 0xFFFE) or not channels or not block:
            raise ValueError(f'{path} is not PCM')
        return {'channels': channels, 'rate': rate, 'bits': bits, 'samples': data_size // block,
                'summary': summary(bytes(chunks)), 'time_reference': reference}
