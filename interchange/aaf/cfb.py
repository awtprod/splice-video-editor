"""A Microsoft Compound File Binary (MS-CFB) writer: the structured-storage container AAF lives in.

Version 4 files (4096-byte sectors, 64-byte mini sectors, 4096-byte mini-stream cutoff), the form
AAF calls "AAF 4K": a header sector, the FAT (with DIFAT sectors past 109 FAT sectors), the
directory, the mini FAT, the mini stream and the regular streams. Every storage's children form a
red-black tree in the order MS-CFB 2.6.4 sets (shorter names first, then upper-cased code units).

Only writing is implemented; the test suite reads every file back with an independent parser.
"""
from __future__ import annotations

import struct

SECTOR = 4096
MINI_SECTOR = 64
MINI_CUTOFF = 4096
ENTRIES_PER_SECTOR = SECTOR // 128
FAT_PER_SECTOR = SECTOR // 4
#: FAT sectors the header lists; DIFAT sectors list the rest (files over about 450 MB)
HEADER_DIFAT_SLOTS = 109

FREESECT = 0xFFFFFFFF
ENDOFCHAIN = 0xFFFFFFFE
FATSECT = 0xFFFFFFFD
DIFSECT = 0xFFFFFFFC
NOSTREAM = 0xFFFFFFFF

TYPE_STORAGE, TYPE_STREAM, TYPE_ROOT = 1, 2, 5
RED, BLACK = 0, 1
_FORBIDDEN = set('/\\:!')


class CFBError(ValueError):
    pass


def _check_name(name: str):
    if not name or len(name) > 31 or any(ch in _FORBIDDEN or ord(ch) < 32 for ch in name):
        raise CFBError(f'Structured storage name {name!r} is not valid (1-31 characters, none of / \\ : !)')
    if any(ord(ch) > 0xFFFF for ch in name):
        raise CFBError(f'Structured storage name {name!r} needs characters outside UTF-16 code units')


def sort_key(name: str):
    """MS-CFB 2.6.4: compare the UTF-16 length first, then code units upper-cased."""
    return len(name), tuple(ord(ch.upper()) if len(ch.upper()) == 1 else ord(ch) for ch in name)


class Storage:
    """A directory: named streams (bytes) and child storages, each storage with a CLSID."""

    def __init__(self, name: str = 'Root Entry', clsid: bytes = bytes(16)):
        if len(clsid) != 16:
            raise CFBError('A CLSID is 16 bytes')
        self.name = name
        self.clsid = clsid
        self.children = {}

    def _add(self, name, value):
        _check_name(name)
        key = name.upper()
        if key in self.children:
            raise CFBError(f'{name!r} already exists in storage {self.name!r}')
        self.children[key] = (name, value)
        return value

    def storage(self, name: str, clsid: bytes = bytes(16)) -> 'Storage':
        return self._add(name, Storage(name, clsid))

    def stream(self, name: str, data: bytes):
        self._add(name, bytes(data))


class _Entry:
    __slots__ = ('name', 'kind', 'clsid', 'data', 'left', 'right', 'child', 'color', 'start', 'size')

    def __init__(self, name, kind, clsid=bytes(16), data=b''):
        self.name, self.kind, self.clsid, self.data = name, kind, clsid, data
        self.left = self.right = self.child = NOSTREAM
        self.color = BLACK
        # MS-CFB 2.6.3: a storage's starting sector is all zeroes (streams and the root set their own)
        self.start, self.size = (0 if kind == TYPE_STORAGE else ENDOFCHAIN), 0

    def pack(self) -> bytes:
        encoded = self.name.encode('utf-16-le') + b'\0\0'
        return struct.pack('<64sHBBIII16sIQQIQ', encoded, len(encoded), self.kind, self.color, self.left, self.right,
                           self.child, self.clsid, 0, 0, 0, self.start, self.size)


def _unused_entry() -> bytes:
    return struct.pack('<64sHBBIII16sIQQIQ', b'', 0, 0, RED, NOSTREAM, NOSTREAM, NOSTREAM, bytes(16), 0, 0, 0, 0, 0)


def _tree(entries, ids):
    """Link ``ids`` (sorted) as a balanced binary tree; nodes on an incomplete last level are red,
    which keeps every root-to-leaf path at the same black height. Returns the root id."""
    def depth_of(count):
        depth = 0
        while (1 << depth) - 1 < count:
            depth += 1
        return depth
    total_depth = depth_of(len(ids))
    full = (1 << total_depth) - 1 == len(ids)

    def build(part, level):
        if not part:
            return NOSTREAM
        middle = len(part) // 2
        node = entries[part[middle]]
        node.left = build(part[:middle], level + 1)
        node.right = build(part[middle + 1:], level + 1)
        node.color = RED if (not full and level == total_depth - 1) else BLACK
        return part[middle]
    return build(ids, 0)


def _chain(fat, first, count):
    for index in range(count):
        fat[first + index] = first + index + 1 if index + 1 < count else ENDOFCHAIN


def write(root: Storage, header_clsid: bytes = bytes(16)) -> bytes:
    """The compound file holding ``root`` (its CLSID is the root entry's)."""
    entries = [_Entry('Root Entry', TYPE_ROOT, root.clsid)]

    def walk(storage, index):
        ids = []
        for _key, (name, value) in sorted(storage.children.items(), key=lambda item: sort_key(item[1][0])):
            if isinstance(value, Storage):
                entries.append(_Entry(name, TYPE_STORAGE, value.clsid))
            else:
                entries.append(_Entry(name, TYPE_STREAM, data=value))
            ids.append(len(entries) - 1)
            if isinstance(value, Storage):
                walk(value, ids[-1])
        entries[index].child = _tree(entries, ids)
    walk(root, 0)
    # small streams go to the mini stream, the rest to regular sectors
    mini, minifat = bytearray(), []
    big = []
    for entry in entries:
        if entry.kind != TYPE_STREAM:
            continue
        entry.size = len(entry.data)
        if entry.size == 0:
            entry.start = ENDOFCHAIN
        elif entry.size < MINI_CUTOFF:
            count = -(-entry.size // MINI_SECTOR)
            entry.start = len(minifat)
            minifat.extend(range(entry.start + 1, entry.start + count))
            minifat.append(ENDOFCHAIN)
            mini += entry.data + bytes(count * MINI_SECTOR - entry.size)
        else:
            big.append(entry)
    dir_sectors = -(-len(entries) // ENTRIES_PER_SECTOR)
    minifat_sectors = -(-len(minifat) * 4 // SECTOR)
    mini_sectors = -(-len(mini) // SECTOR)
    big_sectors = sum(-(-e.size // SECTOR) for e in big)
    data_sectors = dir_sectors + minifat_sectors + mini_sectors + big_sectors
    fat_sectors, difat_sectors = 1, 0
    while True:
        need = -(-(data_sectors + fat_sectors + difat_sectors) // FAT_PER_SECTOR)
        need_difat = max(0, -(-(need - HEADER_DIFAT_SLOTS) // (FAT_PER_SECTOR - 1)))
        if (need, need_difat) == (fat_sectors, difat_sectors):
            break
        fat_sectors, difat_sectors = need, need_difat
    total = fat_sectors + difat_sectors + data_sectors
    fat = [FREESECT] * (fat_sectors * FAT_PER_SECTOR)
    position = 0
    fat_ids = list(range(position, position + fat_sectors))
    for sector in fat_ids:
        fat[sector] = FATSECT
    position += fat_sectors
    difat_ids = list(range(position, position + difat_sectors))
    for sector in difat_ids:
        fat[sector] = DIFSECT
    position += difat_sectors
    dir_start = position
    _chain(fat, position, dir_sectors)
    position += dir_sectors
    minifat_start = position if minifat_sectors else ENDOFCHAIN
    _chain(fat, position, minifat_sectors)
    position += minifat_sectors
    if mini_sectors:
        entries[0].start, entries[0].size = position, len(mini)
        _chain(fat, position, mini_sectors)
        position += mini_sectors
    else:
        entries[0].start, entries[0].size = ENDOFCHAIN, 0
    for entry in big:
        count = -(-entry.size // SECTOR)
        entry.start = position
        _chain(fat, position, count)
        position += count
    assert position == total
    # header DIFAT and DIFAT sectors list every FAT sector in order
    head = fat_ids[:HEADER_DIFAT_SLOTS]
    difat_head = head + [FREESECT] * (HEADER_DIFAT_SLOTS - len(head))
    rest = fat_ids[HEADER_DIFAT_SLOTS:]
    out = bytearray()
    out += b'\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1' + header_clsid
    out += struct.pack('<HHHHH6sIIIIIIIII', 0x3E, 4, 0xFFFE, 12, 6, bytes(6), dir_sectors, fat_sectors, dir_start, 0,
                       MINI_CUTOFF, minifat_start, minifat_sectors, difat_ids[0] if difat_ids else ENDOFCHAIN,
                       difat_sectors)
    out += struct.pack(f'<{HEADER_DIFAT_SLOTS}I', *difat_head)
    out += bytes(SECTOR - len(out))
    out += struct.pack(f'<{len(fat)}I', *fat)
    for number, sector in enumerate(difat_ids):
        chunk = rest[number * (FAT_PER_SECTOR - 1):(number + 1) * (FAT_PER_SECTOR - 1)]
        chunk = chunk + [FREESECT] * (FAT_PER_SECTOR - 1 - len(chunk))
        following = difat_ids[number + 1] if number + 1 < len(difat_ids) else ENDOFCHAIN
        out += struct.pack(f'<{FAT_PER_SECTOR}I', *chunk, following)
    directory = b''.join(entry.pack() for entry in entries)
    directory += _unused_entry() * (dir_sectors * ENTRIES_PER_SECTOR - len(entries))
    out += directory
    if minifat_sectors:
        packed = struct.pack(f'<{len(minifat)}I', *minifat)
        out += packed + struct.pack('<I', FREESECT) * ((minifat_sectors * SECTOR - len(packed)) // 4)
    if mini_sectors:
        out += mini + bytes(mini_sectors * SECTOR - len(mini))
    for entry in big:
        out += entry.data + bytes(-entry.size % SECTOR)
    assert len(out) == (total + 1) * SECTOR
    return bytes(out)
