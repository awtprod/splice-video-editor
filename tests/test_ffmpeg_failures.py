"""Real FFmpeg failures carry their cause in the message (no bare "FFmpeg render failed:").

Each case makes FFmpeg fail for real: killed by PID mid-render, stopped by the file-size limit
(RLIMIT_FSIZE, as `ulimit -f` sets it), and writing to a full device (/dev/full: ENOSPC).
tests/export-failures.cjs checks what the Export dialog then shows.
"""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
import unittest

import render_movie
import splice_platform

ROOT = Path(__file__).resolve().parents[1]
LONG_RENDER = ['ffmpeg', '-nostdin', '-v', 'error', '-y', '-f', 'lavfi', '-i', 'testsrc2=s=1280x720:r=25:d=600',
               '-c:v', 'prores_ks', '-profile:v', '3']


def _children(pid):
    """PIDs of this process's FFmpeg children (Linux /proc)."""
    found = []
    for entry in Path('/proc').iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / 'stat').read_text()
        except OSError:
            continue
        name = stat[stat.index('(') + 1:stat.rindex(')')]
        parent = int(stat[stat.rindex(')') + 2:].split()[1])
        if parent == pid and name == 'ffmpeg':
            found.append(int(entry.name))
    return found


@unittest.skipUnless(sys.platform.startswith('linux'), 'uses /proc, RLIMIT_FSIZE and /dev/full')
class FFmpegFailureMessages(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.output = Path(self.temp.name) / 'out.mov'

    def test_exit_reason_names_the_signal(self):
        self.assertEqual(splice_platform.exit_reason(0), '')
        self.assertEqual(splice_platform.exit_reason(1), 'exit code 1')
        self.assertEqual(splice_platform.exit_reason(-9), 'stopped by signal 9 (SIGKILL: it was killed)')
        self.assertIn('SIGXFSZ', splice_platform.exit_reason(-25))
        self.assertEqual(splice_platform.failure_message('FFmpeg render', -9, ['', '  \n']),
                         'FFmpeg render failed (stopped by signal 9 (SIGKILL: it was killed)).')

    def test_ffmpeg_killed_by_pid_mid_render(self):
        failure = {}

        def render():
            try:
                render_movie._run_ffmpeg([*LONG_RENDER, str(self.output)])
            except Exception as error:  # noqa: BLE001 - the message is what is checked
                failure['error'] = error

        worker = threading.Thread(target=render)
        worker.start()
        killed = []
        deadline = time.monotonic() + 60
        while not killed and time.monotonic() < deadline:
            time.sleep(.2)
            if self.output.exists() and self.output.stat().st_size > 0:
                for pid in _children(os.getpid()):
                    os.kill(pid, 9)
                    killed.append(pid)
        worker.join(60)
        self.assertTrue(killed, 'FFmpeg never started writing')
        self.assertFalse(worker.is_alive())
        message = str(failure.get('error'))
        self.assertIn('FFmpeg render failed (stopped by signal 9 (SIGKILL', message)
        self.assertNotRegex(message, r'failed:\s*$')

    def test_file_size_limit(self):
        # A child Python with RLIMIT_FSIZE (what `ulimit -f` sets); FFmpeg inherits it and dies of SIGXFSZ.
        script = (
            'import resource, sys; sys.path.insert(0, sys.argv[1]); '
            'resource.setrlimit(resource.RLIMIT_FSIZE, (2_000_000, resource.getrlimit(resource.RLIMIT_FSIZE)[1])); '
            'import render_movie\n'
            'try:\n'
            f'    render_movie._run_ffmpeg({LONG_RENDER!r} + [sys.argv[2]])\n'
            'except Exception as error:\n'
            '    print(error)\n')
        result = subprocess.run([sys.executable, '-c', script, str(ROOT), str(self.output)],
                                capture_output=True, text=True, timeout=120)
        message = result.stdout.strip()
        self.assertIn('FFmpeg render failed (stopped by signal 25 (SIGXFSZ: the file size limit was exceeded))', message,
                      result.stderr[-800:])
        self.assertLessEqual(self.output.stat().st_size, 2_000_000)

    def test_full_device(self):
        with self.assertRaises(ValueError) as caught:
            render_movie._run_ffmpeg([*LONG_RENDER[:-4], '-t', '2', '-c:v', 'prores_ks', '-f', 'mov', '/dev/full'])
        message = str(caught.exception)
        self.assertRegex(message, r'^FFmpeg render failed \(exit code \d+\): ')
        self.assertIn('No space left on device', message)


if __name__ == '__main__':
    unittest.main()
