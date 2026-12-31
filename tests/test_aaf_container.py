"""The AAF container and media files, checked without third-party tools (runs everywhere).

A strict MS-CFB reader written here, independent of interchange.aaf.cfb, walks every FAT, DIFAT
and mini-FAT chain, requires each sector to be used exactly once, checks every storage's
red-black tree (colours, black height, MS-CFB name order) and reads every stream back. The AAF
layer is checked through the stored format: property streams, strong-reference indexes and the
referenced-properties table. The Broadcast WAVs are read with the standard ``wave`` module.
"""
from __future__ import annotations

import base64
import os
import random
import shutil
import struct
import sys
import tempfile
import unittest
import wave
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
# the AAF writer under test: the reference, or the native binary with SPLICE_AAF_WRITER set
import aaf_under_test as aaf  # noqa: E402
from aaf_fixtures import clip, media_item, project, write_wav  # noqa: E402
from aaf_under_test import export_timeline  # noqa: E402

cfb, bwf = aaf.cfb_module(), aaf.bwf_module()

FREE, END, FATSECT, DIFSECT = 0xFFFFFFFF, 0xFFFFFFFE, 0xFFFFFFFD, 0xFFFFFFFC


class CFBDefect(AssertionError):
    pass


def _order(name):
    return len(name), [ord(c.upper()) if len(c.upper()) == 1 else ord(c) for c in name]


def read_cfb(data: bytes) -> dict:
    """``{path tuple: bytes}`` for streams and ``{path: clsid}`` for storages, raising CFBDefect on
    anything MS-CFB v4 does not allow."""
    def need(condition, message):
        if not condition:
            raise CFBDefect(message)
    need(data[:8] == b'\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1', 'signature')
    minor, major, order, shift, mini_shift = struct.unpack('<HHHHH', data[24:34])
    need((major, order, shift, mini_shift) == (4, 0xFFFE, 12, 6), 'version 4 header')
    size = 4096
    need(len(data) % size == 0, 'file is not whole sectors')
    (dir_count, fat_count, dir_start, _tx, cutoff, mini_fat_start, mini_fat_count, difat_start,
     difat_count) = struct.unpack('<9I', data[40:76])
    need(cutoff == 4096, 'mini stream cutoff')
    sectors = len(data) // size - 1

    def sector(n):
        need(0 <= n < sectors, f'sector {n} outside the file')
        return data[(n + 1) * size:(n + 2) * size]
    fat_sectors = [n for n in struct.unpack('<109I', data[76:512]) if n != FREE]
    difat_sectors = []
    current = difat_start
    for _ in range(difat_count):
        difat_sectors.append(current)
        entries = struct.unpack('<1024I', sector(current))
        fat_sectors += [n for n in entries[:1023] if n != FREE]
        current = entries[1023]
    need(current == END or difat_count == 0 and difat_start in (END, FREE), 'DIFAT chain end')
    need(len(fat_sectors) == fat_count, f'{len(fat_sectors)} FAT sectors listed, header says {fat_count}')
    fat = []
    for n in fat_sectors:
        fat += struct.unpack('<1024I', sector(n))
    need(len(fat) >= sectors, 'FAT shorter than the file')
    used = {}

    def claim(n, owner):
        need(n not in used, f'sector {n} used by {used.get(n)} and {owner}')
        used[n] = owner

    for n in fat_sectors:
        need(fat[n] == FATSECT, f'FAT sector {n} not marked FATSECT')
        claim(n, 'FAT')
    for n in difat_sectors:
        need(fat[n] == DIFSECT, f'DIFAT sector {n} not marked DIFSECT')
        claim(n, 'DIFAT')

    def chain(start, owner, limit=None):
        out, current = [], start
        while current != END:
            need(current < sectors, f'{owner}: chain leaves the file at {current:#x}')
            claim(current, owner)
            out.append(current)
            current = fat[current]
            need(limit is None or len(out) <= limit, f'{owner}: chain too long')
        return out
    directory = b''.join(sector(n) for n in chain(dir_start, 'directory'))
    need(len(directory) // size == dir_count, 'directory sector count')
    mini_fat = []
    if mini_fat_start != END:
        mini_fat_sectors = chain(mini_fat_start, 'mini FAT')
        need(len(mini_fat_sectors) == mini_fat_count, 'mini FAT sector count')
        for n in mini_fat_sectors:
            mini_fat += struct.unpack('<1024I', sector(n))
    entries = []
    for offset in range(0, len(directory), 128):
        raw = directory[offset:offset + 128]
        length, kind, colour, left, right, child = struct.unpack('<HBBIII', raw[64:80])
        name = raw[:max(0, length - 2)].decode('utf-16-le') if length else ''
        start, stream_size = struct.unpack('<IQ', raw[116:128])
        entries.append(dict(name=name, kind=kind, colour=colour, left=left, right=right, child=child, clsid=raw[80:96],
                            start=start, size=stream_size))
    root = entries[0]
    need(root['kind'] == 5 and root['name'] == 'Root Entry', 'root entry')
    mini_stream = b''
    if root['size']:
        mini_stream = b''.join(sector(n) for n in chain(root['start'], 'mini stream'))[:root['size']]
    mini_used = set()

    def read_stream(entry, path):
        if entry['size'] == 0:
            need(entry['start'] in (END, 0), f'{path}: empty stream start')
            return b''
        if entry['size'] < 4096:
            out, current = b'', entry['start']
            while current != END:
                need(current < len(mini_fat) and current not in mini_used, f'{path}: mini chain at {current}')
                mini_used.add(current)
                out += mini_stream[current * 64:(current + 1) * 64]
                current = mini_fat[current]
            need(len(out) >= entry['size'] > len(out) - 64, f'{path}: mini chain length')
            return out[:entry['size']]
        out = b''.join(sector(n) for n in chain(entry['start'], '/'.join(path)))
        need(len(out) >= entry['size'] > len(out) - size, f'{path}: chain length')
        return out[:entry['size']]
    streams, storages = {}, {(): root['clsid']}
    seen = set()

    def tree(index, path):
        """In-order walk with red-black checks; returns (black height, [names])."""
        if index == 0xFFFFFFFF:
            return 1, []
        need(index not in seen, f'directory entry {index} reached twice')
        seen.add(index)
        entry = entries[index]
        left_height, left_names = tree(entry['left'], path)
        right_height, right_names = tree(entry['right'], path)
        need(left_height == right_height, f'{path}: unequal black height under {entry["name"]}')
        if entry['colour'] == 0:
            for side in (entry['left'], entry['right']):
                need(side == 0xFFFFFFFF or entries[side]['colour'] == 1, f'{path}: red {entry["name"]} has a red child')
        here = path + (entry['name'],)
        if entry['kind'] == 1:
            # MS-CFB 2.6.3: a storage's starting sector location and stream size MUST be zero
            need(entry['start'] == 0 and entry['size'] == 0, f'{here}: storage start sector {entry["start"]:#x}')
            storages[here] = entry['clsid']
            members(entry['child'], here)
        elif entry['kind'] == 2:
            need(entry['child'] == 0xFFFFFFFF, f'{here}: stream with children')
            streams[here] = read_stream(entry, here)
        else:
            raise CFBDefect(f'{here}: entry type {entry["kind"]}')
        return left_height + entry['colour'], left_names + [entry['name']] + right_names

    def members(index, path):
        _height, names = tree(index, path)
        keys = [_order(name) for name in names]
        need(keys == sorted(keys) and len(set(map(str, keys))) == len(keys), f'{path}: children out of MS-CFB order')
    members(root['child'], ())
    for index, entry in enumerate(entries):
        if index and index not in seen:
            need(entry['kind'] == 0, f'unreachable directory entry {index}')
    for n in range(sectors):
        if n not in used:
            need(fat[n] == FREE, f'sector {n} is neither used nor free')
    return {'streams': streams, 'storages': storages, 'header_clsid': data[8:24]}


class Container(unittest.TestCase):
    def test_trees_of_every_shape_read_back_exactly(self):
        rng = random.Random(1)
        for count in (0, 1, 2, 3, 7, 31, 32, 33, 100):
            with self.subTest(children=count):
                root = cfb.Storage('Root Entry', bytes(range(16)))
                expected = {}
                inner = root.storage('Inner', b'\x01' * 16)
                for number in range(count):
                    size = rng.choice([0, 1, 63, 64, 65, 4095, 4096, 4097, 9000])
                    data = bytes(rng.getrandbits(8) for _ in range(size))
                    name = f'S{number}-{rng.randrange(10 ** rng.randrange(1, 6))}'
                    (inner if number % 3 == 0 else root).stream(name, data)
                    expected[('Inner', name) if number % 3 == 0 else (name,)] = data
                parsed = read_cfb(cfb.write(root, b'\x02' * 16))
                self.assertEqual(parsed['streams'], expected)
                self.assertEqual(parsed['storages'][('Inner',)], b'\x01' * 16)
                self.assertEqual(parsed['storages'][()], bytes(range(16)))
                self.assertEqual(parsed['header_clsid'], b'\x02' * 16)

    @unittest.skipUnless(os.environ.get('SPLICE_SLOW_TESTS') == '1', 'about 470 MB and 2 GB of memory: set SPLICE_SLOW_TESTS=1')
    def test_difat_sectors_in_a_file_past_109_fat_sectors(self):
        """A real file whose FAT outgrows the header's 109 slots (over about 456 MB): its DIFAT
        sector lists FAT sectors 110 on, read back by the strict reader and by olefile."""
        root = cfb.Storage()
        big = bytes(range(256)) * (470 * 1024 * 1024 // 256)
        root.stream('big', big)
        inner = root.storage('child')
        small = {f's{n}': bytes([n]) * (100 + n * 97) for n in range(50)}        # mini streams as well
        for name, data in small.items():
            inner.stream(name, data)
        data = cfb.write(root)
        fat_sectors, difat_start, difat_sectors = struct.unpack('<I', data[44:48])[0], *struct.unpack('<II', data[68:76])
        self.assertGreaterEqual(fat_sectors, 110)
        self.assertEqual(difat_sectors, 1)
        self.assertNotEqual(difat_start, END)
        self.assertNotIn(FREE, struct.unpack('<109I', data[76:512]), 'the header lists 109 FAT sectors before the DIFAT')
        parsed = read_cfb(data)
        self.assertEqual(parsed['streams'][('big',)], big)
        self.assertEqual({path[-1]: value for path, value in parsed['streams'].items() if path[0] == 'child'}, small)
        del parsed
        try:
            import olefile
        except ImportError:
            return
        with olefile.OleFileIO(data) as ole:
            self.assertEqual(ole.openstream('big').read(), big)
            self.assertEqual(ole.openstream('child/s49').read(), small['s49'])

    def test_the_reader_catches_a_broken_fat_chain(self):
        root = cfb.Storage()
        root.stream('a', b'x' * 10000)
        root.stream('b', b'y' * 10000)
        data = bytearray(cfb.write(root))
        read_cfb(bytes(data))
        fat_sector = struct.unpack('<I', data[76:80])[0]
        offset = (fat_sector + 1) * 4096
        entries = list(struct.unpack('<1024I', data[offset:offset + 4096]))
        link = next(index for index, value in enumerate(entries) if value not in (FREE, END, FATSECT) and index + 1 == value
                    and index > 2)
        for broken in (END, link, FREE, 10 ** 6):
            entries_copy = list(entries)
            entries_copy[link] = broken
            corrupt = bytearray(data)
            corrupt[offset:offset + 4096] = struct.pack('<1024I', *entries_copy)
            with self.subTest(link=broken), self.assertRaises(CFBDefect):
                read_cfb(bytes(corrupt))

    def test_names_are_checked(self):
        root = cfb.Storage()
        for bad in ('', 'a/b', 'x' * 32, 'a:b', 'c!d'):
            with self.subTest(name=bad), self.assertRaises(cfb.CFBError):
                root.stream(bad, b'')
        root.stream('Same', b'')
        with self.assertRaises(cfb.CFBError):
            root.stream('SAME', b'')


class StoredFormat(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp(prefix='splice-aaf-stored-'))
        self.addCleanup(shutil.rmtree, self.dir, True)
        source = write_wav(self.dir / 'tone.wav', 3, 48000, 2, time_reference=48000 * 3600)
        self.timeline = project('Stored', 25, [media_item('t', source, 'audio', 3, audioStreamDetails=[{'index': 0, 'channels': 2}],
                                                          audioSampleRate=48000, timeReference=48000 * 3600)],
                                [clip('a', 't', 0, 25, 0.5, 25, volume=50), clip('b', 't', 30, 25, 1.5, 25, fadeIn=0.2)])

    def test_aaf_stored_format(self):
        result = export_timeline(self.timeline, {'formats': ['aaf', 'fcpxml']})
        names = [f['name'] for f in result['files']]
        self.assertIn('Stored.aaf', names)
        data = base64.b64decode(next(f for f in result['files'] if f['name'] == 'Stored.aaf')['base64'])
        parsed = read_cfb(data)
        streams = parsed['streams']
        # the AAF 4K file signature (the AAF SDK's), stored as a GUID
        self.assertEqual(parsed['header_clsid'], __import__('uuid').UUID('0d010201-0200-0000-060e-2b3403020101').bytes_le)
        # root: MetaDictionary (pid 1) and Header (pid 2) as strong references
        root = streams[('properties',)]
        self.assertEqual(root[:4], b'\x4c\x20\x02\x00')
        self.assertEqual(struct.unpack('<HHHHHH', root[4:16])[:2], (1, 0x22))
        self.assertIn('MetaDictionary-1'.encode('utf-16-le'), root)
        self.assertIn('Header-2'.encode('utf-16-le'), root)
        # every strong reference set index lists 32-byte MobIDs or 16-byte AUIDs, one per member storage
        for path, data_ in streams.items():
            if path[-1].endswith(' index') and path[-1].startswith('Mobs-1901'):
                count, _next, _last, key_pid, key_size = struct.unpack('<IIIHB', data_[:15])
                self.assertEqual((key_pid, key_size), (0x4401, 32))
                members = [p for p in parsed['storages'] if p[:-1] == path[:-1] and p[-1].startswith('Mobs-1901{')]
                self.assertEqual(count, len(members))
        # the referenced properties table: paths of pids, each ending in 0
        table = streams[('referenced properties',)]
        paths, pids = struct.unpack('<HI', table[1:7])
        values = struct.unpack(f'<{pids}H', table[7:7 + 2 * pids])
        self.assertEqual(values.count(0), paths)
        self.assertIn((2, 0x3b04, 0x2605, 0), [values[i:i + 4] for i in range(len(values) - 3)])   # data definitions
        # every object storage has a properties stream
        for storage in parsed['storages']:
            self.assertIn(storage + ('properties',), streams, storage)

    def test_broadcast_wavs_open_in_the_wave_module(self):
        out = self.dir / 'package'
        data, plan, wavs = aaf.consolidated(self.timeline, {'aaf': {'handleFrames': 5}}, out, media_folder='Audio Files')
        read_cfb(data)
        self.assertEqual(sorted(w.name for w in wavs), ['tone.A1.wav', 'tone.A2.wav'])
        for path in wavs:
            with wave.open(str(path), 'rb') as handle:
                self.assertEqual((handle.getnchannels(), handle.getsampwidth(), handle.getframerate()), (1, 3, 48000))
                # 0.5 s - 5 frames to 1.5 s + 1 s + 5 frames (both clips' regions merge)
                self.assertEqual(handle.getnframes(), 48000 * 2 + 2 * 9600)
            header = bwf.read_header(path)
            self.assertEqual(header['time_reference'], 48000 * 3600 + 48000 // 2 - 9600)
        self.assertTrue(all(line for line in plan.cut.report.by_format['AAF']))

    def test_bwf_header_layout(self):
        when = __import__('datetime').datetime(2026, 11, 29, 12, 30, 5)
        head = bwf.header(1, 48000, 24, 10, bwf.bext_chunk('d', 'Splice', 'ref', 2 ** 33 + 5, when))
        self.assertEqual(head[:4], b'RIFF')
        self.assertEqual(head[12:16], b'bext')
        body = head[20:20 + 602]
        self.assertEqual(body[320:338], b'2026-11-2912:30:05')
        self.assertEqual(struct.unpack('<IIH', body[338:348]), (5, 2, 1))
        # the WAVEDescriptor Summary: RIFF header, fmt and the data chunk header, as Premiere and Resolve write it
        summary = bwf.summary(head)
        self.assertEqual(len(summary), 44)
        self.assertEqual((summary[:4], summary[8:16], summary[36:40]), (b'RIFF', b'WAVEfmt ', b'data'))
        self.assertEqual(struct.unpack('<I', summary[40:44])[0], 30)
        with self.assertRaises(ValueError):
            bwf.bext_chunk('d', 'o', 'r', -1, when)


if __name__ == '__main__':
    unittest.main()
