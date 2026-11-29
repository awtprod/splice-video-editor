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
from interchange.timecode import timecode_frames  # noqa: E402

HAVE_READERS = aaf_reader.available()
RATES = {'23.976': Fraction(24000, 1001), '24': Fraction(24), '25': Fraction(25), '29.97DF': Fraction(30000, 1001),
         '59.94': Fraction(60000, 1001)}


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
                self.assertEqual((start, fps_value, dropped, tc_rate), (timecode_frames('01:00:00;00' if drop else '01:00:00:00', fps, drop),
                                                                         round(fps), drop, fps))
                names = [t['name'] for t in read['tracks']]
                self.assertEqual(names, ['A1', 'A2 L', 'A2 R', 'A2 C', 'A2 LFE', 'A2 Ls', 'A2 Rs', 'V1 sound L', 'V1 sound R'])
                self.assertEqual([t['number'] for t in read['tracks']], list(range(1, 10)))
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
                            frames = timecode_frames(tc, fps, drop)
                            self.assertEqual(item['source_timecode'], (frames, round(fps), drop, fps))
                            self.assertEqual(bext_reference(path), math.floor(Fraction(frames) / fps * rate + Fraction(1, 2))
                                             + item['physical_start'])
                        else:
                            self.assertEqual(bext_reference(path), item['physical_start'])
                        self.assertEqual(item['descriptor'], 'WAVEDescriptor')
                        self.assertEqual(item['container'], 'External')
                        self.assertEqual(item['physical_descriptor'], 'ImportDescriptor')
                        self.assertEqual(item['master_comments'].get('Original file'), {'rec': 'recorder.wav', 'sur': 'surround.wav',
                                                                                      'cam': Path(tracks and timeline['media'][0]['sourcePath']).name}[key])
                # clip gain 50 % with fades; keyframed gain as a linear varying value
                first, second = tracks['A1']['clips']
                self.assertEqual(first['gain'], ('constant', Fraction(1, 2)))
                self.assertEqual(first['fade_in'], sample(round(Fraction(1, 2) * fps), rate, fps))
                self.assertEqual(first['fade_out'], sample(2 * f, rate, fps) - sample(2 * f - round(Fraction(1, 4) * fps), rate, fps))
                self.assertEqual(first['fade_in_type'], 'FadeLinearAmp')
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
        fmt = head.index(b'fmt ')
        self.assertEqual(left['summary'], head[:12] + head[fmt:fmt + 24])
        self.assertEqual((left['record'], left['length'], left['start']),
                         (sample(10, 48000, fps), sample(58, 48000, fps) - sample(10, 48000, fps), 60000))
        self.assertEqual(left['physical_locators'], [recorder.as_uri()])
        self.assertEqual(tracks['A1 R']['clips'][0]['slot'], 2)
        camera_clip = tracks['V1 sound L']['clips'][0]
        self.assertEqual(camera_clip['descriptor'], 'SoundDescriptor')   # a MOV is not a WAV: linked as a sound file
        self.assertEqual(camera_clip['locators'], [camera.as_uri()])
        self.assertEqual(camera_clip['source_timecode'][0], timecode_frames('10:00:00:00', fps))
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
                                 ({'aaf': {'fades': 'shape'}}, 'clip')):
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
        report = export_timeline(timeline, {'formats': ['aaf']})['report']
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
        self.assertEqual(guide['source_timecode'][0], 10 * 3600 * 25)
        # default handles: 2 s
        item = {t['name']: t for t in read['tracks']}['A1 L']['clips'][0]
        self.assertEqual(item['start'], source_sample(0.2, 48000))        # only 0.2 s of source before the clip

    def test_bad_settings_are_refused_when_queued(self):
        for aaf_settings, message in (({'mode': 'embedded'}, 'consolidated'), ({'handleFrames': -2}, 'whole number'),
                                      ({'sampleRate': 44100}, '48000')):
            with self.subTest(settings=aaf_settings), self.assertRaisesRegex(ValueError, message):
                self.queue.add_turnover(self.timeline, movie='none', folder=str(self.out), aaf=aaf_settings)
        with self.assertRaisesRegex(ValueError, 'needs an AAF'):
            self.queue.add_turnover(self.timeline, movie='none', folder=str(self.out))


if __name__ == '__main__':
    unittest.main()
