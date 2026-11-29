"""AAF for sound post, read back by independent tools: pyaaf2 (the AAF object model and the mob
chains) and olefile (the Compound File container), both test-only and skipped when missing.

The media are counter signals (tests/aaf_fixtures.py): each consolidated WAV sample names the
source sample and channel it came from, so the tests check clip timing to the sample against the
original files, the handles, the Broadcast WAV TimeReference and the source timecode, all computed
here from the project, not from the writer's own plan.

Run with the pinned tools: ``<venv>/bin/python -m unittest tests.test_aaf_export`` (see
docs/interchange.md, "AAF").
"""
from __future__ import annotations

import math
import os
import re
import shutil
import struct
import sys
import tempfile
import unittest
import wave
from fractions import Fraction
from pathlib import Path
from urllib.parse import unquote, urlsplit

sys.path.insert(0, str(Path(__file__).parent))
import aaf_reader  # noqa: E402
from aaf_fixtures import PERIOD, clip, decode, media_item, project, write_camera, write_wav  # noqa: E402

from interchange import aaf  # noqa: E402
from interchange.api import export_timeline  # noqa: E402
from interchange.cut import InterchangeError  # noqa: E402

HAVE_READERS = aaf_reader.available()
RATES = {'23.976': Fraction(24000, 1001), '24': Fraction(24), '25': Fraction(25), '29.97DF': Fraction(30000, 1001),
         '59.94': Fraction(60000, 1001)}


def label_frames(label: str, fps, drop: bool) -> int:
    """Frames from midnight of a SMPTE 12M timecode label, computed here, not by interchange.timecode:
    drop frame skips frame numbers 0 and 1 (0-3 at 59.94) of every minute but each tenth."""
    hours, minutes, seconds, frames = (int(part) for part in re.split('[:;.]', label))
    nominal = round(Fraction(fps))
    count = ((hours * 60 + minutes) * 60 + seconds) * nominal + frames
    if drop:
        total_minutes = hours * 60 + minutes
        count -= (nominal // 15) * (total_minutes - total_minutes // 10)
    return count


def check_mob_ids(case, read):
    """Every MobID is a basic SMPTE 330M UMID: the 12-byte label, length 13h, then instance and material."""
    case.assertTrue(read['mob_ids'])
    for mob_id in read['mob_ids']:
        case.assertEqual(mob_id[:12], bytes.fromhex('060a2b340101010101010f00'))
        case.assertEqual(mob_id[12], 0x13, 'UMID length byte')
    case.assertEqual(len(set(read['mob_ids'])), len(read['mob_ids']))


def sample(frame, rate, fps) -> int:
    """Session sample of a sequence frame edge, computed here independently of the writer."""
    return math.floor(Fraction(frame) * rate / Fraction(fps) + Fraction(1, 2))


def source_sample(seconds_in, rate) -> int:
    return math.floor(Fraction(repr(float(seconds_in))) * rate + Fraction(1, 2))


def wav_samples(path: Path):
    with wave.open(str(path), 'rb') as handle:
        assert handle.getsampwidth() == 3 and handle.getnchannels() == 1, path
        return handle.getframerate(), handle.readframes(handle.getnframes())


def bext_reference(path: Path) -> int:
    data = path.read_bytes()
    offset = 12
    while offset < len(data):
        kind, size = data[offset:offset + 4], struct.unpack('<I', data[offset + 4:offset + 8])[0]
        if kind == b'bext':
            low, high = struct.unpack('<II', data[offset + 8 + 338:offset + 8 + 346])
            return low | high << 32
        offset += 8 + size + (size & 1)
    raise AssertionError('no bext chunk')


def local(url: str, base: Path) -> Path:
    parts = urlsplit(url)
    if parts.scheme == 'file':
        return Path(unquote(parts.path))
    return base / unquote(url)


def check_container(case, path: Path):
    """olefile finds no defect but the one AAF requires: the AAF file signature where MS-CFB wants
    a null header CLSID (the AAF SDK and pyaaf2 write it there too); every stream reads back whole."""
    import olefile
    with olefile.OleFileIO(str(path)) as ole:
        issues = [message for _kind, message in ole.parsing_issues]
        case.assertEqual([issue for issue in issues if issue != 'incorrect CLSID in OLE header'], [])
        case.assertEqual(ole.root.clsid.lower(), 'b3b398a5-1c90-11d4-8053-080036210804')
        case.assertTrue(ole.exists('Header-2/properties') and ole.exists('MetaDictionary-1/properties'))
        for entry in ole.listdir(streams=True, storages=False):
            data = ole.openstream(entry).read()
            case.assertEqual(len(data), ole.get_size(entry), entry)
            if entry[-1] == 'properties':
                case.assertEqual(data[:2], b'\x4c\x20', entry)
                count = struct.unpack('<H', data[2:4])[0]
                sizes = sum(struct.unpack('<HHH', data[4 + 6 * n:10 + 6 * n])[2] for n in range(count))
                case.assertEqual(len(data), 4 + 6 * count + sizes, entry)


@unittest.skipUnless(HAVE_READERS, 'pyaaf2 and olefile (test-only) are not installed')
class AAFCase(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp(prefix='splice-aaf-'))
        self.addCleanup(shutil.rmtree, self.dir, True)

    def write(self, data: bytes, name='turnover.aaf') -> Path:
        path = self.dir / name
        path.write_bytes(data)
        check_container(self, path)
        return path

    def consolidated(self, timeline, options=None, folder='Audio Files'):
        out = self.dir / 'package'
        shutil.rmtree(out, ignore_errors=True)
        out.mkdir()
        data, plan, wavs = aaf.consolidated(timeline, options or {}, out, media_folder=folder)
        path = out / 'turnover.aaf'
        path.write_bytes(data)
        self.write(data, 'check.aaf')
        return aaf_reader.read(path), out, plan, wavs

    def check_samples(self, item, folder: Path, expected_source: int, channel: int, *, period=PERIOD):
        """The WAV under ``item`` holds, at its StartTime, source sample ``expected_source`` of ``channel``."""
        path = local(item['locators'][0], folder)
        rate, data = wav_samples(path)
        self.assertEqual(rate, item['file_rate'])
        self.assertEqual(len(data) // 3, item['file_length'])
        first = item['start']
        for offset in (0, item['length'] // 2, item['length'] - 1):
            got = decode(data[(first + offset) * 3:(first + offset) * 3 + 3])
            self.assertEqual(got, ((expected_source + offset) % period, channel),
                             f'{item["master"]} sample {offset}: expected source {expected_source + offset}')
        return path, data


class ConsolidatedTiming(AAFCase):
    """Every rate: clips land on the right session sample and read the right source samples."""

    def build(self, fps, rate=48000):
        tc = '00:59:58;00' if fps in (Fraction(30000, 1001), Fraction(60000, 1001)) else '00:59:58:00'
        camera = write_camera(self.dir / f'cam_{float(fps):.3f}.mov', 8, fps, tc, channels=2, sample_rate=rate)
        recorder = write_wav(self.dir / 'recorder.wav', 8, rate, 1, time_reference=rate * 3600)
        surround = write_wav(self.dir / 'surround.wav', 6, rate, 6)
        media = [media_item('cam', camera, 'video', 8, timecode=tc, dropFrame=';' in tc, rate=f'{fps.numerator}/{fps.denominator}',
                            audioStreamDetails=[{'index': 0, 'channels': 2}], audioSampleRate=rate),
                 media_item('rec', recorder, 'audio', 8, audioStreamDetails=[{'index': 0, 'channels': 1}], audioSampleRate=rate,
                            timeReference=rate * 3600),
                 media_item('sur', surround, 'audio', 6, audioStreamDetails=[{'index': 0, 'channels': 6}], audioSampleRate=rate,
                            timeReference=None)]
        f = round(fps)
        clips = [clip('pic', 'cam', 0, 2 * f, 1.0, fps, track=1, kind='video', linkGroup='g1'),
                 clip('dual', 'rec', 0, 2 * f, 2.123457, fps, track=-1, linkGroup='g1', volume=50, fadeIn=0.5, fadeOut=0.25),
                 clip('dual2', 'rec', 3 * f, f + 3, 4.5, fps, track=-1,
                      keyframes={'volume': [{'time': 0, 'value': 100}, {'time': 0.5, 'value': 25}]}),
                 clip('five', 'sur', f, 2 * f, 0.75, fps, track=-2)]
        timeline = project(f'rate {float(fps):.3f}', fps, media, clips, startTimecode='01:00:00;00' if ';' in tc else '01:00:00:00',
                           dropFrame=';' in tc)
        return timeline, tc

    def test_all_frame_rates_and_sample_rates(self):
        cases = [(name, fps, 48000) for name, fps in RATES.items()] + [('25@96k', RATES['25'], 96000),
                                                                      ('29.97DF@96k', RATES['29.97DF'], 96000)]
        for name, fps, rate in cases:
            with self.subTest(rate=name):
                self.dir = Path(tempfile.mkdtemp(prefix='splice-aaf-rate-'))
                self.addCleanup(shutil.rmtree, self.dir, True)
                timeline, tc = self.build(fps, rate)
                handles = round(fps)            # 1 s of handles
                read, folder, _plan, _wavs = self.consolidated(timeline, {'aaf': {'handleFrames': handles, 'sampleRate': rate}})
                drop = ';' in tc
                self.assertEqual(read['operational_pattern'], '0d011201-0100-0000-060e-2b3404010105')
                self.assertEqual(read['usage'], 'Usage_TopLevel')   # pyaaf2 names the extendible enumeration value
                start, fps_value, dropped, tc_rate, length = read['timecode']
                self.assertEqual((start, fps_value, dropped, tc_rate), (label_frames('01:00:00;00' if drop else '01:00:00:00', fps, drop),
                                                                         round(fps), drop, fps))
                check_mob_ids(self, read)
                names = [t['name'] for t in read['tracks']]
                self.assertEqual(names, ['A1', 'A2 L', 'A2 R', 'A2 C', 'A2 LFE', 'A2 Ls', 'A2 Rs', 'V1 sound L', 'V1 sound R'])
                # AS-01 7.8: six-channel sound is numbered 1-6 (SMPTE 320M Assignment B), other tracks run on
                self.assertEqual([t['number'] for t in read['tracks']], [1, 1, 2, 3, 4, 5, 6, 8, 9])
                total = sample(length, rate, fps)
                for track in read['tracks']:
                    self.assertEqual(track['rate'], rate)
                    self.assertEqual(track['length'], total)
                f = round(fps)
                handle = sample(handles, rate, fps)
                tracks = {t['name']: t for t in read['tracks']}
                expect = {
                    'A1': [(0, 2 * f, 2.123457, 0, 'rec'), (3 * f, 4 * f + 3, 4.5, 0, 'rec')],
                    'A2 C': [(f, 3 * f, 0.75, 2, 'sur')], 'A2 Rs': [(f, 3 * f, 0.75, 5, 'sur')],
                    'V1 sound R': [(0, 2 * f, 1.0, 1, 'cam')],
                }
                for track_name, clips in expect.items():
                    got = tracks[track_name]['clips']
                    self.assertEqual(len(got), len(clips), track_name)
                    for item, (first, last, source_in, channel, key) in zip(got, clips):
                        record, end = sample(first, rate, fps), sample(last, rate, fps)
                        self.assertEqual((item['record'], item['length']), (record, end - record), track_name)
                        expected = source_sample(source_in, rate)
                        # sound keeps the exact source in point Splice plays, not the picture's frame-snapped one
                        path, data = self.check_samples(item, folder, expected, channel)
                        file_first = decode(data[:3])[0]
                        file_samples = len(data) // 3
                        # handles: the region opens up by the handle length either side where the source
                        # allows (regions of one source that touch are merged, so a later clip may sit deeper)
                        total_source = {'cam': 8, 'rec': 8, 'sur': 6}[key] * rate
                        self.assertEqual(item['start'], expected - file_first)
                        self.assertLessEqual(file_first, max(0, expected - handle))
                        self.assertGreaterEqual(file_first + file_samples, min(total_source, expected + item['length'] + handle))
                        if item is got[0]:
                            self.assertEqual(file_first, max(0, expected - handle))
                            if expected + item['length'] + handle <= total_source and len(got) == 1:
                                self.assertEqual(file_first + file_samples, expected + item['length'] + handle)
                        # the physical mob holds the region's first sample and the source start timecode
                        self.assertEqual(item['physical_start'] % PERIOD, file_first)
                        self.assertEqual(item['physical_slot'], channel + 1)
                        if key == 'rec':
                            self.assertEqual(bext_reference(path), rate * 3600 + item['physical_start'])
                            # TimeReference 3600 s after midnight, counted in the sequence's frames
                            self.assertEqual(item['source_timecode'], (math.floor(Fraction(3600) * fps), round(fps), False, fps))
                        elif key == 'cam':
                            frames = label_frames(tc, fps, drop)
                            self.assertEqual(item['source_timecode'], (frames, round(fps), drop, fps))
                            self.assertEqual(bext_reference(path), math.floor(Fraction(frames) / fps * rate + Fraction(1, 2))
                                             + item['physical_start'])
                        else:
                            self.assertEqual(bext_reference(path), item['physical_start'])
                        self.assertEqual(item['descriptor'], 'WAVEDescriptor')
                        self.assertEqual(item['container'], 'External')
                        # the 44-byte Summary of the file itself: RIFF header, fmt, data chunk header
                        head = path.read_bytes()[:4096]
                        fmt, body = head.index(b'fmt '), head.index(b'data')
                        self.assertEqual(item['summary'], head[:12] + head[fmt:fmt + 24] + head[body:body + 8])
                        self.assertEqual(item['physical_descriptor'], 'ImportDescriptor')
                        self.assertEqual(item['master_comments'].get('Original file'), {'rec': 'recorder.wav', 'sur': 'surround.wav',
                                                                                      'cam': Path(tracks and timeline['media'][0]['sourcePath']).name}[key])
                # clip gain 50 % with fades; keyframed gain as a linear varying value
                first, second = tracks['A1']['clips']
                self.assertEqual(first['gain'], ('constant', Fraction(1, 2)))
                self.assertEqual(first['fade_in'], sample(round(Fraction(1, 2) * fps), rate, fps))
                self.assertEqual(first['fade_out'], sample(2 * f, rate, fps) - sample(2 * f - round(Fraction(1, 4) * fps), rate, fps))
                # fades are dissolves against Filler, never SourceClip fade properties
                fades = [(t['kind'], t['cut'] == 0, t['cut'] == t['length']) for t in tracks['A1']['transitions']]
                self.assertEqual(fades, [('fade_in', True, False), ('fade_out', False, True)])
                self.assertEqual((first['fade_in_property'], first['fade_out_property']), (None, None))
                kind, points, interpolation = second['gain']
                self.assertEqual((kind, interpolation), ('varying', '5b6c85a4-0ede-11d3-80a9-006008143e6f'))   # InterpolationDef_Linear
                key_at = sample(3 * f + round(Fraction(1, 2) * fps), rate, fps) - sample(3 * f, rate, fps)
                self.assertEqual(points, [(Fraction(0), Fraction(1)), (Fraction(key_at, second['length']), Fraction(1, 4)),
                                          (Fraction(1), Fraction(1, 4))])


class Linked(AAFCase):
    def test_linked_clips_point_at_the_original_files(self):
        fps = RATES['23.976']
        recorder = write_wav(self.dir / 'Scene 12 take 3.wav', 6, 48000, 2, time_reference=48000 * 3600)
        camera = write_camera(self.dir / 'A001.mov', 6, fps, '10:00:00:00', 2)
        media = [media_item('rec', recorder, 'audio', 6, audioStreamDetails=[{'index': 0, 'channels': 2}], audioSampleRate=48000,
                            timeReference=48000 * 3600),
                 media_item('cam', camera, 'video', 6, timecode='10:00:00:00', rate='24000/1001',
                            audioStreamDetails=[{'index': 0, 'channels': 2}], audioSampleRate=48000)]
        timeline = project('Linked', fps, media, [clip('a', 'rec', 10, 48, 1.25, fps), clip('v', 'cam', 0, 24, 0.5, fps, track=1, kind='video')])
        result = export_timeline(timeline, {'formats': ['aaf']})
        file = next(f for f in result['files'] if f['name'].endswith('.aaf'))
        import base64
        read = aaf_reader.read(self.write(base64.b64decode(file['base64'])))
        tracks = {t['name']: t for t in read['tracks']}
        left = tracks['A1 L']['clips'][0]
        self.assertEqual(left['locators'], [recorder.as_uri()])
        self.assertEqual(left['descriptor'], 'WAVEDescriptor')
        with open(recorder, 'rb') as handle:
            head = handle.read(4096)
        fmt, body = head.index(b'fmt '), head.index(b'data')
        self.assertEqual(left['summary'], head[:12] + head[fmt:fmt + 24] + head[body:body + 8])
        # AS-01 6.8: one file mob per channel of the stereo WAV (as Resolve writes a 5.1 WAV), each
        # one slot on its channel's track of the physical source, both describing the whole file
        right = tracks['A1 R']['clips'][0]
        self.assertNotEqual(left['file_mob_id'], right['file_mob_id'])
        self.assertEqual((left['file_slots'], right['file_slots']), (1, 1))
        self.assertEqual((left['file_physical_track'], right['file_physical_track']), (1, 2))
        self.assertEqual((left['physical_slot'], right['physical_slot']), (1, 2))
        self.assertEqual(right['locators'], [recorder.as_uri()])
        check_mob_ids(self, read)
        self.assertEqual((left['record'], left['length'], left['start']),
                         (sample(10, 48000, fps), sample(58, 48000, fps) - sample(10, 48000, fps), 60000))
        self.assertEqual(left['physical_locators'], [recorder.as_uri()])
        self.assertEqual(tracks['A1 R']['clips'][0]['slot'], 2)
        camera_clip = tracks['V1 sound L']['clips'][0]
        self.assertEqual(camera_clip['descriptor'], 'SoundDescriptor')   # a MOV is not a WAV: linked as a sound file
        self.assertEqual(camera_clip['locators'], [camera.as_uri()])
        self.assertEqual(camera_clip['source_timecode'][0], label_frames('10:00:00:00', fps, False))
        self.assertIn('AAF for sound post', result['report'])
        self.assertIn('A001.mov is not a readable WAV', result['report'])
        self.assertIn('Not yet opened in Pro Tools', result['report'])


class Scale(AAFCase):
    def test_two_hundred_and_twenty_clips(self):
        fps = Fraction(25)
        source = write_wav(self.dir / 'long.wav', 40, 48000, 1)
        media = [media_item('long', source, 'audio', 40, audioStreamDetails=[{'index': 0, 'channels': 1}], audioSampleRate=48000,
                            timeReference=None)]
        clips = []
        for number in range(220):
            clips.append(clip(f'c{number}', 'long', number * 5, 4, number * 0.17 + 0.0013, fps, track=-1 - number % 2,
                              volume=50 + number % 50))
        timeline = project('Scale', fps, media, clips)
        read, folder, _plan, wavs = self.consolidated(timeline, {'aaf': {'handleFrames': 2}})
        got = [item for track in read['tracks'] for item in track['clips']]
        self.assertEqual(len(got), 220)
        by_record = sorted(got, key=lambda item: item['record'])
        for number, item in enumerate(by_record):
            self.assertEqual(item['record'], sample(number * 5, 48000, fps))
            self.assertEqual(item['length'], sample(number * 5 + 4, 48000, fps) - sample(number * 5, 48000, fps))
            self.check_samples(item, folder, source_sample(number * 0.17 + 0.0013, 48000), 0)
            level = Fraction(50 + number % 50, 100)
            self.assertEqual(item['gain'], None if level == 1 else ('constant', level))
        self.assertLess(len(wavs), 220, 'handle-overlapping regions are merged')


class Edges(AAFCase):
    def test_unicode_names_overruns_zero_length_overlaps_and_disabled_clips(self):
        fps = Fraction(24)
        name = 'Szene 1 — Café ☕ 日本'
        source = write_wav(self.dir / f'{name}.wav', 3, 48000, 1)
        media = [media_item('u', source, 'audio', 3, audioStreamDetails=[{'index': 0, 'channels': 1}], audioSampleRate=48000,
                            timeReference=None)]
        clips = [clip('early', 'u', 0, 24, 0.0, fps),               # handles cut at the start of the source
                 clip('late', 'u', 30, 48, 2.0, fps),               # runs 1 s past the end of the source
                 clip('zero', 'u', 90, 0, 0.5, fps),                # no length
                 clip('over', 'u', 10, 10, 1.0, fps),               # overlaps "early" on A1: moved to a new track
                 clip('off', 'u', 100, 10, 1.0, fps, enabled=False)]
        timeline = project(f'Unicode {name}', fps, media, clips)
        read, folder, plan, wavs = self.consolidated(timeline, {'aaf': {'handleFrames': 48}})
        self.assertEqual(read['name'], f'Unicode {name}')
        items = [item for track in read['tracks'] for item in track['clips']]
        self.assertEqual(sorted(item['record'] for item in items), [0, sample(10, 48000, fps), sample(30, 48000, fps)])
        self.assertTrue(all(item['master'].startswith('Szene 1') for item in items))
        self.assertIn(name, items[0]['master_comments']['Original file'])
        self.assertTrue(any(name in wav.name for wav in wavs), [w.name for w in wavs])
        late = next(item for item in items if item['record'] == sample(30, 48000, fps))
        self.assertEqual(late['length'], 48000)     # 2 s to the end of the 3 s source
        self.check_samples(late, folder, 96000, 0)
        early = next(item for item in items if item['record'] == 0)
        self.assertEqual(early['start'], 0)        # no handle before the first source sample
        self.check_samples(early, folder, 0, 0)
        report = '\n'.join(plan.cut.report.by_format.get('AAF', []) + plan.cut.report.general)
        self.assertIn('past the end of its source', report)
        self.assertIn('disabled in Splice, so it is left out of the AAF', report)
        self.assertIn('overlapped another clip', report)
        self.assertIn('no supported type or length', report)
        self.assertEqual(len(read['tracks']), 2)

    def test_crossfade_is_a_transition(self):
        fps = Fraction(25)
        source = write_wav(self.dir / 'x.wav', 10, 48000, 1)
        media = [media_item('x', source, 'audio', 10, audioStreamDetails=[{'index': 0, 'channels': 1}], audioSampleRate=48000,
                            timeReference=None)]
        clips = [clip('a', 'x', 0, 50, 1.0, fps), clip('b', 'x', 50, 50, 5.0, fps, transition='dissolve',
                                                        transitionDuration=0.4, transitionBefore=0.2)]
        read, folder, _plan, _wavs = self.consolidated(project('Xfade', fps, media, clips), {'aaf': {'handleFrames': 25}})
        track = read['tracks'][0]
        transition, = track['transitions']
        self.assertEqual((transition['length'], transition['cut'], transition['operation']), (19200, 9600, 'MonoAudioDissolve'))
        first, second = track['clips']
        self.assertEqual(first['length'], 96000 + 9600)         # plays on under the transition
        self.assertEqual(second['record'], 96000 - 9600)        # starts under it
        self.assertEqual(transition['at'], second['record'])
        self.check_samples(first, folder, 48000, 0)
        self.check_samples(second, folder, 5 * 48000 - 9600, 0)

    def test_multicam_and_nested_sound_is_flattened(self):
        fps = Fraction(25)
        a = write_wav(self.dir / 'angle_a.wav', 6, 48000, 1)
        b = write_wav(self.dir / 'angle_b.wav', 6, 48000, 1)
        inner = write_wav(self.dir / 'inner.wav', 6, 48000, 1)
        details = dict(audioStreamDetails=[{'index': 0, 'channels': 1}], audioSampleRate=48000, timeReference=None)
        child = project('Child', fps, [media_item('in', inner, 'audio', 6, **details)], [clip('ci', 'in', 0, 100, 1.0, fps)])
        media = [media_item('a', a, 'audio', 6, **details), media_item('b', b, 'audio', 6, **details),
                 {'id': 'mc', 'name': 'Multicam', 'type': 'video', 'duration': 6,
                  'multicam': {'angles': [{'mediaId': 'a', 'offset': 0}, {'mediaId': 'b', 'offset': 0}], 'audioMode': 'fixed',
                               'audioAngle': 1}},
                 {'id': 'nest', 'name': 'Nested', 'type': 'video', 'duration': 4, 'nestedProject': child}]
        clips = [clip('m', 'mc', 0, 25, 1.0, fps, track=-1), clip('n', 'nest', 50, 25, 0.5, fps, track=-2, volume=50)]
        read, folder, plan, _wavs = self.consolidated(project('Flatten', fps, media, clips), {'aaf': {'handleFrames': 0}})
        items = {item['master']: item for track in read['tracks'] for item in track['clips']}
        self.assertEqual(set(items), {'angle_b', 'inner'})
        self.check_samples(items['angle_b'], folder, 48000, 0)
        # nested: child clip at child time 0 with in 1.0 s; the parent shows child time 0.5 s from 2 s
        self.assertEqual(items['inner']['record'], 96000)
        self.check_samples(items['inner'], folder, 48000 + 24000, 0)
        self.assertEqual(items['inner']['gain'], ('constant', Fraction(1, 2)))
        report = '\n'.join(plan.cut.report.by_format['AAF'])
        self.assertIn('nested sequence flattened to 1 source clip', report)
        self.assertIn('multicam clip flattened', report)

    def test_bad_options_are_refused(self):
        timeline = project('x', 25, [], [])
        for options, message in (({'aaf': {'sampleRate': 44100}}, '48000 or 96000'), ({'aaf': {'handleFrames': -1}}, 'whole number'),
                                 ({'aaf': {'fades': 'shape'}}, 'transition')):
            with self.subTest(options=options), self.assertRaisesRegex(InterchangeError, message):
                aaf.linked(timeline, options)


class Report(AAFCase):
    def test_loss_report_lists_what_aaf_cannot_carry(self):
        fps = Fraction(25)
        source = write_wav(self.dir / 's.wav', 4, 48000, 2)
        media = [media_item('s', source, 'audio', 4, audioStreamDetails=[{'index': 0, 'channels': 2}], audioSampleRate=48000,
                            timeReference=None)]
        clips = [clip('fx', 's', 0, 25, 0, fps, audioFx={'eq': {'bands': [{'type': 'highpass', 'freq': 80}]}, 'comp': {'threshold': -20}}),
                 clip('ramp', 's', 30, 25, 1, fps, speed=2),
                 clip('rev', 's', 60, 25, 2, fps, reverse=True)]
        timeline = project('Losses', fps, media, clips, trackMix={'-1': {'gain': 50, 'mute': True, 'keyframes': {'volume': [
            {'time': 0, 'value': 100}, {'time': 2, 'value': 50}]}, 'fx': {'gate': {'threshold': -50}}}},
            masterFx={'comp': {'threshold': -18}})
        timeline['markers'] = [{'id': 'm1', 'name': 'Music in', 'time': .5}, {'id': 'm2', 'name': 'Door', 'time': 1.5, 'duration': .4}]
        timeline['clips'][0]['markers'] = [{'id': 'c1', 'name': 'Breath', 'time': .2}]
        report = export_timeline(timeline, {'formats': ['aaf']})['report']
        self.assertIn('Markers: 2 sequence markers and 1 clip marker ("Music in", "Door", "Breath") are not in the AAF.', report)
        for phrase in ('its audio EQ, compressor are not carried', 'speed 2x is not carried by AAF sound', 'reverse is not carried',
                       'Clip and track effects (EQ, compressor, gate, de-noise)', 'Master bus compressor not carried',
                       "level and volume automation are written into each clip's gain", 'is muted in Splice',
                       'Stereo sources are written as two mono tracks'):
            self.assertIn(phrase, report)
        read = aaf_reader.read(self.write(aaf.linked(timeline, {})[0]))
        first = read['tracks'][0]['clips'][0]
        # track gain 50 % and its automation (100 % -> 50 % over 2 s) multiply into the clip gain: keys replace gain
        kind, points, _interp = first['gain']
        self.assertEqual(kind, 'varying')
        self.assertEqual(points[0], (Fraction(0), Fraction(1)))
        self.assertEqual(points[-1], (Fraction(1), Fraction(1) - Fraction(1, 2) * Fraction(48000, 96000)))


class QueueTurnover(AAFCase):
    """The render queue's turnover package with an AAF: consolidated BWFs, the AAF, its report."""

    def setUp(self):
        super().setUp()
        from export_jobs import ExportJobs
        from premiere import MEDIA_ROOT
        from render_queue import RenderQueue
        MEDIA_ROOT.mkdir(parents=True, exist_ok=True)
        self.media = Path(tempfile.mkdtemp(prefix='aaf-queue-', dir=MEDIA_ROOT))
        self.addCleanup(shutil.rmtree, self.media, True)
        self.state = Path(tempfile.mkdtemp(prefix='aaf-queue-state-'))
        self.addCleanup(shutil.rmtree, self.state, True)
        self.out = Path(tempfile.mkdtemp(prefix='aaf-queue-out-'))
        self.addCleanup(shutil.rmtree, self.out, True)
        self.jobs = ExportJobs()
        self.queue = RenderQueue(self.jobs, root=self.state)
        self.addCleanup(lambda: (self.queue.shutdown(), self.jobs.shutdown()))
        from premiere import MEDIA_ROOT as root
        camera = write_camera(self.media / 'cam.mov', 4, Fraction(25), '01:00:00:00', 2)
        self.timeline = project('Queue AAF', 25, [
            dict(media_item('cam', camera, 'video', 4, timecode='01:00:00:00', rate='25', audioStreamDetails=[{'index': 0, 'channels': 2}],
                            audioSampleRate=48000), src='/media/' + str(camera.relative_to(root)))],
            [clip('v', 'cam', 0, 50, 1.0, 25, track=1, kind='video'), clip('a', 'cam', 10, 25, 0.2, 25, track=-1, volume=50)],
            startTimecode='10:00:00:00')

    def wait(self, ids, timeout=240):
        import time
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            jobs = {job['id']: job for job in self.queue.list()['jobs']}
            if all(jobs[i]['state'] in ('complete', 'failed', 'cancelled') for i in ids):
                return jobs
            time.sleep(.2)
        self.fail('the turnover job did not finish')

    def unpack(self, package):
        import zipfile
        target = self.dir / 'unzipped'
        shutil.rmtree(target, ignore_errors=True)
        with zipfile.ZipFile(package) as archive:
            names = sorted(archive.namelist())
            archive.extractall(target)
        return names, target

    def test_aaf_only_consolidated_package(self):
        ids = self.queue.add_turnover(self.timeline, formats=[], movie='none', folder=str(self.out),
                                      aaf={'mode': 'consolidated', 'handleFrames': 12, 'sampleRate': 48000})
        job = self.wait(ids)[ids[0]]
        self.assertEqual(job['state'], 'complete', job['error'])
        names, target = self.unpack(self.out / 'Queue-AAF-turnover.zip')
        self.assertEqual(names, ['Queue-AAF/Queue-AAF Audio Files/cam.A1.wav', 'Queue-AAF/Queue-AAF Audio Files/cam.A2.wav',
                                 'Queue-AAF/Queue-AAF-AAF-REPORT.txt', 'Queue-AAF/Queue-AAF.aaf'])
        read = aaf_reader.read(target / 'Queue-AAF' / 'Queue-AAF.aaf')
        self.assertEqual(read['timecode'][0], 10 * 3600 * 25)
        tracks = {t['name']: t for t in read['tracks']}
        item = tracks['A1 L']['clips'][0]
        self.assertEqual(item['locators'], ['Queue-AAF%20Audio%20Files/cam.A1.wav'])
        self.check_samples(item, target / 'Queue-AAF', source_sample(0.2, 48000), 0)
        self.assertEqual(item['gain'], ('constant', Fraction(1, 2)))
        report = (target / 'Queue-AAF' / 'Queue-AAF-AAF-REPORT.txt').read_text()
        self.assertIn('AAF for sound post (Pro Tools, Fairlight, Nuendo)', report)
        self.assertIn('Consolidated with 12 frames', report)
        self.assertIn('Not yet opened in Pro Tools', report)
        self.assertEqual(list(self.out.iterdir()), [self.out / 'Queue-AAF-turnover.zip'], 'no scratch left behind')

    def test_reference_movie_and_picture_guide_track(self):
        ids = self.queue.add_turnover(self.timeline, formats=['edl'], movie='h264', folder=str(self.out),
                                      aaf={'mode': 'consolidated', 'pictureGuide': True})
        job = self.wait(ids)[ids[0]]
        self.assertEqual(job['state'], 'complete', job['error'])
        names, target = self.unpack(self.out / 'Queue-AAF-turnover.zip')
        self.assertIn('Queue-AAF/Queue-AAF-reference.mp4', names)
        self.assertIn('Queue-AAF/Queue-AAF.aaf', names)
        self.assertTrue(any(name.endswith('.edl') for name in names))
        read = aaf_reader.read(target / 'Queue-AAF' / 'Queue-AAF.aaf')
        picture, = read['picture']
        self.assertEqual((picture['kind'], picture['length'], picture['rate']), ('Picture', 50, 25))
        guide, = picture['clips']
        self.assertEqual(guide['locators'], ['Queue-AAF-reference.mp4'])
        self.assertEqual(read['picture_containers'], ['External'])      # AS-01 6.9: the file mob names its container
        self.assertEqual(guide['source_timecode'][0], 10 * 3600 * 25)
        # default handles: 2 s
        item = {t['name']: t for t in read['tracks']}['A1 L']['clips'][0]
        self.assertEqual(item['start'], source_sample(0.2, 48000))        # only 0.2 s of source before the clip

    def test_aaf_only_turnover_of_a_sound_only_timeline(self):
        # no picture clip and no timeline format: no placeholder EDL, which refuses a sound-only timeline
        recorder = write_wav(self.media / 'rec.wav', 4, 48000, 1, time_reference=48000 * 3600)
        from premiere import MEDIA_ROOT as root
        timeline = project('Sound only', 25, [dict(media_item('rec', recorder, 'audio', 4, audioStreamDetails=[{'index': 0, 'channels': 1}],
                                                                audioSampleRate=48000, timeReference=48000 * 3600),
                                                     src='/media/' + str(recorder.relative_to(root)))],
                           [clip('a', 'rec', 0, 50, 0.5, 25, track=-1, fadeIn=0.2)])
        ids = self.queue.add_turnover(timeline, formats=[], movie='none', folder=str(self.out),
                                      aaf={'mode': 'consolidated', 'handleFrames': 0})
        job = self.wait(ids)[ids[0]]
        self.assertEqual(job['state'], 'complete', job['error'])
        names, target = self.unpack(self.out / 'Sound-only-turnover.zip')
        self.assertEqual(names, ['Sound-only/Sound-only Audio Files/rec.wav', 'Sound-only/Sound-only-AAF-REPORT.txt',
                                 'Sound-only/Sound-only.aaf'])
        read = aaf_reader.read(target / 'Sound-only' / 'Sound-only.aaf')
        item, = read['tracks'][0]['clips']
        self.check_samples(item, target / 'Sound-only', source_sample(0.5, 48000), 0)
        self.assertEqual(item['fade_in'], 9600)
        self.assertEqual([t['kind'] for t in read['tracks'][0]['transitions']], ['fade_in'])

    def test_bad_settings_are_refused_when_queued(self):
        for aaf_settings, message in (({'mode': 'embedded'}, 'consolidated'), ({'handleFrames': -2}, 'whole number'),
                                      ({'sampleRate': 44100}, '48000')):
            with self.subTest(settings=aaf_settings), self.assertRaisesRegex(ValueError, message):
                self.queue.add_turnover(self.timeline, movie='none', folder=str(self.out), aaf=aaf_settings)
        with self.assertRaisesRegex(ValueError, 'needs an AAF'):
            self.queue.add_turnover(self.timeline, movie='none', folder=str(self.out))


MONO = dict(audioStreamDetails=[{'index': 0, 'channels': 1}], audioSampleRate=48000, timeReference=None)
SOUND = '01030202-0200-0000-060e-2b3404010101'
# How Media Composer 23.12 writes a fade (MC_Fades.aaf of LibAAF's test files, read with pyaaf2): a
# Mono Audio Dissolve Transition against a Filler at least as long, CutPoint 0 for a fade-in and the
# transition's length for a fade-out, DataDef_Sound, its OperationGroup as long with no input
# segments (see aaf_reader.transition_signatures). Premiere 23.5 (PR_Fades.aaf) writes the same with
# the legacy sound data definition. Splice's must be among these.
MEDIA_COMPOSER_FADES = {
    ('fade_in', 'zero', aaf_reader.OPERATION_DISSOLVE, SOUND, True, 0, True),
    ('fade_out', 'length', aaf_reader.OPERATION_DISSOLVE, SOUND, True, 0, True),
}


def gain_at(item, at):
    """The clip-gain envelope's level ``at`` samples into the clip (linear between points)."""
    if item['gain'] is None:
        return Fraction(1)
    if item['gain'][0] == 'constant':
        return item['gain'][1]
    x = Fraction(at, item['length'])
    points = item['gain'][1]
    for (t0, v0), (t1, v1) in zip(points, points[1:]):
        if x <= t1:
            return v1 if t1 == t0 else v0 + (v1 - v0) * (x - t0) / (t1 - t0)
    return points[-1][1]


def levels_from_aaf(track, length):
    """What a DAW plays on ``track`` at every session sample, for a source of constant level 1: the
    clip gain times the fade transitions (Mono Audio Dissolve against Filler: linear, AS-01 12.19.1).
    Samples under a crossfade are None (not a fade)."""
    out = [0.0] * length
    for item in track['clips']:
        for at in range(item['length']):
            out[item['record'] + at] = float(gain_at(item, at))
    for transition in track['transitions']:
        first, size = transition['at'], transition['length']
        for x in range(size):
            if transition['kind'] == 'fade_in':
                out[first + x] *= x / size
            elif transition['kind'] == 'fade_out':
                out[first + x] *= 1 - x / size
            else:
                out[first + x] = None
    return out


class NestedSound(AAFCase):
    """A nested clip that shows part of its sequence keeps the level the child plays at the edges of
    that window; multicam clips inside a nested sequence bring their angle media along."""

    def nest(self, identity, name, child, seconds):
        return {'id': identity, 'name': name, 'type': 'audio', 'duration': seconds, 'nestedProject': child}

    def test_a_trimmed_nested_ramp_keeps_its_edge_levels(self):
        fps = Fraction(25)
        inner = write_wav(self.dir / 'inner.wav', 6, 48000, 1)
        # the child ramps 100 % -> 0 % over 0-2 s; the parent shows child time 1-3 s: 50 % -> 0 % in 1 s, then 0
        child = project('Child', fps, [media_item('in', inner, 'audio', 6, **MONO)],
                        [clip('ci', 'in', 0, 75, 0.0, fps, keyframes={'volume': [{'time': 0, 'value': 100}, {'time': 2, 'value': 0}]})])
        timeline = project('Parent', fps, [media_item('in', inner, 'audio', 6, **MONO), self.nest('nest', 'Nested', child, 3)],
                           [clip('n', 'nest', 0, 50, 1.0, fps, track=-1)])
        item, = aaf_reader.read(self.write(aaf.linked(timeline, {})[0]))['tracks'][0]['clips']
        self.assertEqual((item['record'], item['length'], item['start']), (0, 96000, 48000))
        self.assertEqual(item['gain'][:2], ('varying', [(Fraction(0), Fraction(1, 2)), (Fraction(1, 2), Fraction(0)),
                                                         (Fraction(1), Fraction(0))]))

    def test_nested_within_nested(self):
        fps = Fraction(25)
        inner = write_wav(self.dir / 'deep.wav', 8, 48000, 1)
        # grandchild: 100 % -> 0 % over 0-4 s; the child shows it from 1 s for 2 s; the parent shows the
        # child from 0.5 s for 1 s: grandchild time 1.5-2.5 s, 62.5 % -> 37.5 %
        grandchild = project('Grandchild', fps, [media_item('d', inner, 'audio', 8, **MONO)],
                             [clip('g', 'd', 0, 100, 0.0, fps, keyframes={'volume': [{'time': 0, 'value': 100}, {'time': 4, 'value': 0}]})])
        child = project('Child', fps, [media_item('d', inner, 'audio', 8, **MONO), self.nest('gn', 'Grand', grandchild, 4)],
                        [clip('c', 'gn', 0, 50, 1.0, fps, track=-1)])
        timeline = project('Parent', fps, [self.nest('cn', 'Child', child, 2)], [clip('p', 'cn', 25, 25, 0.5, fps, track=-1)])
        item, = aaf_reader.read(self.write(aaf.linked(timeline, {})[0]))['tracks'][0]['clips']
        self.assertEqual((item['record'], item['length'], item['start']), (48000, 48000, 72000))
        self.assertEqual(item['gain'][:2], ('varying', [(Fraction(0), Fraction(5, 8)), (Fraction(1), Fraction(3, 8))]))

    def test_multicam_inside_a_nested_sequence_is_sample_exact(self):
        fps = Fraction(25)
        a = write_wav(self.dir / 'angle_a.wav', 8, 48000, 1)
        b = write_wav(self.dir / 'angle_b.wav', 8, 48000, 1)
        # the angle media are only in the child's bin
        child = project('Child', fps, [media_item('a', a, 'audio', 8, **MONO), media_item('b', b, 'audio', 8, **MONO),
                                       {'id': 'mc', 'name': 'MC', 'type': 'video', 'duration': 8,
                                        'multicam': {'angles': [{'mediaId': 'a', 'offset': 0}, {'mediaId': 'b', 'offset': 0.5}],
                                                     'audioMode': 'fixed', 'audioAngle': 1}}],
                        [clip('cmc', 'mc', 0, 75, 1.0, fps, track=-1)])
        timeline = project('Parent', fps, [self.nest('nest', 'Nested MC', child, 3)], [clip('n', 'nest', 25, 50, 0.5, fps, track=-1)])
        read, folder, plan, _wavs = self.consolidated(timeline, {'aaf': {'handleFrames': 0}})
        item, = [c for track in read['tracks'] for c in track['clips']]
        # parent 1 s.. 3 s shows child 0.5 s on: multicam time 1.5 s, angle b (offset 0.5 s) source 1.0 s
        self.assertEqual((item['record'], item['length'], item['master']), (48000, 96000, 'angle_b'))
        path, data = self.check_samples(item, folder, 48000, 0)
        first = item['start']
        got = [decode(data[(first + n) * 3:(first + n) * 3 + 3]) for n in range(item['length'])]
        self.assertEqual(got, [((48000 + n) % PERIOD, 0) for n in range(item['length'])])
        report = '\n'.join(plan.cut.report.by_format['AAF'])
        self.assertIn('nested sequence flattened to 1 source clip', report)
        self.assertIn('multicam clip flattened', report)


class Fades(AAFCase):
    """Fades are dissolves to silence, laid out as Media Composer and Premiere write them; a fade that
    cannot be one goes into the clip gain; both match Splice's own mix to within 0.2 dB."""

    def timeline(self, source):
        fps = Fraction(25)
        media = [media_item('dc', source, 'audio', 20, **MONO)]
        clips = [clip('c1', 'dc', 0, 75, 1.0, fps, fadeIn=0.48, fadeOut=1.0,      # fade-in over a ramp of keys
                      keyframes={'volume': [{'time': 0.2, 'value': 100}, {'time': 2.6, 'value': 40}]}),
                 clip('c2', 'dc', 75, 50, 5.0, fps, fadeIn=0.4),                  # butts c1's fade-out
                 clip('c3', 'dc', 150, 25, 8.0, fps, fadeIn=0.8, fadeOut=0.6),    # fades overlap: into the gain
                 clip('c4', 'dc', 200, 50, 10.0, fps, fadeOut=0.48),              # ends under c5's crossfade
                 clip('c5', 'dc', 250, 50, 14.0, fps, fadeIn=0.32, transition='dissolve', transitionDuration=0.4,
                      transitionBefore=0.2),
                 clip('c6', 'dc', 325, 25, 2.0, fps, fadeIn=0.2, fadeOut=0.2, volume=70)]
        return project('Fades', fps, media, clips, trackMix={'-1': {'gain': 80}})

    def test_fade_transitions_have_the_reference_structure(self):
        source = write_wav(self.dir / 'dc.wav', 20, 48000, 1)
        timeline = self.timeline(source)
        path = self.write(aaf.linked(timeline, {})[0])
        read = aaf_reader.read(path)
        track, = read['tracks']
        self.assertLessEqual(aaf_reader.transition_signatures(path), MEDIA_COMPOSER_FADES)
        kinds = [(t['kind'], t['at'], t['length'], t['cut']) for t in track['transitions']]
        s = 48000
        self.assertEqual(kinds, [('fade_in', 0, 23040, 0), ('fade_out', 2 * s, s, s), ('fade_in', 3 * s, 19200, 0),
                                 ('crossfade', 10 * s - 9600, 19200, 9600),
                                 ('fade_in', 13 * s, 9600, 0), ('fade_out', 14 * s - 9600, 9600, 9600)])
        for transition in track['transitions']:
            self.assertEqual((transition['operation_auid'], transition['data_definition'], transition['group_data_definition'],
                              transition['group_length'], transition['inputs'], transition['parameters']),
                             (aaf_reader.OPERATION_DISSOLVE, SOUND, SOUND, transition['length'], 0, []))
        by_record = {c['record']: c for c in track['clips']}
        self.assertTrue(all(c['fade_in_property'] is None and c['fade_out_property'] is None for c in track['clips']))
        # c3's fades overlap and c4 ends (c5 starts) under a crossfade: those fades are in the clip gain
        c3 = by_record[6 * s]
        self.assertEqual((c3['fade_in'], c3['fade_out'], c3['gain'][0]), (0, 0, 'varying'))
        self.assertEqual(c3['gain'][1][0], (Fraction(0), Fraction(0)))
        self.assertEqual(c3['gain'][1][-1], (Fraction(1), Fraction(0)))
        report = aaf.linked(timeline, {})[1].cut.report.by_format['AAF']
        self.assertIn('fade-in and fade-out overlap, so the fade is written into the clip gain', '\n'.join(report))
        self.assertIn('fade-out ends under a crossfade', '\n'.join(report))
        self.assertIn('fade-in starts under a crossfade', '\n'.join(report))
        # the dictionary: Mono Audio Dissolve with two inputs and Level defined, as AS-01 12.19 defines it
        name, inputs, defined = read['operation_defs'][aaf_reader.OPERATION_DISSOLVE]
        self.assertEqual((inputs, defined), (2, [aaf_reader.PARAMETER_LEVEL]))
        self.assertEqual(read['operation_defs'][aaf_reader.OPERATION_GAIN][1:], (1, [aaf_reader.PARAMETER_AMPLITUDE]))
        self.assertEqual(read['parameter_defs'][aaf_reader.PARAMETER_AMPLITUDE], 'Amplitude')

    def test_gain_and_legacy_clip_modes(self):
        source = write_wav(self.dir / 'dc.wav', 20, 48000, 1)
        timeline = self.timeline(source)
        read = aaf_reader.read(self.write(aaf.linked(timeline, {'aaf': {'fades': 'gain'}})[0], 'gain.aaf'))
        self.assertEqual([t['kind'] for t in read['tracks'][0]['transitions']], ['crossfade'])
        first = read['tracks'][0]['clips'][0]
        self.assertEqual(first['gain'][1][0], (Fraction(0), Fraction(0)))
        # 'clip' is kept (hidden) for files that relied on it: SourceClip fade properties, no fade transitions
        read = aaf_reader.read(self.write(aaf.linked(timeline, {'aaf': {'fades': 'clip'}})[0], 'clip.aaf'))
        first = read['tracks'][0]['clips'][0]
        self.assertEqual((first['fade_in_property'], first['fade_in_type']), (23040, 'FadeLinearAmp'))
        self.assertEqual([t['kind'] for t in read['tracks'][0]['transitions']], ['crossfade'])

    def test_fade_shapes_match_splices_own_mix(self):
        """Splice renders the timeline (render_movie, its own mixer); the level a DAW plays from the
        AAF (clip gain x fade transitions) follows it to within 0.2 dB wherever it is above -40 dB."""
        from array import array
        import subprocess
        import render_movie
        from premiere import MEDIA_ROOT
        MEDIA_ROOT.mkdir(parents=True, exist_ok=True)
        work = Path(tempfile.mkdtemp(prefix='aaf-fades-', dir=MEDIA_ROOT))
        self.addCleanup(shutil.rmtree, work, True)
        source = work / 'dc.wav'
        subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-y', '-f', 'lavfi', '-i', "aevalsrc='0.25':s=48000:d=20", '-c:a',
                        'pcm_f32le', str(source)], check=True, timeout=120)
        timeline = self.timeline(source)
        timeline['media'][0]['src'] = '/media/' + str(source.relative_to(MEDIA_ROOT))
        mix = work / 'mix.wav'
        render_movie.render_to_file(dict(timeline, width=32, height=18), mix, options={'codec': 'wav', 'limiter': False})
        rendered = array('f', subprocess.check_output(['ffmpeg', '-nostdin', '-v', 'error', '-i', str(mix), '-ac', '2', '-f', 'f32le',
                                                       '-c:a', 'pcm_f32le', 'pipe:1'], timeout=120))[0::2]
        for mode in ('transition', 'gain'):
            with self.subTest(fades=mode):
                read = aaf_reader.read(self.write(aaf.linked(timeline, {'aaf': {'fades': mode}})[0], f'{mode}.aaf'))
                track, = read['tracks']
                predicted = levels_from_aaf(track, track['length'])
                pairs = [(want, rendered[n], n) for n, want in enumerate(predicted[:len(rendered)]) if want and want > 0.01]
                scale = sorted(got / want for want, got, _n in pairs)[len(pairs) // 2]     # the mixer's own level for 100 %
                worst = max(abs(20 * math.log10(got / (want * scale))) for want, got, _n in pairs)
                self.assertLess(worst, 0.2, f'{mode}: {worst:.3f} dB from Splice\'s mix')
                self.assertGreater(len(pairs), 10 * 48000)       # every fade and the clips between
                # and silence where the AAF has silence
                quiet = [abs(rendered[n]) for n, want in enumerate(predicted[:len(rendered)]) if want == 0.0]
                self.assertLess(max(quiet), 1e-4)


class Pan(AAFCase):
    def test_constant_track_pan_is_on_the_track_and_moving_pan_on_the_clips(self):
        fps = Fraction(25)
        source = write_wav(self.dir / 'm.wav', 10, 48000, 1)
        clips = [clip('l1', 'm', 0, 25, 1.0, fps, track=-1, pan=-50), clip('l2', 'm', 50, 25, 3.0, fps, track=-1, pan=-50),
                 clip('r1', 'm', 0, 25, 1.0, fps, track=-2, pan=-50), clip('r2', 'm', 50, 25, 3.0, fps, track=-2, pan=100),
                 clip('c', 'm', 0, 25, 5.0, fps, track=-3)]
        data, plan = aaf.linked(project('Pan', fps, [media_item('m', source, 'audio', 10, **MONO)], clips), {})
        tracks = {t['name']: t for t in aaf_reader.read(self.write(data))['tracks']}
        # A1: every clip 25 % right of hard left (Splice pan -50): the track's pan, the clips have none
        self.assertEqual(tracks['A1']['pan'], ('constant', Fraction(1, 4)))
        self.assertEqual([c['pan'] for c in tracks['A1']['clips']], [None, None])
        # A2: the pan differs from clip to clip, so it stays on each clip, and the report says so
        self.assertIsNone(tracks['A2']['pan'])
        self.assertEqual([c['pan'] for c in tracks['A2']['clips']], [('constant', Fraction(1, 4)), ('constant', Fraction(1))])
        self.assertIn('Track A2: its pan moves or differs from clip to clip', '\n'.join(plan.cut.report.by_format['AAF']))
        # A3: centred, no pan at all
        self.assertIsNone(tracks['A3']['pan'])
        self.assertEqual(tracks['A3']['clips'][0]['pan'], None)

    def test_track_pan_automation_moves_on_the_clips(self):
        fps = Fraction(25)
        source = write_wav(self.dir / 'm.wav', 10, 48000, 1)
        timeline = project('Pan auto', fps, [media_item('m', source, 'audio', 10, **MONO)], [clip('a', 'm', 0, 50, 1.0, fps)],
                           trackMix={'-1': {'keyframes': {'pan': [{'time': 0, 'value': -100}, {'time': 2, 'value': 100}]}}})
        item, = aaf_reader.read(self.write(aaf.linked(timeline, {})[0]))['tracks'][0]['clips']
        self.assertEqual(item['pan'][:2], ('varying', [(Fraction(0), Fraction(0)), (Fraction(1), Fraction(1))]))


class Cleanup(AAFCase):
    def test_a_failure_part_way_leaves_no_wavs(self):
        from unittest import mock
        from interchange.aaf import consolidate
        fps = Fraction(25)
        media, clips = [], []
        for n in range(6):
            source = write_wav(self.dir / f'src{n}.wav', 10, 48000, 1)
            media.append(media_item(f'm{n}', source, 'audio', 10, **MONO))
            clips.append(clip(f'c{n}', f'm{n}', n * 60, 50, 1.0, fps))
        real, calls = consolidate._decode, []

        def failing(*args, **kwargs):
            calls.append(args)
            if len(calls) == 4:
                raise InterchangeError('simulated FFmpeg failure on region 4')
            return real(*args, **kwargs)
        package = self.dir / 'pkg'
        package.mkdir()
        with mock.patch.object(consolidate, '_decode', failing), self.assertRaisesRegex(InterchangeError, 'region 4'):
            aaf.consolidated(project('Mid', fps, media, clips), {}, package, media_folder='Audio Files')
        self.assertEqual(sorted(package.rglob('*')), [], 'nothing of the failed run is left')


class SmallSpecPoints(AAFCase):
    def test_relative_urls_are_percent_encoded(self):
        from interchange.aaf.writer import _url
        self.assertEqual(_url('relative/name with space #1%.wav'), 'relative/name%20with%20space%20%231%25.wav')
        self.assertEqual(_url('sub\\dir\\é.wav'), 'sub/dir/%C3%A9.wav')


if __name__ == '__main__':
    unittest.main()
