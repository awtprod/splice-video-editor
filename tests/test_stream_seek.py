"""MPEG-TS seeking (render_movie.stream_seek), found validating clip effects:

- cancelling an export stops between stream_seek's probes (a 200-clip MPEG-TS timeline took 2 s
  and 170 more probes to stop);
- the probe reads only showinfo's own line: a transport stream whose service name reads
  "pts_time: 0" made the first late seek pass, and the export showed frames from up to a GOP late;
- the stabilizer's frame list is read again from the start when its seeked read began after the
  in point.
"""
import subprocess
import sys
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import effects_engine as E  # noqa: E402
import render_movie  # noqa: E402
import splice_platform  # noqa: E402
from renderer_under_test import render_to_file  # noqa: E402
from test_effects_regressions import CODE_SIZE, Fixture, frame_codes, frame_times, long_source  # noqa: E402
from test_effects import ffmpeg  # noqa: E402

LONG_GOP = ['-c:v', 'libx264', '-crf', '12', '-x264-params', 'keyint=250:min-keyint=250:bframes=3:scenecut=0']


class StreamSeek(Fixture):
    @classmethod
    def setUpClass(cls):
        super().setUpClass()
        # x264's default GOP (250 frames, 8.3 s) and a container start of 30 s; the same stream
        # with a service name that reads like showinfo's frame time.
        long_source(cls.media/'long.ts', 12, LONG_GOP, ('-f', 'mpegts', '-output_ts_offset', '30'))
        ffmpeg('-i', cls.media/'long.ts', '-c', 'copy', '-metadata', 'service_name=pts_time: 0', '-f', 'mpegts',
               '-copyts', cls.media/'spoof.ts')
        # 200 s, so that clips 11 s apart each get their own seeked input (and stream_seek probe).
        ffmpeg('-f', 'lavfi', '-i', 'testsrc2=s=64x36:r=25:d=200', '-c:v', 'libx264', '-preset', 'ultrafast', '-x264-params',
               'keyint=250:min-keyint=250:scenecut=0', '-f', 'mpegts', '-output_ts_offset', '30', cls.media/'many.ts')

    def setUp(self):
        render_movie._first_decoded_frame.cache_clear()

    def test_the_probe_reads_only_showinfos_own_line(self):
        log = ("Input #0, mpegts, from 'spoof.ts':\n  Program 1\n    Metadata:\n      service_name    : pts_time: 0\n"
               "      comment         : first line\n                      : [Parsed_showinfo_0 @ 0x1] n:   0 pts:0 pts_time:0\n"
               "[Parsed_showinfo_0 @ 0x5d] config in time_base: 1/90000, frame_rate: 30/1\n"
               "[Parsed_showinfo_0 @ 0x5d] n:   0 pts:3726000 pts_time:41.4    duration:   3000 duration_time:0.0333\n"
               "[Parsed_showinfo_0 @ 0x5d] n:   1 pts:3729000 pts_time:41.4333 duration:   3000\n")
        self.assertEqual(render_movie._showinfo_first_time(log), 41.4)
        self.assertEqual(render_movie._showinfo_first_time("    service_name    : pts_time: 0\n"), None)
        small = "[Parsed_showinfo_12 @ 0x7f] n:   0 pts:      0 pts_time:-0.08   duration:      1\n"
        self.assertEqual(render_movie._showinfo_first_time(small), -0.08)

    def test_a_stream_whose_metadata_reads_like_a_frame_time_exports_its_own_frames(self):
        start, times = frame_times(self.media/'spoof.ts')
        self.assertGreater(start, 30)
        on_screen = lambda x: max(k for k, t in enumerate(times) if t <= start+x+1e-6) % 200  # noqa: E731
        width, height = CODE_SIZE
        for source_in in (5.0, 9.0):
            with self.subTest(source_in=source_in):
                item = {'id': 'm', 'name': 'spoof.ts', 'src': '/media/spoof.ts', 'type': 'video', 'duration': 12}
                clip = {'id': 'A', 'type': 'video', 'mediaId': 'm', 'track': 1, 'start': 0, 'duration': 1.2, 'in': source_in,
                        'transition': 'none'}
                out = self.out(f'spoof-{source_in}.mov')
                render_to_file({'name': 's', 'width': width, 'height': height, 'fps': 25, 'media': [item], 'clips': [clip]}, out,
                               options={'codec': 'prores'})
                self.assertEqual([code for code, _ in frame_codes(out)], [on_screen(source_in+j/25) for j in range(30)])

    def test_cancel_stops_between_stream_seek_probes(self):
        cancelled = threading.Event()
        calls = {'probes': 0, 'after': 0}
        real = splice_platform.run

        def run(command, *arguments, **keywords):
            if 'showinfo=checksum=0' in command:
                if cancelled.is_set():
                    calls['after'] += 1
                calls['probes'] += 1
                if calls['probes'] == 3:
                    calls['at'] = time.monotonic()
                    cancelled.set()
            return real(command, *arguments, **keywords)
        item = {'id': 'm', 'name': 'many.ts', 'src': '/media/many.ts', 'type': 'video', 'duration': 200}
        clips = [{'id': f'c{k}', 'type': 'video', 'mediaId': 'm', 'track': 1, 'start': round(k*.2, 6), 'duration': .2, 'in': 5+11*k,
                  'transition': 'none'} for k in range(17)]
        with mock.patch.object(splice_platform, 'run', run):
            with self.assertRaises(InterruptedError):
                render_to_file({'name': 's', 'width': 64, 'height': 36, 'fps': 25, 'media': [item], 'clips': clips},
                               self.out('cancelled.mov'), options={'codec': 'prores'}, cancelled=cancelled)
        stopped = time.monotonic()
        self.assertIn('at', calls, 'the export never probed its MPEG-TS inputs')
        self.assertEqual(calls['after'], 0, 'stream_seek kept probing after the cancel')
        self.assertLess(stopped-calls['at'], .5)
        self.assertFalse(self.out('cancelled.mov').exists())

    def test_a_cancelled_stream_seek_raises_before_its_next_probe(self):
        cancelled = threading.Event()
        cancelled.set()
        with mock.patch.object(render_movie, '_first_decoded_frame') as probe:
            with self.assertRaises(InterruptedError):
                render_movie.stream_seek(self.media/'long.ts', 7.0, 1.25, 30.0, cancelled)
        probe.assert_not_called()

    def test_the_frame_list_is_read_again_when_its_seek_lands_after_the_in_point(self):
        # stream_seek finds where FFmpeg's input -ss decodes from; ffprobe's -read_intervals seek
        # can land later on the same stream. Simulate that with a seek past the in point.
        start, times = frame_times(self.media/'long.ts')
        low, high = 7.1, 8.0
        on_screen = max(t for t in times if t <= start+low+1e-6)
        expected = [t for t in times if on_screen-1e-9 <= t <= start+high]
        reads = []
        real = splice_platform.run

        def run(command, *arguments, **keywords):
            if command[0] == 'ffprobe' and '-read_intervals' in command:
                reads.append(command[command.index('-read_intervals')+1])
            return real(command, *arguments, **keywords)
        with mock.patch.object(render_movie, 'stream_seek', return_value=low+.6), mock.patch.object(splice_platform, 'run', run):
            got, got_start, stream = E._probe_frames(self.media/'long.ts', low, high)
        self.assertTrue(stream)
        self.assertAlmostEqual(got_start, start, places=5)
        self.assertEqual(len(reads), 2, 'the late read is followed by a read from the start')
        self.assertTrue(reads[1].startswith('%'), reads)
        self.assertIn(on_screen, got, 'the frame on screen at the in point is listed')
        self.assertEqual([t for t in got if on_screen-1e-9 <= t <= start+high], expected)


if __name__ == '__main__':
    unittest.main()
