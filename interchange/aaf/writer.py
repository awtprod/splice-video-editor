"""An audio turnover plan as an AAF file, following the AAF Edit Protocol.

The mob chain for every sound, as Pro Tools and Media Composer expect it:

* one **CompositionMob** (usage TopLevel) with a Timecode slot (the sequence start timecode) and
  one mono **TimelineMobSlot** per audio track, at the session sample rate: a Sequence of
  Filler, SourceClip, OperationGroup (clip gain, pan) and Transition (crossfade) components;
* a **MasterMob** per clip name and sound (per consolidated region when consolidated), one slot
  per source channel;
* a file **SourceMob** per file: a WAVEDescriptor (or SoundDescriptor for a linked non-WAV file)
  with a NetworkLocator;
* a physical **SourceMob** per original source: ImportDescriptor with a NetworkLocator to the
  camera or recorder file, its sound slots and a Timecode slot carrying the source's start
  timecode, so the DAW can show original source timecode for every clip.

Clip gain is the Mono Audio Gain operation's Amplitude (a ConstantValue, or a VaryingValue with
linear control points), pan is Mono Audio Pan (0 left, 1/2 centre, 1 right) on the track, or on the
clip where it differs from clip to clip; crossfades are Mono Audio Dissolve transitions, and so are
fades: a dissolve to Filler, laid out as Media Composer and Premiere write them::

    Filler(n)  Transition(n, CutPoint 0)  <clip>  Transition(m, CutPoint m)  Filler(m)  Filler(gap)...

with no Level parameter (AS-01 12.19.1: linear 0 to 1, Splice's own fade shape). Premiere also writes
a Level VaryingValue, 0 to 0 with log interpolation; that is not copied.
"""
from __future__ import annotations

import datetime
import uuid
from fractions import Fraction

from ..media import base_name
from ..timecode import nominal
from .baseline import DEFINITIONS
from .objects import Obj, write_file

EDIT_PROTOCOL = '0d011201-0100-0000-060e-2b3404010105'
PRODUCT_ID = 'a63c3d1d-71b3-4d0c-9b8c-5f0e8c3b6a11'
UMID_LABEL = bytes([0x06, 0x0A, 0x2B, 0x34, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x0F, 0x00])
ZERO_MOB = bytes(32)

DATA = DEFINITIONS['data']
SOUND, PICTURE, TIMECODE = DATA['DataDef_Sound'], DATA['DataDef_Picture'], DATA['DataDef_Timecode']
OPERATIONS = DEFINITIONS['operation']
GAIN, PAN, DISSOLVE = (OPERATIONS['OperationDef_MonoAudioGain'], OPERATIONS['OperationDef_MonoAudioPan'],
                       OPERATIONS['OperationDef_MonoAudioDissolve'])
PARAMETERS = DEFINITIONS['parameter']
AMPLITUDE, PAN_VALUE, LEVEL = (PARAMETERS['ParameterDef_Amplitude'], PARAMETERS['ParameterDef_Pan'],
                               PARAMETERS['ParameterDef_Level'])
LINEAR = DEFINITIONS['interpolation']['InterpolationDef_Linear']
EXTERNAL = DEFINITIONS['container']['ContainerDef_External']
RATIONAL_TYPE = '03010100-0000-0000-060e-2b3401040101'


def _ratio(value) -> Fraction:
    return Fraction(value).limit_denominator(100000)


class _Builder:
    def __init__(self, plan, seed, when, product_version):
        self.plan, self.seed, self.when = plan, seed, when
        self.version = product_version
        self.mobs = []
        self.used = {'data': set(), 'operation': set(), 'parameter': set(), 'interpolation': set(), 'container': set()}
        self.physical = {}

    # identifiers ---------------------------------------------------------------------------
    def mob_id(self, *parts) -> bytes:
        material = uuid.uuid5(self.seed, '/'.join(str(p) for p in parts))
        return UMID_LABEL + bytes([0x13, 0, 0, 0]) + material.bytes_le

    def mob(self, cls, name, slots, mob_id, **props):
        obj = Obj(cls, MobID=mob_id, Name=name, Slots=slots, LastModified=self.when, CreationTime=self.when, **props)
        self.mobs.append(obj)
        return obj

    def data(self, kind):
        self.used['data'].add(kind)
        return kind

    def slot(self, slot_id, segment, rate, name=None, track=None):
        slot = Obj('TimelineMobSlot', SlotID=slot_id, Segment=segment, EditRate=Fraction(rate), Origin=0)
        if name:
            slot['SlotName'] = name
        if track is not None:
            slot['PhysicalTrackNumber'] = track
        return slot

    def source_clip(self, kind, length, mob=ZERO_MOB, slot=0, start=0):
        return Obj('SourceClip', DataDefinition=self.data(kind), Length=length, SourceID=mob, SourceMobSlotID=slot,
                   StartTime=start)

    def locator(self, url):
        return Obj('NetworkLocator', URLString=url)

    def comments(self, pairs):
        return [Obj('TaggedValue', Name=name, Value=('aafString', str(value))) for name, value in pairs if value]

    # sources ---------------------------------------------------------------------------------
    def physical_mob(self, media, rate):
        """The original camera or recorder file: ImportDescriptor, sound slots and source timecode."""
        key = (media.key, rate)
        if key in self.physical:
            return self.physical[key]
        source = media.source
        name = base_name(source.original_path or source.path or '') or source.name
        length = media.samples(rate) or 0
        slots = [self.slot(number + 1, self.source_clip(SOUND, length), rate, track=number + 1)
                 for number in range(media.channels)]
        tc_rate = source.tc_rate or self.plan.cut.rate
        start = source.tc_frames if source.timecode_state == 'embedded' and source.tc_frames is not None else 0
        frames = int(source.duration * tc_rate) if source.duration else 0
        timecode = Obj('Timecode', DataDefinition=self.data(TIMECODE), Length=frames, Start=start,
                       FPS=nominal(tc_rate), Drop=bool(source.drop))
        slots.append(self.slot(media.channels + 1, timecode, tc_rate, track=1))
        descriptor = Obj('ImportDescriptor')
        if source.path:
            descriptor['Locator'] = [self.locator(_url(source.path))]
        mob = self.mob('SourceMob', name, slots, self.mob_id('physical', *media.key, rate), EssenceDescription=descriptor)
        self.physical[key] = mob
        return mob

    def file_mob(self, name, descriptor, slots, mob_id):
        return self.mob('SourceMob', name, slots, mob_id, EssenceDescription=descriptor)

    def wave_descriptor(self, rate, samples, summary, url):
        self.used['container'].add(EXTERNAL)
        return Obj('WAVEDescriptor', SampleRate=Fraction(rate), Length=samples, Summary=summary, ContainerFormat=EXTERNAL,
                   Locator=[self.locator(url)])

    # composition -----------------------------------------------------------------------------
    def gain(self, clip, segment):
        envelope = clip.envelope
        if not envelope or all(abs(level - 1.0) < 1e-9 for _at, level in envelope):
            return segment
        self.used['operation'].add(GAIN)
        self.used['parameter'].add(AMPLITUDE)
        if len({round(level, 9) for _at, level in envelope}) == 1:
            parameter = Obj('ConstantValue', Definition=AMPLITUDE, Value=('Rational', _ratio(envelope[0][1])))
        else:
            self.used['interpolation'].add(LINEAR)
            parameter = Obj('VaryingValue', Definition=AMPLITUDE, Interpolation=LINEAR, PointList=[
                Obj('ControlPoint', Time=Fraction(at, clip.length), Value=('Rational', _ratio(level)), EditHint='Proportional')
                for at, level in envelope])
        return Obj('OperationGroup', DataDefinition=self.data(SOUND), Length=clip.length, Operation=GAIN,
                   InputSegments=[segment], Parameters=[parameter])

    def pan(self, clip, segment):
        if not clip.pan:
            return segment
        self.used['operation'].add(PAN)
        self.used['parameter'].add(PAN_VALUE)
        if len({round(value, 9) for _at, value in clip.pan}) == 1:
            parameter = Obj('ConstantValue', Definition=PAN_VALUE, Value=('Rational', _ratio(clip.pan[0][1])))
        else:
            self.used['interpolation'].add(LINEAR)
            parameter = Obj('VaryingValue', Definition=PAN_VALUE, Interpolation=LINEAR, PointList=[
                Obj('ControlPoint', Time=Fraction(at, clip.length), Value=('Rational', _ratio(value)), EditHint='Proportional')
                for at, value in clip.pan])
        return Obj('OperationGroup', DataDefinition=self.data(SOUND), Length=clip.length, Operation=PAN,
                   InputSegments=[segment], Parameters=[parameter])

    def transition(self, length, cut_point):
        self.used['operation'].add(DISSOLVE)
        group = Obj('OperationGroup', DataDefinition=self.data(SOUND), Length=length, Operation=DISSOLVE)
        return Obj('Transition', DataDefinition=self.data(SOUND), Length=length, CutPoint=cut_point, OperationGroup=group)

    def filler(self, length):
        return Obj('Filler', DataDefinition=self.data(SOUND), Length=length)

    def track_pan(self, value, segment, length):
        self.used['operation'].add(PAN)
        self.used['parameter'].add(PAN_VALUE)
        return Obj('OperationGroup', DataDefinition=self.data(SOUND), Length=length, Operation=PAN, InputSegments=[segment],
                   Parameters=[Obj('ConstantValue', Definition=PAN_VALUE, Value=('Rational', _ratio(value)))])

    def dictionary(self):
        names = {kind: {auid: name for name, auid in DEFINITIONS[kind].items()} for kind in DEFINITIONS}

        def define(cls, kind, auid, **props):
            return Obj(cls, Identification=auid, Name=names[kind][auid].split('_', 1)[1], **props)
        data = [define('DataDefinition', 'data', auid) for auid in sorted(self.used['data'] | {SOUND})]
        parameters = [define('ParameterDefinition', 'parameter', auid, Type=RATIONAL_TYPE)
                      for auid in sorted(self.used['parameter'] | ({LEVEL} if DISSOLVE in self.used['operation'] else set()))]
        defined = {p['Identification'] for p in parameters}
        params_of = {GAIN: [AMPLITUDE], PAN: [PAN_VALUE], DISSOLVE: [LEVEL]}
        inputs = {GAIN: 1, PAN: 1, DISSOLVE: 2}
        operations = []
        for auid in sorted(self.used['operation']):
            op = define('OperationDefinition', 'operation', auid, DataDefinition=SOUND, NumberInputs=inputs[auid],
                        IsTimeWarp=False, Bypass=1)
            wanted = [p for p in params_of[auid] if p in defined]
            if wanted:
                op['ParametersDefined'] = wanted
            operations.append(op)
        dictionary = Obj('Dictionary', DataDefinitions=data)
        if operations:
            dictionary['OperationDefinitions'] = operations
        if parameters:
            dictionary['ParameterDefinitions'] = parameters
        if self.used['interpolation']:
            dictionary['InterpolationDefinitions'] = [define('InterpolationDefinition', 'interpolation', a)
                                                      for a in sorted(self.used['interpolation'])]
        if self.used['container']:
            dictionary['ContainerDefinitions'] = [define('ContainerDefinition', 'container', a)
                                                  for a in sorted(self.used['container'])]
        return dictionary


def _url(path: str) -> str:
    from urllib.parse import quote
    from ..media import file_url
    try:
        return file_url(path)
    except ValueError:      # a relative path: a relative URI reference, percent-encoded (RFC 3986)
        return quote(path.replace('\\', '/'), safe='/')


def write(plan, *, sources, picture=None, seed=None, when=None, product_version='1.0') -> bytes:
    """The AAF for ``plan``.

    ``sources(clip) -> (master MobID, master slot, StartTime offset)`` is filled in by
    :func:`link_sources` (linked) or :func:`consolidated_sources` (consolidated); it registers the
    master, file and physical mobs on the builder the first time a sound is asked for.
    ``picture``: ``{'name', 'url', 'frames', 'width', 'height'}`` adds a picture guide track
    referencing the reference movie."""
    cut = plan.cut
    when = when or datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None)
    seed = seed or uuid.uuid4()
    builder = _Builder(plan, seed, when, product_version)
    resolve = sources(builder)
    slots = [builder.slot(1, Obj('Timecode', DataDefinition=builder.data(TIMECODE), Length=cut.frames, Start=cut.tc_start,
                                 FPS=nominal(cut.rate), Drop=bool(cut.drop)), cut.rate, name='TC1', track=1)]
    if picture:
        slots.append(builder.slot(len(slots) + 1, Obj('Sequence', DataDefinition=builder.data(PICTURE), Length=picture['frames'],
                                                      Components=[_picture_clip(builder, cut, picture)]),
                                  cut.rate, name='V1', track=1))
    transitions = plan.fade_mode != 'clip'
    for track in plan.tracks:
        components, cursor = [], 0
        for clip in track.clips:
            master, master_slot, offset = resolve(clip)
            fade_in = clip.fade_in if transitions and not clip.crossfade else 0
            if clip.crossfade and components and cursor - clip.crossfade[0] == clip.record:
                components.append(builder.transition(*clip.crossfade))
                cursor -= clip.crossfade[0]
            elif clip.record < cursor:
                raise ValueError(f'AAF track {track.name}: clips overlap at sample {clip.record}')
            else:
                if clip.record > cursor:
                    components.append(builder.filler(clip.record - cursor))
                    cursor = clip.record
                if fade_in:     # a fade-in: a dissolve from silence, over a Filler of its own length
                    components += [builder.filler(fade_in), builder.transition(fade_in, 0)]
            segment = builder.source_clip(SOUND, clip.length, master, master_slot, clip.source - offset)
            if not transitions and clip.fade_in:
                segment['FadeInLength'], segment['FadeInType'] = clip.fade_in, 'FadeLinearAmp'
            if not transitions and clip.fade_out:
                segment['FadeOutLength'], segment['FadeOutType'] = clip.fade_out, 'FadeLinearAmp'
            components.append(builder.pan(clip, builder.gain(clip, segment)))
            cursor += clip.length
            if transitions and clip.fade_out:   # a fade-out: a dissolve to silence
                components += [builder.transition(clip.fade_out, clip.fade_out), builder.filler(clip.fade_out)]
        if cursor < plan.length:
            components.append(builder.filler(plan.length - cursor))
            cursor = plan.length
        sequence = Obj('Sequence', DataDefinition=builder.data(SOUND), Length=cursor, Components=components)
        segment = builder.track_pan(track.pan, sequence, cursor) if track.pan is not None else sequence
        slots.append(builder.slot(len(slots) + 1, segment, plan.rate, name=track.name, track=track.number))
    composition = Obj('CompositionMob', MobID=builder.mob_id('composition', cut.name), Name=cut.name, Slots=slots,
                      LastModified=when, CreationTime=when, UsageCode='0d010102-0101-0700-060e-2b3404010101')
    mobs = [composition] + builder.mobs
    major, minor = (int(part) for part in (product_version.split('.') + ['0'])[:2])
    identification = Obj('Identification', CompanyName='Splice', ProductName='Splice', ProductVersionString=product_version,
                         ProductVersion=(major, minor, 0, 0, 'VersionReleased'), ProductID=PRODUCT_ID, Date=when,
                         Platform='Splice', GenerationAUID=str(uuid.uuid5(seed, 'generation')))
    header = Obj('Header', ByteOrder=0x4949, LastModified=when, Version=(1, 1), ObjectModelVersion=1,
                 OperationalPattern=EDIT_PROTOCOL, IdentificationList=[identification],
                 Content=Obj('ContentStorage', Mobs=mobs), Dictionary=builder.dictionary())
    return write_file(header)


def _picture_clip(builder, cut, picture):
    frames = picture['frames']
    physical = builder.mob('SourceMob', picture['name'], [
        builder.slot(1, builder.source_clip(PICTURE, frames), cut.rate, track=1),
        builder.slot(2, Obj('Timecode', DataDefinition=builder.data(TIMECODE), Length=frames, Start=cut.tc_start,
                            FPS=nominal(cut.rate), Drop=bool(cut.drop)), cut.rate, track=1)],
        builder.mob_id('picture-physical', picture['name']),
        EssenceDescription=Obj('ImportDescriptor', Locator=[builder.locator(picture['url'])]))
    builder.used['container'].add(EXTERNAL)       # AS-01 6.9: a file SourceMob names its container
    descriptor = Obj('CDCIDescriptor', SampleRate=cut.rate, Length=frames, StoredWidth=picture['width'],
                     StoredHeight=picture['height'], FrameLayout='FullFrame', VideoLineMap=[0, 0],
                     ImageAspectRatio=Fraction(picture['width'], picture['height']), ComponentWidth=8,
                     HorizontalSubsampling=2, ContainerFormat=EXTERNAL, Locator=[builder.locator(picture['url'])])
    file_mob = builder.file_mob(picture['name'], descriptor, [
        builder.slot(1, builder.source_clip(PICTURE, frames, physical['MobID'], 1, 0), cut.rate, track=1)],
        builder.mob_id('picture-file', picture['name']))
    master = builder.mob('MasterMob', picture['name'], [
        builder.slot(1, builder.source_clip(PICTURE, frames, file_mob['MobID'], 1, 0), cut.rate, track=1)],
        builder.mob_id('picture-master', picture['name']))
    return builder.source_clip(PICTURE, frames, master['MobID'], 1, 0)


def _tc_label(source):
    return source.timecode if source.timecode_state == 'embedded' and source.timecode else ''


def link_sources(plan, headers):
    """Linked AAF: masters and file mobs that point at the original files.

    ``headers[media.key]`` is :func:`bwf.read_header` of a readable WAV original (else None: the
    file mob gets a SoundDescriptor naming the file). A file with several channels gets one file
    mob per channel, each describing the whole file with its one slot on that channel's track (as
    Resolve writes a 5.1 WAV): AS-01 6.8 lets a master reference only one essence track of a file
    source at a time."""
    def bind(builder):
        masters = {}
        files = {}
        rate = plan.rate

        def file_mob(media, channel):
            if (media.key, channel) in files:
                return files[media.key, channel]
            source = media.source
            header = headers.get(media.key)
            file_rate = header['rate'] if header else media.rate
            physical = builder.physical_mob(media, file_rate)
            length = header['samples'] if header else (media.samples(file_rate) or 0)
            url = _url(source.path) if source.path else ''
            if header and header['channels'] == media.channels:
                descriptor = builder.wave_descriptor(file_rate, length, header['summary'], url)
            else:
                builder.used['container'].add(EXTERNAL)
                descriptor = Obj('SoundDescriptor', SampleRate=Fraction(file_rate), Length=length,
                                 AudioSamplingRate=Fraction(file_rate), Channels=media.channels,
                                 QuantizationBits=(header or {}).get('bits') or 24, ContainerFormat=EXTERNAL)
                if url:
                    descriptor['Locator'] = [builder.locator(url)]
            slots = [builder.slot(1, builder.source_clip(SOUND, length, physical['MobID'], channel + 1, 0), file_rate,
                                  track=channel + 1)]
            mob = builder.file_mob(base_name(source.path or '') or media.name, descriptor, slots,
                                   builder.mob_id('file', *media.key, channel))
            files[media.key, channel] = (mob, file_rate, length)
            return files[media.key, channel]

        def resolve(clip):
            key = (clip.media.key, clip.name)
            if key not in masters:
                slots = []
                for n in range(clip.media.channels):
                    mob, file_rate, length = file_mob(clip.media, n)
                    session_length = int(Fraction(length) * rate / file_rate)
                    slots.append(builder.slot(n + 1, builder.source_clip(SOUND, session_length, mob['MobID'], 1, 0), rate,
                                              track=n + 1))
                source = clip.media.source
                master = builder.mob('MasterMob', clip.name, slots, builder.mob_id('master', *key),
                                     UserComments=builder.comments([('Original file', base_name(source.path or '')),
                                                                    ('Source timecode', _tc_label(source))]) or None)
                if master['UserComments'] is None:
                    del master.props['UserComments']
                masters[key] = master
            return masters[key]['MobID'], clip.channel + 1, 0
        return resolve
    return bind


def consolidated_sources(plan, regions):
    """Consolidated AAF: a master per region; each channel's mono BWF is its own file mob.

    ``regions``: :class:`consolidate.Region` objects (media, first, length, files[channel] =
    (url, header bytes)); every clip lies inside one region of its media."""
    def bind(builder):
        masters = {}

        def master(region):
            if id(region) in masters:
                return masters[id(region)]
            media, rate = region.media, plan.rate
            physical = builder.physical_mob(media, rate)
            slots = []
            for channel in sorted(region.files):
                url, summary, name = region.files[channel]
                descriptor = builder.wave_descriptor(rate, region.length, summary, url)
                file_mob = builder.file_mob(name, descriptor, [builder.slot(
                    1, builder.source_clip(SOUND, region.length, physical['MobID'], channel + 1, region.first), rate,
                    track=1)], builder.mob_id('file', *media.key, region.first, channel))
                slots.append(builder.slot(channel + 1, builder.source_clip(SOUND, region.length, file_mob['MobID'], 1, 0),
                                          rate, track=channel + 1))
            source = media.source
            mob = builder.mob('MasterMob', region.name, slots, builder.mob_id('master', *media.key, region.first),
                              UserComments=builder.comments([('Original file', base_name(source.original_path or source.path or '')),
                                                             ('Source timecode', _tc_label(source))]) or [
                                  Obj('TaggedValue', Name='Original file', Value=('aafString', media.name))])
            masters[id(region)] = mob
            return mob

        def resolve(clip):
            region = next((r for r in regions if r.media is clip.media and r.first <= clip.source and
                           clip.source + clip.length <= r.first + r.length and clip.channel in r.files), None)
            if region is None:
                raise ValueError(f'No consolidated region holds {clip.name} at sample {clip.source}')
            return master(region)['MobID'], clip.channel + 1, region.first
        return resolve
    return bind
