"""Splice starts with a read-only render scratch folder: a plain message, no traceback.

SPLICE_TEMP_DIR pointing at a folder Splice may not write used to end the server at start with a
Python traceback (cleaning old export files there raised). It now starts, prints its launch link,
and says in one line that exports will fail until the folder is fixed; each export says so again
(tests/export-failures.cjs).
"""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


@unittest.skipIf(os.name == 'nt' or (hasattr(os, 'getuid') and os.getuid() == 0), 'POSIX permissions, not as root')
class ReadOnlyScratchAtStart(unittest.TestCase):
    def test_starts_and_says_why_exports_will_fail(self):
        with tempfile.TemporaryDirectory(prefix='splice-start-') as temp:
            scratch = Path(temp) / 'scratch'
            scratch.mkdir()
            scratch.chmod(0o555)
            env = {**os.environ, 'HOME': temp, 'XDG_DATA_HOME': temp, 'SPLICE_TEMP_DIR': str(scratch)}
            server = subprocess.Popen([sys.executable, '-u', 'server.py', '--port', '0'], cwd=ROOT, env=env,
                                      stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            try:
                link = server.stdout.readline().strip()
                self.assertIsNone(server.poll(), 'the server is still running')
                self.assertRegex(link, r'^http://127\.0\.0\.1:\d+/\?launch=')
            finally:
                server.terminate()
                try:
                    _, errors = server.communicate(timeout=20)
                except subprocess.TimeoutExpired:
                    server.kill()
                    _, errors = server.communicate(timeout=20)
                scratch.chmod(0o755)
            self.assertNotIn('Traceback', errors)
            self.assertIn(f'Splice: The render scratch folder {scratch} is not writable.', errors)
            self.assertIn('Exports will fail until then.', errors)


if __name__ == '__main__':
    unittest.main()
