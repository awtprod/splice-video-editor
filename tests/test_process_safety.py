"""Nothing Splice starts outlives a killed server.

``kill -9`` of a live ``server.py`` in the middle of every kind of work that starts a process:
synchronous proxies (media_proxy -> media_exec.run_bounded), waveforms (media_peaks), the
stabilizer's analysis, nested previews and exports (render_movie), background proxies
(proxy_worker.py), and camera RAW decodes, in a request and in the background queue (the decoder
and its encoder). Afterwards no process of that server may be left: not an FFmpeg, a decoder, a
worker, nothing.

How: splice_platform's run/popen/check_output give every child PR_SET_PDEATHSIG on Linux (on
Windows the server's kill-on-close job object; tests/test_windows_installer.py checks that one on
Windows CI). FFmpeg here runs at the input's real speed (a wrapper adds ``-re`` when it reads the
test's card), so every job is still running when the server is killed, and real FFmpeg ignores the
broken pipes, as it does in the field.

A parent-death signal reaches only the server's own children, not their children. So for the work
done by a worker that owns a process group (an export, a background proxy or RAW decode) the tools
also start a helper of their own that does not exec (as a vendor decoder's helper or a wrapper
script would, ``with_a_helper``): the worker must kill its whole group when the server dies, not
just die. In a request the tool is the server's own child, and a helper of a tool's own outlives a
killed server (splice_platform.die_with_parent); FFmpeg starts none."""
import json
import os
from pathlib import Path
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from urllib.parse import quote

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / 'tests'))

import raw_fixtures  # noqa: E402
from test_media_server import ServerProcess  # noqa: E402

LINUX = sys.platform.startswith('linux') and Path('/proc').is_dir()
FFMPEG = shutil.which('ffmpeg')
FFPROBE = shutil.which('ffprobe')

# Reads its first input at real time (-re just before the first -i) when it reads the test's card.
# With SPLICE_TEST_TOOL_HELPER set it first starts a helper in its own process group (no exec, no
# parent-death signal), which only a kill of that group ends.
WRAPPER = '''#!/bin/sh
case "$*" in *"{card}"*) ;; *) exec "{ffmpeg}" "$@";; esac
if [ -n "$SPLICE_TEST_TOOL_HELPER" ]; then
  "{python}" -c 'import time; time.sleep(120)' "{card}" helper-of-ffmpeg &
fi
seen=
for arg do
  shift
  if [ -z "$seen" ] && [ "$arg" = "-i" ]; then set -- "$@" -re; seen=1; fi
  set -- "$@" "$arg"
done
exec "{ffmpeg}" "$@"
'''

# A RAW decoder speaking Splice's CLI contract, slowed to 50 ms a frame, that ignores SIGPIPE and
# write errors (like a vendor decoder): only a kill stops it.
SLOW_DECODER = '''#!{python}
import argparse, os, signal, struct, subprocess, sys, time
signal.signal(signal.SIGPIPE, signal.SIG_IGN)
parser = argparse.ArgumentParser()
for name in ('--input', '--pix-fmt', '--decode-using', '--colorspace', '--gamma', '--quality', '--output'):
    parser.add_argument(name)
for name in ('--width', '--height', '--start-frame', '--frames', '--iso', '--kelvin', '--highlight-recovery'):
    parser.add_argument(name, type=int, default=0)
for name in ('--exposure', '--tint'):
    parser.add_argument(name, type=float, default=0.0)
args = parser.parse_args()
if os.environ.get('SPLICE_TEST_TOOL_HELPER'):  # a vendor tool's helper, in the decoder's group
    subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(120)', args.input, 'helper-of-decoder'])
frame = struct.pack('<HHH', 16384, 16384, 16384) * (args.width * args.height)
for index in range(args.frames):
    try:
        sys.stdout.buffer.write(frame)
        sys.stdout.buffer.flush()
    except OSError:
        pass
    time.sleep(.05)
'''


# A REDline-style vendor tool (raw_decode._run_tool: it writes frames to files and runs to its
# end) that only waits; with SPLICE_TEST_TOOL_HELPER set it first starts a helper of its own.
VENDOR_TOOL = '''#!{python}
import os, subprocess, sys, time
if os.environ.get('SPLICE_TEST_TOOL_HELPER'):
    subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(120)', {card!r}, 'helper-of-redline'])
time.sleep(120)
'''


def own_processes(marker, data):
    """Live processes of one test's server: those whose command line mentions ``marker`` (its card,
    decoder or data folder) or whose environment names its data folder (everything the server
    starts inherits it, an export worker included): pid -> command line."""
    needle, environment = os.fsencode(str(marker)), os.fsencode(f'SPLICE_DATA_DIR={data}') + b'\0'
    found = {}
    for entry in Path('/proc').iterdir():
        if not entry.name.isdigit() or int(entry.name) == os.getpid():
            continue
        try:
            command = (entry / 'cmdline').read_bytes()
            state = (entry / 'stat').read_text().rsplit(')', 1)[1].split()[0]
            env = (entry / 'environ').read_bytes() + b'\0'
        except OSError:
            continue
        if state not in 'ZX' and (needle in command or environment in env):
            found[int(entry.name)] = command.replace(b'\0', b' ').decode(errors='replace')
    return found


def with_a_helper(test):
    """The test's tools start a helper of their own (see the module's docstring)."""
    test.tool_helper = True
    return test


@unittest.skipUnless(LINUX and FFMPEG and FFPROBE, 'Linux (PR_SET_PDEATHSIG, /proc), FFmpeg and ffprobe')
class KilledServerLeavesNothing(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.shared = Path(tempfile.mkdtemp(prefix='splice-kill9-'))
        cls.card = cls.shared / 'card'
        cls.card.mkdir()
        # A minute of small ProRes with sound: at real time every job lasts long enough to interrupt.
        cls.clip = cls.card / 'A001.mov'
        subprocess.run([FFMPEG, '-nostdin', '-v', 'error', '-y', '-f', 'lavfi', '-i', 'testsrc2=s=320x180:r=25:d=60',
                        '-f', 'lavfi', '-i', 'sine=f=440:r=48000:d=60', '-c:v', 'prores_ks', '-profile:v', '0',
                        '-c:a', 'pcm_s16le', '-shortest', str(cls.clip)], check=True, timeout=120)
        cls.braw = raw_fixtures.write_synthetic_braw(cls.card / 'B001_C001.braw', width=64, height=36, fps=24, duration=20,
                                                     with_audio=False, with_sidecar=False)
        cls.tools = cls.shared / 'tools'
        cls.tools.mkdir()
        wrapper = cls.tools / 'ffmpeg'
        wrapper.write_text(WRAPPER.format(card=cls.card, ffmpeg=FFMPEG, python=sys.executable))
        wrapper.chmod(wrapper.stat().st_mode | stat.S_IXUSR)
        (cls.tools / 'ffprobe').symlink_to(FFPROBE)
        cls.decoder = cls.tools / 'splice-braw-decode'
        cls.decoder.write_text(SLOW_DECODER.replace('{python}', sys.executable))
        cls.decoder.chmod(0o755)
        cls.r3d = raw_fixtures.write_synthetic_r3d(cls.card / 'E001_C001.r3d', width=64, height=36, frames=240)
        cls.redline = cls.tools / 'REDline'
        cls.redline.write_text(VENDOR_TOOL.format(python=sys.executable, card=str(cls.card)))
        cls.redline.chmod(0o755)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.shared, ignore_errors=True)

    def setUp(self):
        self.data = Path(tempfile.mkdtemp(prefix='data-', dir=self.shared))
        env = {'SPLICE_FFMPEG_DIR': str(self.tools)}
        if getattr(getattr(self, self._testMethodName), 'tool_helper', False):
            env['SPLICE_TEST_TOOL_HELPER'] = '1'
        self.server = ServerProcess(self.data, env=env)
        self.addCleanup(self.server.close)

    def tearDown(self):
        for pid in own_processes(self.shared, self.data):  # never leave one running, even on failure
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass

    def link(self, path):
        status, data = self.server.json('POST', '/api/media/link', {'paths': [str(path)], 'describe': True})
        self.assertEqual(status, 200, data)
        entry, = data['files']
        self.assertNotIn('error', entry)
        return entry

    def kill_during(self, busy, *requests):
        """Send ``requests`` (each a callable making a blocking request), wait until a process
        matching ``busy(command line)`` runs, SIGKILL the server and check nothing it started is left."""
        for request in requests:
            threading.Thread(target=lambda call=request: _quietly(call), daemon=True).start()
        end = time.monotonic() + 60
        working = {}
        while not working and time.monotonic() < end:
            working = {pid: command for pid, command in own_processes(self.shared, self.data).items() if busy(command)}
            time.sleep(.05)
        self.assertTrue(working, 'the job never started its process')
        time.sleep(.5)
        self.assertTrue(all(_alive(pid) for pid in working), 'the job ended before the server could be killed')
        if getattr(getattr(self, self._testMethodName), 'tool_helper', False):
            helpers = [command for command in own_processes(self.shared, self.data).values() if ' helper-of-' in command]
            self.assertTrue(helpers, 'the tool started no helper')
        self.server.process.send_signal(signal.SIGKILL)
        self.server.process.wait(10)
        end = time.monotonic() + 3
        left = own_processes(self.shared, self.data)
        while left and time.monotonic() < end:
            time.sleep(.05)
            left = own_processes(self.shared, self.data)
        self.assertEqual({pid: command[:200] for pid, command in left.items()}, {},
                         f'outlived the killed server (it was killed while {sorted(c[:200] for c in working.values())} ran)')
        return working

    def ffmpeg_reading(self, name):
        return lambda command: command.split(' ', 1)[0].endswith('ffmpeg') and name in command

    def test_a_synchronous_seek_proxy(self):
        src = self.link(self.clip)['src']
        self.kill_during(self.ffmpeg_reading('A001.mov'),
                         lambda: self.server.json('POST', '/api/media/proxy', {'src': src, 'seekOptimized': True}, timeout=300))

    def test_a_synchronous_edit_proxy(self):
        src = self.link(self.clip)['src']
        self.kill_during(self.ffmpeg_reading('A001.mov'),
                         lambda: self.server.json('POST', '/api/media/proxy', {'src': src}, timeout=300))

    def test_a_waveform(self):
        src = self.link(self.clip)['src']
        self.kill_during(self.ffmpeg_reading('A001.mov'),
                         lambda: self.server.request('GET', '/api/media/waveform?src=' + quote(src, safe=''), timeout=300))

    def test_a_stabilizer_analysis(self):
        status, capabilities = self.server.json('GET', '/api/effects/capabilities')
        if not capabilities.get('vidstab'):
            self.skipTest('this FFmpeg has no vid.stab')
        src = self.link(self.clip)['src']
        self.kill_during(lambda command: self.ffmpeg_reading('A001.mov')(command) and 'vidstabdetect' in command,
                         lambda: self.server.json('POST', '/api/effects/stabilize', {'src': src, 'in': 0, 'out': 60}))

    def _project(self, entry, name, duration=60):
        info = entry['info']
        media = [dict(id='m', name=Path(entry['src']).name, src=entry['src'], originalSrc=entry['src'], type='video',
                      **{k: v for k, v in info.items() if k not in ('name', 'src', 'type')})]
        return dict(name=name, width=320, height=180, fps=25, media=media,
                    clips=[dict(id='c', mediaId='m', type='video', track=1, start=0, duration=duration, **{'in': 0})])

    def test_a_nested_preview(self):
        project = self._project(self.link(self.clip), 'Nested')
        self.kill_during(self.ffmpeg_reading('A001.mov'),
                         lambda: self.server.json('POST', '/api/media/nested-preview', {'project': project}, timeout=300))

    @with_a_helper
    def test_an_export(self):
        project = self._project(self.link(self.clip), 'Export')
        self.kill_during(self.ffmpeg_reading('A001.mov'),
                         lambda: self.server.json('POST', '/api/exports', {'project': project, 'options': {'codec': 'h264'}}))

    @with_a_helper
    def test_a_background_proxy(self):
        src = self.link(self.clip)['src']
        self.kill_during(self.ffmpeg_reading('A001.mov'),
                         lambda: self.server.json('POST', '/api/ingest/enqueue', {'sources': [src]}))

    def _raw(self):
        status, data = self.server.json('POST', '/api/raw/settings', {'paths': {'braw': str(self.decoder)}})
        self.assertEqual(status, 200, data)
        return self.link(self.braw)['src']

    def test_a_camera_raw_decode_in_a_request(self):
        src = self._raw()
        working = self.kill_during(lambda command: 'splice-braw-decode' in command,
                                   lambda: self.server.json('POST', '/api/raw/preview', {'src': src, 'rawSettings': {'exposure': 1}},
                                                            timeout=300))
        self.assertTrue(any('splice-braw-decode' in command for command in working.values()))

    @with_a_helper
    def test_a_camera_raw_decode_in_the_background_queue(self):
        src = self._raw()
        self.kill_during(lambda command: 'splice-braw-decode' in command,
                         lambda: self.server.json('POST', '/api/ingest/enqueue', {'sources': [src]}))

    def _vendor(self):
        status, data = self.server.json('POST', '/api/raw/settings', {'paths': {'r3d': str(self.redline)}})
        self.assertEqual(status, 200, data)
        return self.link(self.r3d)

    @with_a_helper
    def test_a_vendor_raw_tool_in_the_background_queue(self):
        src = self._vendor()['src']
        self.kill_during(lambda command: 'REDline' in command and 'helper-of' not in command,
                         lambda: self.server.json('POST', '/api/ingest/enqueue', {'sources': [src]}))

    @with_a_helper
    def test_a_vendor_raw_tool_in_an_export(self):
        project = self._project(self._vendor(), 'Vendor RAW export', duration=10)
        self.kill_during(lambda command: 'REDline' in command and 'helper-of' not in command,
                         lambda: self.server.json('POST', '/api/exports', {'project': project, 'options': {'codec': 'h264'}}))

    @with_a_helper
    def test_a_camera_raw_export(self):
        self._raw()
        project = self._project(self.link(self.braw), 'RAW export', duration=20)
        self.kill_during(lambda command: 'splice-braw-decode' in command,
                         lambda: self.server.json('POST', '/api/exports', {'project': project, 'options': {'codec': 'h264'}}))


def _quietly(call):
    try:
        call()
    except (OSError, ValueError, json.JSONDecodeError):
        pass  # the server was killed mid-request


def _alive(pid):
    try:
        return (Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()[0]) not in 'ZX'
    except OSError:
        return False


if __name__ == '__main__':
    unittest.main()
