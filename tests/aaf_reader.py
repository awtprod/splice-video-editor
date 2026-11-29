"""Read an AAF back with pyaaf2 (an independent reader, MIT, test-only) into plain data.

Never imported by Splice itself. ``read(path)`` returns the composition's timecode, picture and
sound tracks; every sound clip carries its record position (from the sequence, transitions
overlapping), its gain, pan and fades, and its whole mob chain resolved through pyaaf2: master
slot, file mob (descriptor, locator), physical mob (start offset, source timecode).
"""
from __future__ import annotations

from fractions import Fraction


# Operation and parameter AUIDs as Pro Tools 23.12, Media Composer 23.12, Premiere 23.5 and Resolve
# write them (read from their AAF files; AAF Edit Protocol 12.17-12.19).
OPERATION_GAIN = '9d2ea894-0968-11d3-8a38-0050040ef7d2'
OPERATION_PAN = '9d2ea893-0968-11d3-8a38-0050040ef7d2'
OPERATION_DISSOLVE = '0c3bea41-fc05-11d2-8a29-0050040ef7d2'
PARAMETER_AMPLITUDE = 'e4962321-2267-11d3-8a4c-0050040ef7d2'
PARAMETER_PAN = 'e4962322-2267-11d3-8a4c-0050040ef7d2'
PARAMETER_LEVEL = 'e4962320-2267-11d3-8a4c-0050040ef7d2'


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
        'file': file_mob.name, 'descriptor': type(descriptor).__name__, 'file_mob_id': bytes(file_mob.mob_id.bytes_le),
        'file_slots': len(list(file_mob.slots)),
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
        out['mob_ids'] = []
        for mob in f.content.mobs:
            out['mobs'].setdefault(type(mob).__name__, []).append(mob.name)
            out['mob_ids'].append(bytes(mob.mob_id.bytes_le))
        dictionary = f.dictionary
        out['operation_defs'] = {str(d.auid): (d.name, d['NumberInputs'].value,
                                               [str(getattr(x, 'auid', x)) for x in d['ParametersDefined'].value]
                                               if 'ParametersDefined' in d else [])
                                 for d in (dictionary['OperationDefinitions'].value if 'OperationDefinitions' in dictionary else [])}
        out['parameter_defs'] = {str(d.auid): d.name for d in
                                 (dictionary['ParameterDefinitions'].value if 'ParameterDefinitions' in dictionary else [])}
        out['picture_containers'] = [m.descriptor['ContainerFormat'].value.name for m in f.content.mobs
                                     if type(m).__name__ == 'SourceMob' and type(m.descriptor).__name__ == 'CDCIDescriptor'
                                     and 'ContainerFormat' in m.descriptor]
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
            track_pan = None
            if isinstance(segment, OperationGroup):      # track-based pan wraps the whole sequence
                assert segment.operation.name == 'MonoAudioPan', segment.operation.name
                assert str(segment.parameters[0]['Definition'].value) == PARAMETER_PAN
                track_pan = _value(segment.parameters[0])
                assert len(segment.segments) == 1 and segment.segments[0].length == segment.length
                segment = segment.segments[0]
            components = list(segment.components) if isinstance(segment, Sequence) else [segment]
            track = {'name': slot.name, 'number': slot['PhysicalTrackNumber'].value, 'rate': rate, 'slot': slot.slot_id,
                     'length': segment.length, 'kind': segment.media_kind, 'clips': [], 'transitions': [], 'pan': track_pan}
            position, total = 0, 0
            pending_fade_in = None
            for index, component in enumerate(components):
                if isinstance(component, Transition):
                    before = components[index - 1] if index else None
                    after = components[index + 1] if index + 1 < len(components) else None
                    assert before is not None and after is not None, 'a Transition never starts or ends a sequence'
                    assert component.length <= before.length and component.length <= after.length
                    kind = ('fade_in' if isinstance(before, Filler) else 'fade_out' if isinstance(after, Filler) else 'crossfade')
                    assert not (isinstance(before, Filler) and isinstance(after, Filler)), 'a dissolve between two fillers'
                    group = component['OperationGroup'].value
                    position -= component.length
                    total -= component.length
                    track['transitions'].append({'at': position, 'length': component.length, 'kind': kind,
                                                 'cut': component['CutPoint'].value,
                                                 'operation': group.operation.name,
                                                 'operation_auid': str(group.operation.auid),
                                                 'data_definition': str(component['DataDefinition'].value.auid),
                                                 'group_data_definition': str(group['DataDefinition'].value.auid),
                                                 'group_length': group.length,
                                                 'parameters': [str(p['Definition'].value) for p in group.parameters]
                                                 if 'Parameters' in group else [],
                                                 'inputs': len(group.segments) if 'InputSegments' in group else 0})
                    if kind == 'fade_in':
                        pending_fade_in = component.length
                    elif kind == 'fade_out':
                        track['clips'][-1]['fade_out'] = component.length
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
                    definition = str(inner.parameters[0]['Definition'].value)
                    operation = str(inner.operation.auid)
                    if name == 'MonoAudioGain':
                        # the AUIDs every reference file uses (Pro Tools, Media Composer, Premiere, Resolve)
                        assert (operation, definition) == (OPERATION_GAIN, PARAMETER_AMPLITUDE), (operation, definition)
                        gain = value
                    elif name == 'MonoAudioPan':
                        assert (operation, definition) == (OPERATION_PAN, PARAMETER_PAN), (operation, definition)
                        pan = value
                    else:
                        raise AssertionError(f'unexpected operation {name}')
                    inner = inner.segments[0]
                assert isinstance(inner, SourceClip), inner
                item = {'record': position, 'length': component.length, 'start': inner.start, 'slot': inner.slot_id,
                        'gain': gain, 'pan': pan,
                        # fades: the transitions against Filler either side
                        'fade_in': pending_fade_in or 0, 'fade_out': 0,
                        # SourceClip fade properties (the legacy 'clip' mode only)
                        'fade_in_property': inner['FadeInLength'].value if 'FadeInLength' in inner else None,
                        'fade_out_property': inner['FadeOutLength'].value if 'FadeOutLength' in inner else None,
                        'fade_in_type': inner['FadeInType'].value if 'FadeInType' in inner else None,
                        **_chain(inner, f.content)}
                pending_fade_in = None
                (track['clips']).append(item)
                position += component.length
            assert total == segment.length, (slot.name, total, segment.length)
            (out['tracks'] if segment.media_kind == 'Sound' else out['picture']).append(track)
        return out


def transition_signatures(path) -> set:
    """How a file lays out its sound transitions, as comparable tuples: ``(kind, cut point rule,
    operation AUID, Transition data definition, group length == transition length, group inputs,
    neighbouring Filler at least as long)``. Walks only composition sequences, so it reads files
    from other applications too (their other effects are ignored)."""
    import aaf2
    from aaf2.components import Filler, Sequence, Transition
    out = set()
    with aaf2.open(str(path), 'r') as f:
        for mob in f.content.toplevel():
            for slot in mob.slots:
                segment = slot.segment
                while not isinstance(segment, Sequence) and 'InputSegments' in segment and len(segment.segments) == 1:
                    segment = segment.segments[0]
                if not isinstance(segment, Sequence):
                    continue
                components = list(segment.components)
                for index, component in enumerate(components):
                    if not isinstance(component, Transition):
                        continue
                    before, after = components[index - 1], components[index + 1]
                    kind = 'fade_in' if isinstance(before, Filler) else 'fade_out' if isinstance(after, Filler) else 'crossfade'
                    if kind == 'crossfade':
                        continue
                    filler = before if kind == 'fade_in' else after
                    cut = component['CutPoint'].value
                    group = component['OperationGroup'].value
                    out.add((kind, 'zero' if cut == 0 else 'length' if cut == component.length else 'other',
                             str(group.operation.auid), str(component['DataDefinition'].value.auid),
                             group.length == component.length, len(group.segments) if 'InputSegments' in group else 0,
                             filler.length >= component.length))
    return out

