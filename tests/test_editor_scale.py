"""Feature-scale saving and turnover, and the re-review's smaller fixes.

Saving a 4,040-item cut to Premiere took 37 s (quadratic: every placed clip re-measured the whole
sequence and rescanned the document), and writing it as FCP 7 XML 23 s (every file reference
rescanned every event). These bounds fail on that code by a wide margin and leave room for a
loaded machine.
"""
import gzip
import random
import re
import subprocess
import tempfile
import time
import unittest
import uuid
from pathlib import Path
from unittest import mock

import audio_loudness
import premiere
from interchange import cut as interchange_cut, xmeml
from premiere import MEDIA_ROOT, open_project, save_project
from py_premiere.models.sequence import Sequence

CORPUS = Path(__file__).parent / 'fixtures'
FIXTURES = ('07_transitions', '10_audio_volume', '25_time_remap', '29_captions', '34_generators',
            '68_rate_override', '71_av_subclip', '74_subsequence', '78_multicam_3angle')


def legacy_grow_source_duration(self, item=None):
    """The measurement every call used to make: all clips, then every document object."""
    tracks = self._video_tracks + self._audio_tracks
    content = max([clip.end.ticks for track in tracks for clip in track.clips] or [0])
    if not content:
        return
    uid = self.sequence_id
    for element in self.project._document.root:
        if not element.tag.endswith('SequenceSource'):
            continue
        reference = element.find('SequenceSource/Sequence')
        if reference is None or reference.get('ObjectURef') != uid:
            continue
        duration = element.find('OriginalDuration')
        if duration is not None and int(duration.text or 0) < content:
            duration.text = str(content)


def seeded_save(project):
    """save_project with seeded UUIDs, as the decompressed XML (gzip stamps the time)."""
    ids = random.Random(1234)
    with mock.patch.object(uuid, 'uuid4', lambda: uuid.UUID(int=ids.getrandbits(128), version=4)):
        return gzip.decompress(save_project(project))


def feature_cut(pairs, media_ids, fps=24000 / 1001):
    rnd = random.Random(7)
    clips, frames = [], 0
    for index in range(pairs):
        length = 30 + rnd.randrange(150)
        base = {'mediaId': media_ids[index % len(media_ids)], 'start': frames / fps, 'duration': length / fps,
                'in': rnd.randrange(24) / fps, 'volume': 100, 'transition': 'none', 'linkGroup': f'g{index}'}
        clips.append({**base, 'id': f'v{index}', 'type': 'video', 'track': 1, 'embeddedAudio': False,
                      'color': {'brightness': 100, 'contrast': 100, 'saturation': 100}})
        clips.append({**base, 'id': f'a{index}', 'type': 'audio', 'track': -1})
        frames += length
    clips += [{'id': f't{index}', 'mediaId': None, 'type': 'title', 'track': 2, 'start': index * 240.0, 'duration': 4.0,
               'in': 0, 'title': f'Lower third {index}', 'volume': 100, 'transition': 'none'} for index in range(40)]
    return clips


class FeatureScale(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        MEDIA_ROOT.mkdir(parents=True, exist_ok=True)
        cls.folder = tempfile.TemporaryDirectory(dir=MEDIA_ROOT)
        cls.media = []
        for number in (1, 2):
            camera = Path(cls.folder.name) / f'camera{number}.mp4'
            subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-f', 'lavfi', '-i', 'color=c=blue:s=64x36:r=24000/1001:d=12',
                            '-f', 'lavfi', '-i', f'sine=frequency={300 * number}:sample_rate=48000:duration=12',
                            '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-c:a', 'aac', '-shortest', str(camera)], check=True)
            cls.media.append({'id': f'cam{number}', 'name': f'Camera {number}', 'type': 'video', 'duration': 12,
                              'src': '/media/' + str(camera.relative_to(MEDIA_ROOT)), 'audioChannels': 2, 'width': 64, 'height': 36})

    @classmethod
    def tearDownClass(cls):
        cls.folder.cleanup()

    def project(self, pairs):
        return {'name': 'Feature', 'width': 1920, 'height': 1080, 'fps': 24000 / 1001, 'media': self.media,
                'clips': feature_cut(pairs, [item['id'] for item in self.media]),
                'markers': [{'id': f'm{index}', 'name': f'Note {index}', 'time': index * 31.0} for index in range(300)]}

    def test_premiere_save_of_4040_items_is_linear(self):
        project = self.project(2000)
        started = time.perf_counter()
        saved = save_project(project)
        elapsed = time.perf_counter() - started
        # 37 s before (77 s on a loaded host); about 1.6 s now.
        self.assertLess(elapsed, 8, f'Premiere save of 4,040 items took {elapsed:.1f} s')
        self.assertEqual(len(open_project(saved)['clips']), 4040)

    def test_source_length_matches_measuring_every_time(self):
        # New cuts, with and without camera sound placed beside the picture.
        projects = [self.project(150)]
        camera = self.project(60)
        camera['clips'] = [{**clip, 'embeddedAudio': True} for clip in camera['clips'] if clip['type'] != 'audio']
        projects.append(camera)
        # Native projects re-saved with clips moved later (the sequence grows), one removed (the
        # content shrinks, the stored length must not) and one shortened.
        for name in FIXTURES:
            source = (CORPUS / (name + '.prproj')).read_bytes()
            project = open_project(source)
            clips = sorted(project['clips'], key=lambda clip: clip['start'])
            for clip in clips:
                clip['start'] += 2
            if len(clips) > 1:
                project['clips'].remove(clips[-1])
                clips[0]['duration'] = max(.04, clips[0]['duration'] / 2)
            projects.append(project)
        for project in projects:
            with self.subTest(project=project.get('name')):
                fast = seeded_save(project)
                with mock.patch.object(Sequence, '_grow_source_duration', legacy_grow_source_duration):
                    measured = seeded_save(project)
                self.assertEqual(fast, measured)

    def test_a_source_reporting_less_is_raised_when_a_clip_gets_shorter(self):
        # The cheap path skips measuring only while every source already covers the content bound.
        import py_premiere
        from py_premiere.models.sequence_builder import FORMATS
        app = py_premiere.new()
        sequence = app.project.add_sequence('S', sequence_format=FORMATS['1080p25'])
        source = app.project.import_files([premiere._media_path(self.media[0]['src'])])[0]
        clips = [sequence.video_tracks[0].add_clip(source, py_premiere.Time.from_seconds(start)) for start in (0, 12)]
        content = max(clip.end.ticks for clip in clips)
        durations = sequence._source_durations()
        self.assertTrue(durations and all(int(d.text) == content for d in durations))
        durations[0].text = '0'  # as a source created after the clips were placed would report
        clips[0].end = py_premiere.Time(clips[0].end.ticks - 1000)
        self.assertEqual([int(d.text) for d in durations], [content] * len(durations))

    def test_fcp7_xml_of_4000_events_is_linear(self):
        cut = interchange_cut.build_cut(self.project(2000), {})
        started = time.perf_counter()
        text = xmeml.write(cut)
        elapsed = time.perf_counter() - started
        # 23 s before; about 0.6 s now.
        self.assertLess(elapsed, 5, f'FCP 7 XML of 4,000 events took {elapsed:.1f} s')
        self.assertEqual(text.count('<clipitem '), 4000)


class CameraSoundTracks(unittest.TestCase):
    def test_free_track_search_matches_checking_every_span(self):
        rnd = random.Random(3)
        for _ in range(2000):
            spans, track = [], premiere._TrackSpans()
            for _ in range(rnd.randrange(30)):
                begin = round(rnd.uniform(0, 100), 3)
                end = begin + round(rnd.uniform(.001, 15), 3)
                spans.append((begin, end))
                track.add(begin, end)
            for _ in range(20):
                begin = round(rnd.uniform(0, 110), 3)
                end = begin + round(rnd.uniform(.001, 20), 3)
                if spans and rnd.random() < .2:
                    begin, end = rnd.choice(spans)
                self.assertEqual(track.free(begin, end), all(a >= end or b <= begin for a, b in spans))


class Fcp7Timebase(unittest.TestCase):
    def test_an_invalid_timebase_is_reported(self):
        from interchange import api
        from interchange_fixtures import alpine_project
        exported = api.export_timeline(alpine_project(Path(__file__).resolve().parent.parent),
                                       {'formats': ['xmeml'], 'unknownTimecode': 'zero'})['files'][0]['content']
        timebase = lambda value: re.sub(r'<timebase>[^<]*</timebase>', f'<timebase>{value}</timebase>', exported)
        for value in ('0', '-5', '1000'):
            with self.subTest(timebase=value):
                project = api.import_timeline('cut.xml', timebase(value))
                self.assertEqual(project['fps'], 25)
                self.assertTrue(any('timebase' in note for note in project['compatibilityWarnings']),
                                project['compatibilityWarnings'])
        project = api.import_timeline('cut.xml', timebase('24'))
        self.assertEqual(project['fps'], 24)
        self.assertFalse(any('timebase' in note for note in project['compatibilityWarnings']))


class LoudnessScratchPath(unittest.TestCase):
    def test_analyze_program_in_a_folder_named_with_quote_and_comma(self):
        with tempfile.TemporaryDirectory() as parent:
            folder = Path(parent) / "O'Brien, take [1]; final"
            folder.mkdir()
            result = audio_loudness.measure_full(['-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000:duration=1'],
                                                 channels=2, directory=folder)
            self.assertLess(abs(result['integrated'] + 21.8), 1.5, result)
            self.assertGreater(result['maxMomentary'], -40)


if __name__ == '__main__':
    unittest.main()
