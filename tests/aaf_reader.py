"""Read an AAF back with pyaaf2 (an independent reader, MIT, test-only) into plain data.

Never imported by Splice itself. ``read(path)`` returns the composition's timecode, picture and
sound tracks; every sound clip carries its record position (from the sequence, transitions
overlapping), its gain, pan and fades, and its whole mob chain resolved through pyaaf2: master
slot, file mob (descriptor, locator), physical mob (start offset, source timecode).
"""
from __future__ import annotations

from fractions import Fraction


def available() -> bool:
    try:
        import aaf2  # noqa: F401
        import olefile  # noqa: F401
    except ImportError:
        return False
    return True


def _value(parameter):
    from aaf2.misc import ConstantValue, VaryingValue
    if isinstance(parameter, ConstantValue):
        return ('constant', Fraction(parameter['Value'].value))
    if isinstance(parameter, VaryingValue):
        # the stored rationals, not pyaaf2's float views of them
        return ('varying', [(Fraction(p['Time'].value), Fraction(p['Value'].value)) for p in parameter.pointlist],
                str(parameter['Interpolation'].value.auid))
    raise AssertionError(f'unexpected parameter {parameter}')


def _chain(clip, content):
    from aaf2.components import SourceClip, Timecode
    master = clip.mob
    master_slot = next(s for s in master.slots if s.slot_id == clip.slot_id)
    reference = master_slot.segment
    if not isinstance(reference, SourceClip):
        reference = next(iter(reference.components))
    file_mob = reference.mob
    file_slot = next(s for s in file_mob.slots if s.slot_id == reference.slot_id)
    file_clip = file_slot.segment
    descriptor = file_mob.descriptor
    physical = file_clip.mob
    physical_slot = next(s for s in physical.slots if s.slot_id == file_clip.slot_id)
    timecode = next((s for s in physical.slots if isinstance(s.segment, Timecode)), None)
    return {
        'master': master.name, 'master_class': type(master).__name__, 'master_slot_rate': Fraction(master_slot.edit_rate),
        'master_start': reference.start, 'master_slot_length': reference.length,
        'master_comments': {tag.name: tag.value for tag in master['UserComments'].value} if 'UserComments' in master else {},
        'file': file_mob.name, 'descriptor': type(descriptor).__name__,
        'locators': [loc['URLString'].value for loc in descriptor['Locator'].value] if 'Locator' in descriptor else [],
        'file_rate': Fraction(file_slot.edit_rate), 'file_length': descriptor['Length'].value,
        'summary': bytes(descriptor['Summary'].value) if 'Summary' in descriptor else None,
        'container': descriptor['ContainerFormat'].value.name if 'ContainerFormat' in descriptor else None,
        'file_physical_track': file_slot['PhysicalTrackNumber'].value if 'PhysicalTrackNumber' in file_slot else None,
        'physical': physical.name, 'physical_descriptor': type(physical.descriptor).__name__,
        'physical_locators': [loc['URLString'].value for loc in physical.descriptor['Locator'].value]
        if 'Locator' in physical.descriptor else [],
        'physical_slot': file_clip.slot_id, 'physical_start': file_clip.start,
        'physical_rate': Fraction(physical_slot.edit_rate),
        'source_timecode': (timecode.segment.start, timecode.segment.fps, timecode.segment.drop,
                            Fraction(timecode.edit_rate)) if timecode else None,
    }


def read(path) -> dict:
    import aaf2
    from aaf2.components import Filler, OperationGroup, Sequence, SourceClip, Timecode, Transition
    with aaf2.open(str(path), 'r') as f:
        header = f.header
        out = {'operational_pattern': str(header['OperationalPattern'].value), 'version': header['Version'].value,
               'tracks': [], 'picture': [], 'timecode': None, 'mobs': {}}
        for mob in f.content.mobs:
            out['mobs'].setdefault(type(mob).__name__, []).append(mob.name)
        compositions = list(f.content.toplevel())
        assert len(compositions) == 1, compositions
        composition = compositions[0]
        out['name'] = composition.name
        out['usage'] = composition['UsageCode'].value
        for slot in composition.slots:
            segment = slot.segment
            rate = Fraction(slot.edit_rate)
            if isinstance(segment, Timecode):
                out['timecode'] = (segment.start, segment.fps, segment.drop, rate, segment.length)
                continue
            components = list(segment.components) if isinstance(segment, Sequence) else [segment]
            track = {'name': slot.name, 'number': slot['PhysicalTrackNumber'].value, 'rate': rate, 'slot': slot.slot_id,
                     'length': segment.length, 'kind': segment.media_kind, 'clips': [], 'transitions': []}
            position, total = 0, 0
            for component in components:
                if isinstance(component, Transition):
                    position -= component.length
                    total -= component.length
                    track['transitions'].append({'at': position, 'length': component.length,
                                                 'cut': component['CutPoint'].value,
                                                 'operation': component['OperationGroup'].value.operation.name})
                    continue
                total += component.length
                if isinstance(component, Filler):
                    position += component.length
                    continue
                gain = pan = None
                inner = component
                while isinstance(inner, OperationGroup):
                    name = inner.operation.name
                    assert len(inner.segments) == 1 and inner.length == component.length
                    value = _value(inner.parameters[0])
                    if name == 'MonoAudioGain':
                        gain = value
                    elif name == 'MonoAudioPan':
                        pan = value
                    else:
                        raise AssertionError(f'unexpected operation {name}')
                    inner = inner.segments[0]
                assert isinstance(inner, SourceClip), inner
                item = {'record': position, 'length': component.length, 'start': inner.start, 'slot': inner.slot_id,
                        'gain': gain, 'pan': pan,
                        'fade_in': inner['FadeInLength'].value if 'FadeInLength' in inner else 0,
                        'fade_out': inner['FadeOutLength'].value if 'FadeOutLength' in inner else 0,
                        'fade_in_type': inner['FadeInType'].value if 'FadeInType' in inner else None,
                        **_chain(inner, f.content)}
                (track['clips']).append(item)
                position += component.length
            assert total == segment.length, (slot.name, total, segment.length)
            (out['tracks'] if segment.media_kind == 'Sound' else out['picture']).append(track)
        return out
