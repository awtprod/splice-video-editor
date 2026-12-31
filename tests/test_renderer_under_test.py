"""The native test adapter's own decisions (tests/renderer_under_test.py): with ProRes standing in
for H.264 or HEVC, the export's colour programme is the one the requested format would get."""
import sys
import unittest
from pathlib import Path

sys.path[:0] = [str(Path(__file__).resolve().parent), str(Path(__file__).resolve().parents[1])]
import renderer_under_test as rut  # noqa: E402


class StandInColour(unittest.TestCase):
    def test_the_requested_format_decides_hdr(self):
        cases = [
            ({'codec': 'h264'}, False),
            ({'codec': 'h264', 'profile': 'high10'}, False),  # H.264 is never an HDR format
            ({'codec': 'hevc'}, True),                        # Main 10 by default
            ({'codec': 'hevc', 'profile': 'main'}, False),
            ({'codec': 'hevc', 'profile': 'main10'}, True),
            ({'codec': 'prores'}, True),
            ({'codec': 'dnxhr', 'profile': 'hq'}, False),
            ({'codec': 'dnxhr', 'profile': 'hqx'}, True),
        ]
        for options, capable in cases:
            with self.subTest(options=options):
                self.assertEqual(rut.requested_hdr_capable(options), capable)

    def test_stand_in_programmes(self):
        self.assertEqual(rut.colour_space_args({'codec': 'hevc'}, True), ['--color-space', 'source'])
        self.assertEqual(rut.colour_space_args({'codec': 'h264'}, True), ['--color-space', 'rec709'])
        self.assertEqual(rut.colour_space_args({'codec': 'h264', 'colorSpace': 'source'}, True), ['--color-space', 'rec709'])
        self.assertEqual(rut.colour_space_args({'codec': 'hevc', 'colorSpace': 'pq'}, True), ['--color-space', 'pq'])
        with self.assertRaises(NotImplementedError):
            rut.colour_space_args({'codec': 'h264', 'colorSpace': 'pq'}, True)
        # Without a stand-in the engine decides for the codec it really writes.
        self.assertEqual(rut.colour_space_args({'codec': 'h264'}, False), [])
        self.assertEqual(rut.colour_space_args({'codec': 'h264', 'colorSpace': 'pq'}, False), ['--color-space', 'pq'])

    def test_hevc_without_a_profile_is_main_10(self):
        import os
        saved = os.environ.pop('SPLICE_NATIVE_H264', None)
        try:
            self.assertEqual(rut._preset({'codec': 'hevc'}), 'hevc_10bit')
            self.assertEqual(rut._preset({'codec': 'hevc', 'profile': 'main'}), 'hevc')
        finally:
            if saved is not None:
                os.environ['SPLICE_NATIVE_H264'] = saved


if __name__ == '__main__':
    unittest.main()
