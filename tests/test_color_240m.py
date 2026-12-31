"""SMPTE 240M and FCC sources: read as their tag says, except on the grade path.

Ungraded, a tagged source is converted by FFmpeg, which reads 240M and FCC with their own
matrices. On the grade path (any colour work), color_grade.source_matrix reads both as BT.601.
"""
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import premiere  # noqa: E402
from renderer_under_test import render_to_file  # noqa: E402

TIMEOUT = 120


def _ffmpeg(*arguments):
    subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-y', '-threads', '1', *map(str, arguments)],
                   check=True, timeout=TIMEOUT)


def _rgb(path, vf=None):
    """The centre pixel of the first frame as R'G'B' codes (FFmpeg reads the file's own tags
    unless ``vf`` says otherwise)."""
    chain = (vf + ',' if vf else '') + 'crop=8:8,scale=1:1'
    pixel = subprocess.check_output(
        ['ffmpeg', '-nostdin', '-v', 'error', '-i', str(path), '-frames:v', '1', '-vf', chain,
         '-f', 'rawvideo', '-pix_fmt', 'rgb24', 'pipe:1'], timeout=TIMEOUT)
    return list(pixel[:3])


class TaggedMatrixTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory(prefix='splice-240m-')
        cls.media = Path(cls.temp.name) / 'media'
        cls.media.mkdir()
        # One Y'CbCr picture, tagged two ways: the codes are the same, their meaning is not.
        for name, space in (('m240.mkv', 'smpte240m'), ('fcc.mkv', 'fcc')):
            _ffmpeg('-f', 'lavfi', '-i', 'color=c=#3a6fc8:s=64x36:r=25:d=1', '-vf',
                    f'format=yuv444p,setparams=colorspace={space}:color_primaries=bt709:color_trc=bt709:range=tv',
                    '-c:v', 'ffv1', cls.media / name)
        cls.patch = mock.patch.object(premiere, 'MEDIA_ROOT', cls.media.resolve())
        cls.patch.start()

    @classmethod
    def tearDownClass(cls):
        cls.patch.stop()
        cls.temp.cleanup()

    def render(self, name, color, **options):
        media = [{'id': 'm', 'name': name, 'src': f'/media/{name}', 'type': 'video', 'duration': 1}]
        clip = {'id': 'c', 'mediaId': 'm', 'type': 'video', 'track': 1, 'start': 0, 'duration': 1, 'in': 0,
                'volume': 100, 'transition': 'none'}
        if color is not None:
            clip['color'] = color
        out = Path(self.temp.name) / f'{name}-{bool(color)}-{options.get("colorSpace", "sdr")}.mov'
        render_to_file({'name': 't', 'width': 64, 'height': 36, 'fps': 25, 'media': media, 'clips': [clip]},
                       out, options={'codec': 'prores', **options})
        return _rgb(out)

    def check(self, name, space, distinct=True):
        source = self.media / name
        own = _rgb(source, f'scale=in_color_matrix={space}:in_range=tv')
        bt601 = _rgb(source, 'scale=in_color_matrix=bt601:in_range=tv')
        if distinct:
            self.assertGreater(max(abs(a - b) for a, b in zip(own, bt601)), 5,
                               f'the {space} and BT.601 readings must differ for the test to mean anything')
        ungraded = self.render(name, None)
        self.assertLessEqual(max(abs(a - b) for a, b in zip(ungraded, own)), 3,
                             f'ungraded {space} reads as {space}: {ungraded} vs {own} (601 would be {bt601})')
        # A bypassed grade is colour work with no change: the grade path, which reads the tag as 601.
        graded = self.render(name, {'grade': {'bypass': True}})
        self.assertLessEqual(max(abs(a - b) for a, b in zip(graded, bt601)), 3,
                             f'graded {space} reads as BT.601: {graded} vs {bt601} ({space} would be {own})')

    def test_smpte240m_ungraded_and_graded(self):
        self.check('m240.mkv', 'smpte240m')

    def test_fcc_ungraded_and_graded(self):
        # FCC's coefficients (0.30, 0.11) are within a code of BT.601's here: both readings are
        # checked, the difference cannot be.
        self.check('fcc.mkv', 'fcc', distinct=False)

    def check_pq(self, name):
        # In a PQ master a bypassed grade is not the grade path (`_picture_grade` returns before
        # it): the clip is read as an ungraded one, by its tag. The reference's two exports decode
        # to the same first frame, so the native ones must agree to the code.
        neutral = self.render(name, None, colorSpace='pq')
        bypassed = self.render(name, {'grade': {'bypass': True}}, colorSpace='pq')
        self.assertEqual(bypassed, neutral, f'{name} in a PQ master: bypassed {bypassed} vs neutral {neutral}')

    def test_smpte240m_bypassed_in_a_pq_master_reads_as_ungraded(self):
        self.check_pq('m240.mkv')

    def test_fcc_bypassed_in_a_pq_master_reads_as_ungraded(self):
        self.check_pq('fcc.mkv')


if __name__ == '__main__':
    unittest.main()
