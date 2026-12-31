"""AAF objects in structured storage: the "AAF stored format" (AAF Low-Level Container Specification).

Every object is a storage whose CLSID is its class AUID and whose ``properties`` stream lists
``(pid, stored form, size)`` then the values. Strong references are child storages; vectors and
sets of them keep an ``<name> index`` stream. Weak references name the target by its unique key
and by an entry of the root's ``referenced properties`` table (the property path of the target
set). The file's MetaDictionary declares every class, property and type the file uses, with all
their bases and the types those reach, as the AAF SDK does for the baseline.

``Obj(class_name, **properties)`` builds the graph; :func:`write_file` checks it (required
properties present, every weak reference resolving to an object in its target set, unique keys
unique) and returns the bytes.
"""
from __future__ import annotations

import datetime
import struct
import uuid
from fractions import Fraction

from . import baseline, cfb

SF_DATA = 0x82
SF_STRONG = 0x22
SF_STRONG_VECTOR = 0x32
SF_STRONG_SET = 0x3A
SF_WEAK = 0x02
SF_WEAK_VECTOR = 0x12
SF_WEAK_SET = 0x1A
SF_DATA_SET = 0xDA
PROPERTY_VERSION = 0x20
LITTLE_ENDIAN = 0x4C
#: the CFB header CLSID for 4096-byte-sector AAF files (the AAF SDK's "AAF 4K" signature)
AAF_4K_SIGNATURE = '0d010201-0200-0000-060e-2b3403020101'
#: classes the AAF SDK knows without a definition; the meta classes describe themselves
META_CLASSES = ('MetaDefinition', 'ClassDefinition', 'PropertyDefinition', 'MetaDictionary', 'TypeDefinition')


class AAFError(ValueError):
    pass


def auid(text: str) -> bytes:
    """An AUID's stored (GUID little-endian) bytes from its ``xxxxxxxx-xxxx-...`` form."""
    return uuid.UUID(text).bytes_le


class Model:
    """The baseline tables resolved: classes with inherited properties, pids for every property."""

    def __init__(self):
        self.classes = baseline.CLASSES
        self.types = baseline.TYPES
        self.class_by_auid = {v[0]: k for k, v in self.classes.items()}
        self.own = {}        # class -> [(prop name, auid, pid, type, optional, unique)]
        free = 0xFFFF
        for name, (_auid, _parent, _concrete, props) in self.classes.items():
            rows = []
            for prop, pauid, pid, typ, optional, unique in props:
                if pid is None:     # a dynamic pid, as the SDK assigns them (from 0xFFFF down)
                    pid, free = free, free - 1
                rows.append((prop, pauid, pid, typ, optional, unique))
            self.own[name] = rows

    def lineage(self, name):
        chain = []
        while name is not None:
            if name not in self.classes:
                raise AAFError(f'Unknown AAF class {name}')
            chain.append(name)
            name = self.classes[name][1]
        return chain

    def properties(self, name) -> dict:
        found = {}
        for cls in reversed(self.lineage(name)):
            for row in self.own[cls]:
                found[row[0]] = row
        return found

    def is_a(self, name, base) -> bool:
        return base in self.lineage(name)

    def pid(self, cls, prop) -> int:
        return self.properties(cls)[prop][2]

    def unique(self, cls):
        """``(prop name, pid, key type)`` of the class's unique identifier."""
        for row in self.properties(cls).values():
            if row[5]:
                return row[0], row[2], row[3]
        raise AAFError(f'AAF class {cls} has no unique identifier')

    def resolve(self, typ):
        """Follow renames to the underlying type."""
        row = self.types[typ]
        while row[0] == 'rename':
            typ = row[2]
            row = self.types[typ]
        return typ, row


MODEL = Model()


class Obj:
    """One AAF object: a class name and its property values (Python values the type encodes)."""
    __slots__ = ('cls', 'props')

    def __init__(self, cls: str, **props):
        if cls not in MODEL.classes:
            raise AAFError(f'Unknown AAF class {cls}')
        if not MODEL.classes[cls][2]:
            raise AAFError(f'AAF class {cls} is abstract')
        self.cls = cls
        self.props = {}
        for key, value in props.items():
            self[key] = value

    def __setitem__(self, key, value):
        if key not in MODEL.properties(self.cls):
            raise AAFError(f'{self.cls} has no property {key}')
        self.props[key] = value

    def __getitem__(self, key):
        return self.props[key]

    def get(self, key, default=None):
        return self.props.get(key, default)

    def __contains__(self, key):
        return key in self.props


# -- data encoding -----------------------------------------------------------------------------

def _int(row, value):
    size, signed = row[2], row[3]
    if isinstance(value, bool):
        value = int(value)
    if not isinstance(value, int):
        raise AAFError(f'Expected an integer, got {value!r}')
    code = {1: 'b', 2: 'h', 4: 'i', 8: 'q'}[size]
    try:
        return struct.pack('<' + (code if signed else code.upper()), value)
    except struct.error:
        raise AAFError(f'{value} does not fit a {"signed" if signed else "unsigned"} {size * 8}-bit integer') from None


def encode(typ: str, value) -> bytes:
    """The stored bytes of ``value`` as AAF type ``typ`` (little-endian)."""
    typ, row = MODEL.resolve(typ)
    kind = row[0]
    if kind == 'int':
        return _int(row, value)
    if kind == 'enum':
        if isinstance(value, str):
            names = {name: number for number, name in row[3]}
            if value not in names:
                raise AAFError(f'{value!r} is not a {typ} value')
            value = names[value]
        return encode(row[2], int(value))
    if kind == 'extenum':
        return auid(value)
    if kind == 'record':
        if typ == 'AUID':
            return auid(value) if isinstance(value, str) else bytes(value)
        if typ == 'MobIDType':
            if len(value) != 32:
                raise AAFError('A MobID is 32 bytes')
            return bytes(value)
        if typ == 'Rational':
            value = Fraction(value) if not isinstance(value, tuple) else value
            num, den = (value.numerator, value.denominator) if isinstance(value, Fraction) else value
            return struct.pack('<ii', num, den)
        if typ == 'TimeStamp' and isinstance(value, datetime.datetime):
            return struct.pack('<hBBBBBB', value.year, value.month, value.day, value.hour, value.minute, value.second,
                               value.microsecond // 10000)
        members = row[2]
        if isinstance(value, dict):
            value = [value[name] for name, _ in members]
        if len(value) != len(members):
            raise AAFError(f'{typ} has {len(members)} members')
        return b''.join(encode(member_type, part) for (_name, member_type), part in zip(members, value))
    if kind == 'fixed':
        if isinstance(value, (bytes, bytearray)) and MODEL.resolve(row[2])[1][0] == 'int' and MODEL.types[row[2]][2] == 1:
            if len(value) != row[3]:
                raise AAFError(f'{typ} holds {row[3]} bytes')
            return bytes(value)
        if len(value) != row[3]:
            raise AAFError(f'{typ} holds {row[3]} elements')
        return b''.join(encode(row[2], part) for part in value)
    if kind in ('varray', 'set'):
        element = row[2]
        if element == 'aafCharacter':      # a string array: each string null-terminated
            return b''.join(str(part).encode('utf-16-le') + b'\0\0' for part in value)
        if isinstance(value, (bytes, bytearray)) and element == 'aafUInt8':
            return bytes(value)
        return b''.join(encode(element, part) for part in value)
    if kind == 'string':
        if row[2] != 'aafCharacter':
            raise AAFError(f'{typ} strings are not written')
        text = str(value)
        if '\0' in text:
            raise AAFError('AAF strings cannot hold NUL characters')
        return text.encode('utf-16-le', 'surrogatepass') + b'\0\0'
    if kind == 'indirect':
        inner_type, inner = value
        return bytes([LITTLE_ENDIAN]) + auid(MODEL.types[inner_type][1]) + encode(inner_type, inner)
    raise AAFError(f'AAF type {typ} ({kind}) is not written by Splice')


def _form(typ):
    _typ, row = MODEL.resolve(typ)
    kind = row[0]
    if kind == 'strongref':
        return SF_STRONG
    if kind == 'weakref':
        return SF_WEAK
    if kind in ('varray', 'set'):
        element = MODEL.resolve(row[2])[1]
        if element[0] == 'strongref':
            return SF_STRONG_VECTOR if kind == 'varray' else SF_STRONG_SET
        if element[0] == 'weakref':
            return SF_WEAK_VECTOR if kind == 'varray' else SF_WEAK_SET
        if kind == 'set':
            return SF_DATA_SET
    if kind == 'stream':
        raise AAFError('AAF stream properties are not written by Splice')
    return SF_DATA


def _squeeze(name, size):
    if len(name) <= size:
        return name
    half = size // 2
    return name[:half] + '-' + name[len(name) - (size - half - 1):]


def _mangle(name, pid, size=32):
    tag = f'{pid:x}'
    return f'{_squeeze(name, size - len(tag) - 2)}-{tag}'


def _utf16(text):
    return text.encode('utf-16-le') + b'\0\0'


# -- writing -----------------------------------------------------------------------------------

class _Writer:
    def __init__(self):
        self.paths = []          # referenced properties: pid paths
        self.sets = {}           # (pid path) -> {key bytes}
        self.weak = []           # (pid path, key, where) to check after the graph is stored
        self.classes = set()

    def tag(self, path):
        pids = []
        for cls, prop in path:
            pids.append(MODEL.pid(cls, prop))
        pids = tuple(pids)
        if pids not in self.paths:
            self.paths.append(pids)
        return self.paths.index(pids), pids

    def weak_target(self, typ):
        _typ, row = MODEL.resolve(typ)
        target_class, path = row[2], row[3]
        _prop, key_pid, key_type = MODEL.unique(target_class)
        index, pids = self.tag(path)
        return index, pids, key_pid, key_type

    def key_of(self, obj):
        prop, _pid, key_type = MODEL.unique(obj.cls)
        if prop not in obj.props:
            raise AAFError(f'{obj.cls} needs its {prop}')
        return encode(key_type, obj.props[prop])

    def store(self, obj: Obj, storage: cfb.Storage, path: tuple):
        self.classes.add(obj.cls)
        defined = MODEL.properties(obj.cls)
        for prop, row in defined.items():
            if not row[4] and prop not in obj.props and prop != 'ObjClass':
                raise AAFError(f'{obj.cls} is missing its required property {prop}')
        entries = []
        for prop, value in obj.props.items():
            _name, _pauid, pid, typ, _optional, _unique = defined[prop]
            form = _form(typ)
            here = path + (pid,)
            if form == SF_DATA or form == SF_DATA_SET:
                data = encode(typ, value)
            elif form == SF_STRONG:
                if not isinstance(value, Obj):
                    raise AAFError(f'{obj.cls}.{prop} needs an object')
                child = _mangle(prop, pid)
                self.store(value, storage.storage(child, auid(MODEL.classes[value.cls][0])), here)
                data = _utf16(child)
            elif form in (SF_STRONG_VECTOR, SF_STRONG_SET):
                index_name = _mangle(prop, pid, 22)
                items = list(value)
                index = bytearray(struct.pack('<III', len(items), len(items), 0xFFFFFFFF))
                keys = set()
                if form == SF_STRONG_SET:
                    key_pid = None
                    for item in items:
                        _p, item_key_pid, _t = MODEL.unique(item.cls)
                        key_pid = item_key_pid if key_pid is None else key_pid
                    key_size = len(self.key_of(items[0])) if items else 16
                    if key_pid is None:
                        element = MODEL.resolve(MODEL.resolve(typ)[1][2])[1][2]
                        key_pid = MODEL.unique(element)[1]
                    index += struct.pack('<HB', key_pid, key_size)
                for number, item in enumerate(items):
                    if not isinstance(item, Obj):
                        raise AAFError(f'{obj.cls}.{prop} holds objects only')
                    name = f'{index_name}{{{number:x}}}'
                    self.store(item, storage.storage(name, auid(MODEL.classes[item.cls][0])), here)
                    if form == SF_STRONG_SET:
                        key = self.key_of(item)
                        if key in keys:
                            raise AAFError(f'{obj.cls}.{prop} holds two objects with one key')
                        keys.add(key)
                        index += struct.pack('<II', number, 1) + key
                    else:
                        index += struct.pack('<I', number)
                if form == SF_STRONG_SET:
                    self.sets.setdefault(here, set()).update(keys)
                storage.stream(index_name + ' index', bytes(index))
                data = _utf16(index_name)
            elif form == SF_WEAK:
                tag, pids, key_pid, key_type = self.weak_target(typ)
                key = encode(key_type, value)
                self.weak.append((pids, key, f'{obj.cls}.{prop}'))
                data = struct.pack('<HHB', tag, key_pid, len(key)) + key
            elif form in (SF_WEAK_VECTOR, SF_WEAK_SET):
                element = MODEL.resolve(typ)[1][2]
                tag, pids, key_pid, key_type = self.weak_target(element)
                keys = [encode(key_type, item) for item in value]
                for key in keys:
                    self.weak.append((pids, key, f'{obj.cls}.{prop}'))
                index_name = _mangle(prop, pid, 22)
                size = len(keys[0]) if keys else 16
                storage.stream(index_name + ' index', struct.pack('<IHHB', len(keys), tag, key_pid, size) + b''.join(keys))
                data = _utf16(index_name)
            else:  # pragma: no cover - _form covers every stored form
                raise AAFError(f'stored form {form:#x}')
            if len(data) > 0xFFFF:
                raise AAFError(f'{obj.cls}.{prop} is larger than an AAF property can hold (64 KB)')
            entries.append((pid, form, data))
        entries.sort()
        stream = bytearray(struct.pack('<BBH', LITTLE_ENDIAN, PROPERTY_VERSION, len(entries)))
        for pid, form, data in entries:
            stream += struct.pack('<HHH', pid, form, len(data))
        for _pid, _form_, data in entries:
            stream += data
        storage.stream('properties', bytes(stream))


def _type_closure(classes):
    """Classes (with bases) and types reachable from ``classes`` through property types."""
    done_classes, done_types = [], []
    work = list(classes)
    while work:
        cls = work.pop()
        for name in MODEL.lineage(cls):
            if name in done_classes:
                continue
            done_classes.append(name)
            types = [row[3] for row in MODEL.own[name]]
            while types:
                typ = types.pop()
                if typ in done_types:
                    continue
                done_types.append(typ)
                row = MODEL.types[typ]
                kind = row[0]
                if kind in ('enum', 'fixed', 'varray', 'set', 'string', 'rename'):
                    types.append(row[2])
                elif kind == 'record':
                    types.extend(member for _name, member in row[2])
                elif kind in ('strongref', 'weakref'):
                    work.append(row[2])
                    if kind == 'weakref':
                        work.extend(cls_name for cls_name, _prop in row[3] if cls_name != 'Root')
    return done_classes, done_types


TYPE_CLASS = {'int': 'TypeDefinitionInteger', 'enum': 'TypeDefinitionEnumeration', 'record': 'TypeDefinitionRecord',
              'fixed': 'TypeDefinitionFixedArray', 'varray': 'TypeDefinitionVariableArray', 'rename': 'TypeDefinitionRename',
              'string': 'TypeDefinitionString', 'stream': 'TypeDefinitionStream', 'opaque': 'TypeDefinitionOpaque',
              'extenum': 'TypeDefinitionExtendibleEnumeration', 'char': 'TypeDefinitionCharacter',
              'genericchar': 'TypeDefinitionGenericCharacter', 'indirect': 'TypeDefinitionIndirect',
              'set': 'TypeDefinitionSet', 'strongref': 'TypeDefinitionStrongObjectReference',
              'weakref': 'TypeDefinitionWeakObjectReference'}


def _type_definition(name):
    row = MODEL.types[name]
    kind = row[0]
    obj = Obj(TYPE_CLASS[kind], Identification=row[1], Name=name)
    tid = lambda typ: MODEL.types[typ][1]   # noqa: E731
    cid = lambda cls: MODEL.classes[cls][0]  # noqa: E731
    if kind == 'int':
        obj['Size'], obj['IsSigned'] = row[2], row[3]
    elif kind == 'enum':
        obj['ElementType'] = tid(row[2])
        obj['ElementNames'] = [n for _v, n in row[3]]
        obj['ElementValues'] = [v for v, _n in row[3]]
    elif kind == 'extenum':
        obj['ElementNames'] = [n for _a, n in row[2]]
        obj['ElementValues'] = [a for a, _n in row[2]]
    elif kind == 'record':
        obj['MemberTypes'] = [tid(t) for _n, t in row[2]]
        obj['MemberNames'] = [n for n, _t in row[2]]
    elif kind == 'fixed':
        obj['ElementType'], obj['ElementCount'] = tid(row[2]), row[3]
    elif kind in ('varray', 'set', 'string'):
        obj['ElementType'] = tid(row[2])
    elif kind == 'rename':
        obj['RenamedType'] = tid(row[2])
    elif kind == 'strongref':
        obj['ReferencedType'] = cid(row[2])
    elif kind == 'weakref':
        obj['ReferencedType'] = cid(row[2])
        obj['TargetSet'] = [MODEL.properties(cls)[prop][1] for cls, prop in row[3]]
    elif kind == 'genericchar':
        obj['CharacterSize'] = row[2]
    return obj


def _class_definition(name):
    auid_text, parent, concrete, _props = MODEL.classes[name]
    properties = []
    for prop, pauid, pid, typ, optional, unique in MODEL.own[name]:
        p = Obj('PropertyDefinition', Identification=pauid, Name=prop, Type=MODEL.types[typ][1], IsOptional=optional,
                LocalIdentification=pid)
        if unique:
            p['IsUniqueIdentifier'] = True
        properties.append(p)
    obj = Obj('ClassDefinition', Identification=auid_text, Name=name, IsConcrete=concrete,
              ParentClass=MODEL.classes[parent][0] if parent else auid_text)
    if properties:
        obj['Properties'] = properties
    return obj


def _graph_classes(obj, found):
    found.add(obj.cls)
    for value in obj.props.values():
        if isinstance(value, Obj):
            _graph_classes(value, found)
        elif isinstance(value, list):
            for item in value:
                if isinstance(item, Obj):
                    _graph_classes(item, found)
    return found


def write_file(header: Obj) -> bytes:
    """The AAF file (bytes) whose Header object is ``header``."""
    if header.cls != 'Header':
        raise AAFError('An AAF file starts at its Header')
    used = _graph_classes(header, set())
    meta_used = {'MetaDictionary', 'ClassDefinition', 'PropertyDefinition'}
    classes, types = _type_closure(sorted(used | meta_used))
    # the type definitions themselves are objects of TypeDefinition* classes, which reach more types
    for _round in range(4):
        type_classes = {TYPE_CLASS[MODEL.types[t][0]] for t in types}
        more_classes, more_types = _type_closure(sorted(set(classes) | type_classes))
        if set(more_classes) == set(classes) and set(more_types) == set(types):
            break
        classes, types = more_classes, more_types
    classes = sorted(c for c in classes if c != 'Root')
    types = sorted(t for t in types if MODEL.types[t][0] != 'strongref' or MODEL.types[t][2] not in ('Header', 'MetaDictionary')
                   or t not in ('HeaderStrongRefence', 'MetaDictionaryStrongReference'))
    metadict = Obj('MetaDictionary', ClassDefinitions=[_class_definition(c) for c in classes],
                   TypeDefinitions=[_type_definition(t) for t in types])
    writer = _Writer()
    root = cfb.Storage('Root Entry', auid(MODEL.classes['Root'][0]))
    # Root: MetaDictionary (pid 1) then Header (pid 2), as the AAF SDK names them
    entries = []
    for prop, value in (('MetaDictionary', metadict), ('Header', header)):
        pid = MODEL.pid('Root', prop)
        child = f'{prop}-{pid}'
        writer.store(value, root.storage(child, auid(MODEL.classes[value.cls][0])), (pid,))
        entries.append((pid, SF_STRONG, _utf16(child)))
    entries.sort()
    stream = bytearray(struct.pack('<BBH', LITTLE_ENDIAN, PROPERTY_VERSION, len(entries)))
    for pid, form, data in entries:
        stream += struct.pack('<HHH', pid, form, len(data))
    for _pid, _form_, data in entries:
        stream += data
    root.stream('properties', bytes(stream))
    for pids, key, where in writer.weak:
        if key not in writer.sets.get(pids, ()):
            raise AAFError(f'{where} refers to an object the file does not hold')
    table = bytearray(struct.pack('<BHI', LITTLE_ENDIAN, len(writer.paths), sum(len(p) + 1 for p in writer.paths)))
    for pids in writer.paths:
        table += struct.pack(f'<{len(pids) + 1}H', *pids, 0)
    root.stream('referenced properties', bytes(table))
    return cfb.write(root, auid(AAF_4K_SIGNATURE))
