"""Rich markers through timeline interchange: what FCPXML, FCP 7 XML, EDL and OTIO keep of a
sequence marker's name, colour, note and duration, and of clip markers, both ways, and that each
route's loss report says so."""
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
from fractions import Fraction
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from interchange.timecode import parse_fcpxml_time  # noqa: E402  (checks exported times)
# The implementation under test (the reference package, or the native port: tests/interchange_renderer.py).
from interchange_renderer import export_timeline, import_timeline  # noqa: E402
from interchange_fixtures import RATE, at, make_media, synthetic_project  # noqa: E402

NOTE = 'Check the eyeline\nbefore lock'


class MarkerInterchange(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory(prefix='splice-markers-')
        cls.paths = make_media(Path(cls.temp.name))

    @classmethod
    def tearDownClass(cls):
        cls.temp.cleanup()

    def project(self):
        project = synthetic_project(self.paths)
        project['markers'] = [
            {'id': 'mk1', 'name': 'Picture lock', 'time': at(30), 'color': 'red', 'note': NOTE, 'duration': at(12)},
            {'id': 'mk2', 'name': 'Music in', 'time': at(130), 'color': 'purple'},
        ]
        clip = next(c for c in project['clips'] if c['id'] == 'v1-a')   # V1 0-48, source in 0
        clip['markers'] = [{'id': 'cm1', 'name': 'Blink', 'time': at(10), 'color': 'blue', 'note': 'eyes', 'duration': at(6)},
                           {'id': 'cm2', 'name': 'Unused take', 'time': at(200)}]
        sound = next(c for c in project['clips'] if c['id'] == 'a1-snd')  # A1 204-264, source in 36
        sound['markers'] = [{'id': 'cm3', 'name': 'Door slam', 'time': at(50), 'color': 'orange'}]
        return project

    def export(self, fmt):
        result = export_timeline(self.project(), {'formats': [fmt]})
        return result, [f for f in result['files']]

    def imported(self, name, text, **options):
        return import_timeline(name, text, options)

    def assertReports(self, result, *phrases):
        for phrase in phrases:
            self.assertIn(phrase, result['report'])

    def test_fcpxml_keeps_name_note_and_duration(self):
        result, files = self.export('fcpxml')
        root = ET.fromstring(files[0]['content'].split('\n', 1)[1])
        markers = {m.get('value'): m for m in root.iter('marker')}
        self.assertEqual(markers['Picture lock'].get('note'), NOTE)
        self.assertEqual(markers['Blink'].get('note'), 'eyes')
        # A clip marker sits on its own asset-clip at its source time.
        clip = next(c for c in root.iter('asset-clip') if any(m.get('value') == 'Blink' for m in c.findall('marker')))
        self.assertEqual(clip.get('name'), self.paths['camera_a'].name)
        self.assertEqual(parse_fcpxml_time(markers['Blink'].get('start')) - parse_fcpxml_time(clip.get('start')), Fraction(10) / RATE)
        self.assertEqual(parse_fcpxml_time(markers['Blink'].get('duration')), Fraction(6) / RATE)
        self.assertNotIn('Unused take', markers, 'a clip marker outside the part of the clip used is not exported')
        self.assertReports(result, 'FCPXML has no marker colours', 'clip marker "Unused take" lies outside')
        back = self.imported('cut.fcpxml', files[0]['content'])
        found = {m['name']: m for m in back['markers']}
        self.assertEqual(found['Picture lock']['note'], NOTE)
        self.assertAlmostEqual(found['Picture lock']['duration'], at(12), places=6)
        self.assertAlmostEqual(found['Picture lock']['time'], at(30), places=6)
        self.assertNotIn('color', found['Picture lock'])
        # FCPXML has no sequence markers: the clip marker comes back as one, at its timeline time.
        self.assertAlmostEqual(found['Blink']['time'], at(10), places=6)
        self.assertAlmostEqual(found['Door slam']['time'], at(204 + 50 - 36), places=6)

    def test_fcp7_xml_keeps_notes_durations_and_clip_markers(self):
        result, files = self.export('xmeml')
        root = ET.fromstring(files[0]['content'].split('\n', 2)[2] if files[0]['content'].startswith('<?xml') else files[0]['content'])
        sequence = root.find('sequence')
        top = {m.findtext('name'): m for m in sequence.iterfind('marker')}
        self.assertEqual(top['Picture lock'].findtext('comment'), NOTE)
        self.assertEqual(top['Picture lock'].findtext('in'), str(30))
        self.assertEqual(top['Picture lock'].findtext('out'), str(42))
        self.assertEqual(top['Music in'].findtext('out'), '-1')
        on_clips = [m for item in root.iter('clipitem') for m in item.iterfind('marker')]
        # once each, on the clip's first clipitem (not repeated on a camera clip's sound clipitems)
        self.assertEqual(sorted(m.findtext('name') for m in on_clips), ['Blink', 'Door slam'])
        blink = next(m for m in on_clips if m.findtext('name') == 'Blink')
        self.assertEqual((blink.findtext('in'), blink.findtext('out'), blink.findtext('comment')), ('10', '16', 'eyes'))
        self.assertReports(result, 'FCP 7 XML has no marker colours', 'clip markers stay on')
        back = self.imported('cut.xml', files[0]['content'])
        found = {m['name']: m for m in back['markers']}
        self.assertEqual(set(found), {'Picture lock', 'Music in'})
        self.assertEqual(found['Picture lock']['note'], NOTE)
        self.assertAlmostEqual(found['Picture lock']['duration'], at(12), places=6)
        blink = [m for c in back['clips'] for m in c.get('markers', []) if m['name'] == 'Blink']
        self.assertEqual(len(blink), 1)
        self.assertAlmostEqual(blink[0]['time'], at(10), places=6)
        self.assertEqual(blink[0]['note'], 'eyes')
        self.assertAlmostEqual(blink[0]['duration'], at(6), places=6)
        door = [m for c in back['clips'] for m in c.get('markers', []) if m['name'] == 'Door slam']
        self.assertTrue(door)
        self.assertAlmostEqual(door[0]['time'], at(50), places=6)

    def test_edl_locators_keep_position_name_and_colour(self):
        result, files = self.export('edl')
        text = next(f['content'] for f in files if f['name'].endswith('V1.edl'))
        locators = [line for line in text.splitlines() if line.startswith('* LOC:')]
        self.assertEqual(len(locators), 4, text)   # two sequence markers and two clip markers
        self.assertTrue(any('RED' in line and 'Picture lock' in line for line in locators))
        self.assertTrue(any('MAGENTA' in line and 'Music in' in line for line in locators))
        self.assertTrue(any('BLUE' in line and 'Blink' in line for line in locators))
        self.assertTrue(any('YELLOW' in line and 'Door slam' in line for line in locators))
        self.assertReports(result, 'Notes and durations are not carried', 'clip markers become locators')
        back = self.imported('cut.edl', text, fps=str(float(RATE)))
        found = {m['name']: m for m in back['markers']}
        self.assertEqual(found['Picture lock']['color'], 'red')
        self.assertEqual(found['Music in']['color'], 'purple')
        self.assertEqual(found['Blink']['color'], 'blue')
        self.assertAlmostEqual(found['Picture lock']['time'], at(30), places=6)
        self.assertNotIn('note', found['Picture lock'])

    def test_otio_keeps_everything(self):
        result, files = self.export('otio')
        import json
        document = json.loads(files[0]['content'])
        stack = document['tracks']
        top = {m['name']: m for m in stack['markers']}
        self.assertEqual(top['Picture lock']['color'], 'RED')
        self.assertEqual(top['Picture lock']['comment'], NOTE)
        self.assertEqual(top['Music in']['color'], 'PURPLE')
        clips = [c for t in stack['children'] for c in t['children'] if c.get('OTIO_SCHEMA', '').startswith('Clip.')]
        blink = [m for c in clips for m in c['markers'] if m['name'] == 'Blink']
        self.assertEqual(len(blink), 1)
        self.assertEqual(blink[0]['color'], 'BLUE')
        self.assertReports(result, 'Markers keep their name, colour, note')
        back = self.imported('cut.otio', files[0]['content'])
        found = {m['name']: m for m in back['markers']}
        self.assertEqual(found['Picture lock'], {'id': found['Picture lock']['id'], 'name': 'Picture lock', 'time': round(at(30), 9),
                                                 'note': NOTE, 'color': 'red', 'duration': round(at(12), 9)})
        self.assertEqual(found['Music in']['color'], 'purple')
        on_clips = {m['name']: m for c in back['clips'] for m in c.get('markers', [])}
        self.assertEqual(on_clips['Blink']['color'], 'blue')
        self.assertEqual(on_clips['Blink']['note'], 'eyes')
        self.assertAlmostEqual(on_clips['Blink']['time'], at(10), places=6)
        self.assertAlmostEqual(on_clips['Blink']['duration'], at(6), places=6)
        self.assertEqual(on_clips['Door slam']['color'], 'orange')
        self.assertAlmostEqual(on_clips['Door slam']['time'], at(50), places=6)

    def test_imported_markers_are_valid_splice_markers(self):
        for fmt, name, options in (('fcpxml', 'cut.fcpxml', {}), ('xmeml', 'cut.xml', {}), ('otio', 'cut.otio', {})):
            with self.subTest(fmt=fmt):
                _result, files = self.export(fmt)
                back = self.imported(name, files[0]['content'], **options)
                for marker in [*back['markers'], *(m for c in back['clips'] for m in c.get('markers', []))]:
                    self.assertIsInstance(marker['name'], str)
                    self.assertLessEqual(len(marker['name']), 500)
                    self.assertGreaterEqual(marker['time'], 0)
                    self.assertIn(marker.get('color', 'green'), ('green', 'red', 'purple', 'orange', 'yellow', 'white', 'blue', 'cyan'))
                    self.assertTrue(set(marker) <= {'id', 'name', 'time', 'note', 'color', 'duration'}, marker)

    def test_hostile_marker_fields_are_bounded(self):
        project = self.project()
        project['markers'].append({'id': 'x' * 500, 'name': 'n' * 5000, 'time': at(5), 'color': '<script>', 'note': 'z' * 9000,
                                   'duration': float('inf')})
        result = export_timeline(project, {'formats': ['otio']})
        import json
        top = json.loads(result['files'][0]['content'])['tracks']['markers']
        odd = next(m for m in top if m['name'].startswith('nnn'))
        self.assertEqual(len(odd['name']), 500)
        self.assertEqual(len(odd['comment']), 4000)
        self.assertEqual(odd['color'], 'RED')
        self.assertEqual(odd['marked_range']['duration']['value'], 0)


if __name__ == '__main__':
    unittest.main()


class PremiereMarkers(unittest.TestCase):
    """A Premiere project keeps a sequence marker's colour, note and duration (its palette is
    Splice's: Premiere's magenta is Splice's purple), through a save, a reopen and a second save."""

    def test_markers_survive_save_and_reopen(self):
        from premiere import open_project, save_project
        media = [{'id': 'ridge', 'src': 'assets/ridge.mp4'}]
        clips = [dict(type='video', mediaId='ridge', start=0, duration=4, track=1, **{'in': 0})]
        markers = [{'id': 'a', 'name': 'Lock', 'time': 1.0, 'color': 'purple', 'note': 'Two\nlines', 'duration': 0.48},
                   {'id': 'b', 'name': 'Point', 'time': 2.0, 'color': 'cyan'}]
        reopened = open_project(save_project(dict(media=media, clips=clips, name='Markers', fps=25, markers=markers)))
        found = {m['name']: m for m in reopened['markers']}
        self.assertEqual(found['Lock']['color'], 'purple')
        self.assertEqual(found['Lock']['note'], 'Two\nlines')
        self.assertAlmostEqual(found['Lock']['duration'], 0.48, places=6)
        self.assertAlmostEqual(found['Lock']['time'], 1.0, places=6)
        self.assertEqual(found['Point']['color'], 'cyan')
        self.assertNotIn('duration', found['Point'])
        # Edit the reopened markers and save again: the existing Premiere markers are updated.
        for marker in reopened['markers']:
            if marker['name'] == 'Lock':
                marker.update(color='green', note='', duration=0)
        again = open_project(save_project(reopened))
        lock = next(m for m in again['markers'] if m['name'] == 'Lock')
        self.assertEqual((lock['color'], lock.get('note'), lock.get('duration')), ('green', None, None))
