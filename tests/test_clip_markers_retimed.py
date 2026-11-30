"""Clip markers on retimed clips (50 %, 200 %, reversed, reversed 50 %) through FCPXML and FCP 7
XML, at 23.976 and 29.97 drop-frame: each marker comes back on the frame where its clip shows it.

Splice keeps a clip marker at a source time; on a retimed clip that source time plays at
record frame  in + floor((source - clip in) / speed)  (mirrored, last frame first, when reversed),
and a range marker of D source frames covers  floor((offset + D) / speed) - floor(offset / speed)
record frames. The expected frames below are worked out by hand from that rule.

- FCPXML has no sequence markers of its own here: clip markers are written on their asset-clip in
  its local (retimed) time and reopen as sequence markers, so the check is record frame and length.
- FCP 7 XML keeps clip markers on their clips, counted in the clip's retimed frames: they reopen as
  clip markers at their source time. At 200 % a retimed frame holds two source frames, so a marker
  on an odd source frame reopens on the even one before it: the same record frame.
"""
from fractions import Fraction
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from interchange.api import export_timeline, import_timeline  # noqa: E402
from interchange_fixtures import DF, RATE, make_media  # noqa: E402

BASE = 1790   # past 00:01:00;00, so the 29.97 drop-frame cases cross a dropped timecode

# clip id, record start (frames from BASE), record length, source in, speed, reverse,
#   markers: (name, source frame, source duration, expected first record frame from BASE, expected record length)
CLIPS = [
    ('slow', 0, 48, 24, .5, False, [('slow point', 30, 0, 12, 0), ('slow range', 36, 5, 24, 10)]),
    ('fast', 48, 40, 30, 2, False, [('fast point', 50, 0, 58, 0), ('fast odd point', 71, 0, 68, 0),
                                    ('fast range', 80, 12, 73, 6)]),
    ('back', 88, 40, 20, 1, True, [('back point', 30, 0, 117, 0), ('back range', 40, 6, 102, 6)]),
    ('back slow', 128, 40, 40, .5, True, [('back slow point', 45, 0, 157, 0), ('back slow range', 50, 4, 140, 8)]),
]


class RetimedClipMarkers(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory(prefix='splice-retimed-markers-')
        cls.paths = make_media(Path(cls.temp.name), seconds=8)

    @classmethod
    def tearDownClass(cls):
        cls.temp.cleanup()

    def project(self, rate, key):
        def t(frames):
            return float(Fraction(frames) / rate)
        clips = []
        for identity, start, length, source_in, speed, reverse, markers in CLIPS:
            clips.append({
                'id': identity, 'mediaId': key, 'type': 'video', 'track': 1, 'start': t(BASE + start),
                'duration': t(BASE + start + length) - t(BASE + start), 'in': t(source_in), 'speed': speed, 'reverse': reverse,
                'title': '', 'color': {}, 'volume': 100, 'transition': 'none', 'embeddedAudio': False,
                'markers': [{'id': name.replace(' ', '-'), 'name': name, 'time': t(frame), **({'duration': t(length)} if length else {})}
                            for name, frame, length, _, _ in markers]})
        return {'name': 'Retimed markers', 'width': 1280, 'height': 720, 'fps': float(rate), 'dropFrame': rate == DF,
                'media': [{'id': key, 'name': self.paths[key].name, 'src': '', 'type': 'video', 'duration': 8,
                           'path': self.paths[key].name, 'sourcePath': str(self.paths[key])}],
                'clips': clips, 'markers': [], 'duration': float(Fraction(BASE + 168) / rate)}

    def roundtrip(self, rate, key, fmt, name):
        result = export_timeline(self.project(rate, key), {'formats': [fmt]})
        content = result['files'][0]['content']
        return content, import_timeline(name, content)

    def expected(self):
        for _, _, _, _, speed, reverse, markers in CLIPS:
            for name, frame, length, first, record_length in markers:
                yield name, frame, length, first, record_length, speed

    def check_fcpxml(self, rate, key):
        content, back = self.roundtrip(rate, key, 'fcpxml', 'cut.fcpxml')
        found = {m['name']: m for m in back['markers']}
        for name, _, _, first, record_length, _ in self.expected():
            with self.subTest(rate=str(rate), marker=name):
                self.assertIn(name, found, content[:400])
                self.assertEqual(round(Fraction(found[name]['time']) * rate), BASE + first)
                if record_length:
                    self.assertEqual(round(Fraction(found[name]['duration']) * rate), record_length)
                else:
                    self.assertNotIn('duration', found[name])

    def check_fcp7(self, rate, key):
        _, back = self.roundtrip(rate, key, 'xmeml', 'cut.xml')
        found = {m['name']: (m, c) for c in back['clips'] for m in c.get('markers', [])}
        for name, frame, length, first, record_length, speed in self.expected():
            with self.subTest(rate=str(rate), marker=name):
                marker, clip = found[name]
                source = Fraction(marker['time']) * rate
                self.assertLess(abs(source - round(source)), Fraction(1, 10000), 'on a source frame')
                # 200 %: a retimed frame holds two source frames (see the module note)
                self.assertEqual(round(source), frame - frame % 2 if speed == 2 else frame)
                offset = round(source) - round(Fraction(clip['in']) * rate)
                local = int(offset / Fraction(speed).limit_denominator())
                record = round(Fraction(clip['start']) * rate) + (round(Fraction(clip['duration']) * rate) - 1 - local
                                                                  if clip.get('reverse') else local)
                self.assertEqual(record, BASE + first + (record_length - 1 if clip.get('reverse') and record_length else 0))
                if length:
                    self.assertEqual(round(Fraction(marker['duration']) * rate), length, 'range length in source frames')
                else:
                    self.assertNotIn('duration', marker)

    def test_fcpxml_23976(self):
        self.check_fcpxml(RATE, 'camera_a')

    def test_fcpxml_2997_drop_frame(self):
        self.check_fcpxml(DF, 'drop')

    def test_fcp7_xml_23976(self):
        self.check_fcp7(RATE, 'camera_a')

    def test_fcp7_xml_2997_drop_frame(self):
        self.check_fcp7(DF, 'drop')


if __name__ == '__main__':
    unittest.main()
