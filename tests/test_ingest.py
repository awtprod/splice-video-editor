"""Background ingest: linking is metadata only, and edit proxies build in a parallel, low-priority,
cancellable, durable queue (proxy_jobs.py) that exports never wait for."""
import json
import os
from pathlib import Path
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / 'tests'))

from media_proxy import browser_playback  # noqa: E402
import raw_fixtures  # noqa: E402
from test_media_server import ServerProcess  # noqa: E402

POSIX = os.name == 'posix' and Path('/proc').is_dir()
FFMPEG = shutil.which('ffmpeg')
FFPROBE = shutil.which('ffprobe')

# Proxy encodes (their output is in a .ingest- staging folder) run at the input's real time in
# "slow" mode, so a job stays running long enough to watch, cancel or interrupt; "fail" makes
# them fail. Every other FFmpeg run (probes, exports) is the real one at full speed.
WRAPPER = f'''#!/bin/sh
mode=$(cat "$(dirname "$0")/mode" 2>/dev/null)
case "$*" in *"/.ingest-"*) ;; *) exec "{FFMPEG}" "$@";; esac
if [ "$mode" = fail ]; then echo "simulated encoder failure" >&2; exit 1; fi
if [ "$mode" = slow ]; then
  first=$1; shift
  set -- "$first" -re "$@"
fi
exec "{FFMPEG}" "$@"
'''


def make_prores(path, seconds, size='320x180'):
    subprocess.run([FFMPEG, '-nostdin', '-v', 'error', '-y', '-f', 'lavfi', '-i', f'testsrc2=s={size}:r=25:d={seconds}',
                    '-f', 'lavfi', '-i', f'sine=f=440:r=48000:d={seconds}', '-c:v', 'prores_ks', '-profile:v', '0',
                    '-c:a', 'pcm_s16le', '-shortest', str(path)], check=True)


def encoder_processes(data):
    """FFmpeg processes writing a background proxy into ``data`` (a test's own data folder, so runs
    in parallel never see each other's encoders): pid -> nice value. By folder, not by process
    tree: an encoder that outlives a killed server is re-parented and leaves the tree."""
    staging = os.fsencode(str(Path(data).resolve() / 'media' / '.ingest-'))
    found = {}
    for entry in Path('/proc').iterdir():
        if not entry.name.isdigit():
            continue
        try:
            command = (entry / 'cmdline').read_bytes().split(b'\0')
            fields = (entry / 'stat').read_text().rsplit(')', 1)[1].split()
        except OSError:
            continue
        if any(part.startswith(staging) for part in command) and command[0].endswith(b'ffmpeg') and fields[0] not in 'ZX':
            found[int(entry.name)] = int(fields[16])
    return found


def worker_processes(data):
    """proxy_worker.py processes started for ``data``'s server (their job names its staging folder)."""
    staging = os.fsencode(str(Path(data).resolve() / 'media' / '.ingest-'))
    found = []
    for entry in Path('/proc').iterdir():
        if not entry.name.isdigit():
            continue
        try:
            command = (entry / 'cmdline').read_bytes().split(b'\0')
            state = (entry / 'stat').read_text().rsplit(')', 1)[1].split()[0]
        except OSError:
            continue
        if any(part.endswith(b'proxy_worker.py') for part in command) and any(staging in part for part in command) \
                and state not in 'ZX':
            found.append(int(entry.name))
    return found


class BrowserPlayback(unittest.TestCase):
    """What Chromium decodes as it is, measured with test clips (media_proxy.BROWSER_*)."""

    def test_camera_formats(self):
        cases = {
            ('.mov', 'h264', 'yuv420p', 'pcm_s24le'): (True, True),   # Canon/Sony/Panasonic/iPhone MOV
            ('.mov', 'h264', 'yuv420p', 'pcm_s16be'): (True, True),
            ('.mp4', 'h264', 'yuvj420p', 'aac'): (True, True),
            ('.webm', 'vp9', 'yuv420p', 'opus'): (True, True),
            ('.mp4', 'av1', 'yuv420p', 'aac'): (True, True),
            ('.mov', 'prores', 'yuv422p10le', 'pcm_s24le'): (False, True),  # no picture
            ('.mxf', 'dnxhd', 'yuv422p', 'pcm_s16le'): (False, False),      # not demuxed
            ('.mts', 'h264', 'yuv420p', 'ac3'): (False, False),
            ('.mp4', 'hevc', 'yuv420p', 'aac'): (False, True),              # platform-dependent picture
            ('.mov', 'h264', 'yuv422p10le', 'pcm_s24le'): (False, True),    # 10-bit 4:2:2 H.264
            ('.m4v', 'h264', 'yuv420p', 'alac'): (True, False),
            ('.wav', None, None, 'pcm_s24le'): (True, True),
        }
        for (suffix, video, pixels, audio), (picture, sound) in cases.items():
            self.assertEqual(browser_playback(suffix, video, pixels, audio), {'picture': picture, 'sound': sound},
                             (suffix, video, pixels, audio))
        self.assertEqual(browser_playback('.jpg', 'mjpeg', 'yuvj420p', None)['picture'], False, 'stills loop as a proxy')


@unittest.skipUnless(FFMPEG and FFPROBE, 'FFmpeg and ffprobe are needed')
class IngestQueue(unittest.TestCase):
    def setUp(self):
        self.temp = Path(tempfile.mkdtemp(prefix='splice-ingest-'))
        self.addCleanup(shutil.rmtree, self.temp, True)
        self.data = self.temp / 'data'
        self.card = self.temp / 'card'
        self.card.mkdir()
        self.tools = self.temp / 'tools'
        self.tools.mkdir()
        wrapper = self.tools / 'ffmpeg'
        wrapper.write_text(WRAPPER)
        wrapper.chmod(wrapper.stat().st_mode | stat.S_IXUSR)
        (self.tools / 'ffprobe').symlink_to(FFPROBE) if POSIX else None
        self.servers = []

    def tearDown(self):
        for server in self.servers:
            server.close()
        if POSIX:
            left = self.encoders()
            for pid in left:  # never leave one running, even when the test fails
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            self.assertEqual(left, {}, 'a proxy encoder outlived its test')

    def encoders(self):
        return encoder_processes(self.data)

    def mode(self, value):
        (self.tools / 'mode').write_text(value)

    def start(self, wrapped=True):
        env = {'SPLICE_FFMPEG_DIR': str(self.tools)} if wrapped and POSIX else {}
        server = ServerProcess(self.data, env=env)
        self.servers.append(server)
        return server

    def link(self, server, paths):
        status, data = server.json('POST', '/api/media/link', {'paths': [str(p) for p in paths], 'describe': True})
        self.assertEqual(status, 200, data)
        for entry in data['files']:
            self.assertNotIn('error', entry)
        return data['files']

    def jobs(self, server):
        status, data = server.json('GET', '/api/ingest/jobs')
        self.assertEqual(status, 200, data)
        return {job['src']: job for job in data['jobs']}

    def wait(self, server, predicate, timeout=60, message='the queue did not get there'):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            jobs = self.jobs(server)
            if predicate(jobs):
                return jobs
            time.sleep(.1)
        self.fail(f'{message}: {jobs}')

    def staging(self):
        media = self.data / 'media'
        return sorted(p.name for p in media.iterdir() if p.name.startswith('.ingest-')) if media.is_dir() else []

    def test_fifty_files_link_in_under_two_seconds(self):
        source = self.card / 'A001.mov'
        make_prores(source, 2)
        paths = [source] + [self.card / f'A{n:03}.mov' for n in range(2, 51)]
        for path in paths[1:]:
            shutil.copy(source, path)
        server = self.start(wrapped=False)
        started = time.monotonic()
        files = self.link(server, paths)
        elapsed = time.monotonic() - started
        self.assertEqual(len(files), 50)
        for entry in files:
            self.assertTrue(entry['info']['proxyRecommended'])
            self.assertFalse(entry['info']['browserPlayable'])
            self.assertEqual(entry['info']['videoCodec'], 'prores')
        self.assertLess(elapsed, 2.0, f'linking 50 camera files took {elapsed:.2f} s')
        # Linking built nothing: no proxy, no encoder.
        media = self.data / 'media'
        self.assertEqual(sorted(p.name for p in media.iterdir() if p.is_dir()) if media.is_dir() else [], [])
        print(f'\nlinked and probed 50 ProRes files in {elapsed:.2f} s', file=sys.stderr)

    def test_browser_playable_sources_get_no_proxy(self):
        mov = self.card / 'phone.mov'
        subprocess.run([FFMPEG, '-nostdin', '-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=s=320x180:r=25:d=1',
                        '-f', 'lavfi', '-i', 'sine=d=1', '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-c:a', 'pcm_s24le',
                        '-shortest', str(mov)], check=True)
        server = self.start(wrapped=False)
        entry, = self.link(server, [mov])
        self.assertEqual((entry['info']['browserPlayable'], entry['info']['proxyRecommended']), (True, False))
        status, data = server.json('POST', '/api/ingest/enqueue', {'sources': [entry['src']]})
        self.assertEqual((status, data['jobs'][0]['state']), (200, 'none'))

    @unittest.skipUnless(POSIX, 'process groups and /proc')
    def test_proxies_build_in_parallel_at_low_priority(self):
        self.mode('slow')
        paths = [self.card / f'B{n}.mov' for n in range(4)]
        for path in paths:
            make_prores(path, 4)
        server = self.start()
        status, settings = server.json('POST', '/api/ingest/settings', {'concurrency': 3})
        self.assertEqual((status, settings['concurrency']), (200, 3), settings)
        self.assertEqual(server.json('POST', '/api/ingest/settings', {'concurrency': 0})[0], 400)
        sources = [entry['src'] for entry in self.link(server, paths)]
        started = time.monotonic()
        status, data = server.json('POST', '/api/ingest/enqueue', {'sources': sources})
        self.assertEqual(status, 200, data)
        self.assertEqual({job['state'] for job in data['jobs']}, {'queued'})
        jobs = self.wait(server, lambda jobs: sum(j['state'] == 'running' for j in jobs.values()) == 3, 20)
        self.assertEqual(sum(j['state'] == 'queued' for j in jobs.values()), 1, 'never more than the concurrency')
        end = time.monotonic() + 10
        while len(self.encoders()) < 3 and time.monotonic() < end:
            time.sleep(.05)
        encoders = self.encoders()
        self.assertEqual(len(encoders), 3, encoders)
        self.assertTrue(all(nice >= 10 for nice in encoders.values()), f'encoders must run at low priority: {encoders}')
        jobs = self.wait(server, lambda jobs: all(j['state'] == 'ready' for j in jobs.values()), 60)
        elapsed = time.monotonic() - started
        # Three at once, then one: about two source lengths at real time, not four.
        self.assertLess(elapsed, 4 * 4 - 2, f'{elapsed:.1f} s for four 4 s proxies')
        for job in jobs.values():
            probe = json.loads(subprocess.run([FFPROBE, '-v', 'error', '-show_streams', '-of', 'json',
                                               str(self.data / 'media' / job['result'].split('/', 2)[2])],
                                              capture_output=True, check=True).stdout)
            self.assertEqual([s['codec_name'] for s in probe['streams']], ['h264', 'aac'])
            status, _, _ = server.request('HEAD', job['result'], element=True)
            self.assertEqual(status, 200)
        self.assertEqual(self.staging(), [])

    @unittest.skipUnless(POSIX, 'process groups and /proc')
    def test_cancel_kills_the_encoder_and_removes_its_partial_file(self):
        self.mode('slow')
        paths = [self.card / 'C0.mov', self.card / 'C1.mov']
        for path in paths:
            make_prores(path, 30)
        server = self.start()
        server.json('POST', '/api/ingest/settings', {'concurrency': 1})
        sources = [entry['src'] for entry in self.link(server, paths)]
        server.json('POST', '/api/ingest/enqueue', {'sources': sources})
        self.wait(server, lambda jobs: jobs[sources[0]]['state'] == 'running' and jobs[sources[0]]['progress'] > 0.02, 30)
        partial = [p for p in (self.data / 'media').glob('.ingest-*/edit.mp4')]
        self.assertTrue(partial and partial[0].stat().st_size > 0, 'the encoder is writing its partial proxy')
        self.assertTrue(self.encoders())
        jobs = {job['src']: job for job in server.json('POST', '/api/ingest/cancel', {'ids': [self.jobs(server)[sources[0]]['id']]})[1]['jobs']}
        # The reply comes once the job is finished: no encoder, no partial file, no staging folder.
        self.assertEqual(jobs[sources[0]]['state'], 'cancelled')
        self.assertEqual(self.encoders(), {})
        self.assertFalse(partial[0].exists())
        # The next queued job starts; cancel all stops it the same way.
        self.wait(server, lambda jobs: jobs[sources[1]]['state'] == 'running', 30)
        jobs = {job['src']: job for job in server.json('POST', '/api/ingest/cancel', {'all': True})[1]['jobs']}
        self.assertEqual({j['state'] for j in jobs.values()}, {'cancelled'})
        self.assertEqual(self.encoders(), {})
        self.assertEqual(self.staging(), [])
        self.assertFalse(any((self.data / 'media').glob('*/edit.mp4')), 'no proxy was stored')
        # Retry builds it after all.
        self.mode('normal')
        server.json('POST', '/api/ingest/retry', {'ids': [jobs[sources[1]]['id']]})
        self.wait(server, lambda jobs: jobs[sources[1]]['state'] == 'ready', 60)

    @unittest.skipUnless(POSIX, 'process groups and /proc')
    def test_a_failed_proxy_reports_why_and_retries(self):
        self.mode('fail')
        path = self.card / 'D0.mov'
        make_prores(path, 1)
        server = self.start()
        src = self.link(server, [path])[0]['src']
        server.json('POST', '/api/ingest/enqueue', {'sources': [src]})
        jobs = self.wait(server, lambda jobs: jobs[src]['state'] == 'failed', 30)
        self.assertIn('simulated encoder failure', jobs[src]['error'])
        self.assertEqual(self.staging(), [])
        self.mode('normal')
        server.json('POST', '/api/ingest/retry', {'ids': [jobs[src]['id']]})
        self.wait(server, lambda jobs: jobs[src]['state'] == 'ready', 60)

    def test_a_source_unreadable_when_queued_gets_a_job_that_retries(self):
        """A file that cannot be read when its proxy is queued (moved away after linking) fails
        with an id like any job, so its Retry button works, and retrying reads the source again."""
        path = self.card / 'H0.mov'
        make_prores(path, 1)
        server = self.start(wrapped=False)
        src = self.link(server, [path])[0]['src']
        away = self.card / 'moved away.mov'
        path.rename(away)
        status, data = server.json('POST', '/api/ingest/enqueue', {'sources': [src]})
        self.assertEqual(status, 200, data)
        job, = data['jobs']
        self.assertEqual(job['state'], 'failed')
        self.assertIsInstance(job['id'], str)
        self.assertRegex(job['id'], r'^[a-z0-9]{32}$')
        self.assertTrue(job['error'])
        self.assertEqual(self.jobs(server)[src]['id'], job['id'], 'the queue lists it, so the window can show it')
        # Retry while the file is still away: a 200 and a failed job again, not a 400.
        status, data = server.json('POST', '/api/ingest/retry', {'ids': [job['id']]})
        self.assertEqual(status, 200, data)
        self.assertEqual(self.jobs(server)[src]['state'], 'failed')
        # The file is back: Retry queues and builds its proxy, and only one job is left for it.
        away.rename(path)
        status, data = server.json('POST', '/api/ingest/retry', {'ids': [self.jobs(server)[src]['id']]})
        self.assertEqual(status, 200, data)
        jobs = self.wait(server, lambda jobs: jobs[src]['state'] == 'ready', 60)
        self.assertRegex(jobs[src]['result'], r'^/media/[a-f0-9]{32}/edit\.mp4$')
        status, data = server.json('GET', '/api/ingest/jobs')
        self.assertEqual([j['src'] for j in data['jobs']].count(src), 1, data['jobs'])
        # It survives a restart as a normal job.
        server.close()
        self.servers.remove(server)
        again = self.start(wrapped=False)
        self.assertEqual(self.jobs(again)[src]['state'], 'ready')

    @unittest.skipUnless(POSIX, 'process groups, signals and /proc')
    def test_jobs_resume_after_the_server_is_killed_or_stopped(self):
        self.mode('slow')
        paths = [self.card / 'E0.mov', self.card / 'E1.mov']
        for path in paths:
            make_prores(path, 30)
        server = self.start()
        server.json('POST', '/api/ingest/settings', {'concurrency': 1})
        sources = [entry['src'] for entry in self.link(server, paths)]
        server.json('POST', '/api/ingest/enqueue', {'sources': sources})
        self.wait(server, lambda jobs: jobs[sources[0]]['state'] == 'running' and jobs[sources[0]]['progress'] > 0.02, 30)
        self.assertTrue(self.staging())
        # A crash: the encoder must not outlive the server, and its partial folder is left behind.
        server.process.send_signal(signal.SIGKILL)
        server.process.wait(10)
        end = time.monotonic() + 5
        while self.encoders() and time.monotonic() < end:
            time.sleep(.05)
        self.assertEqual(self.encoders(), {}, 'the encoder outlived a killed server')
        self.assertTrue(self.staging(), 'a killed server leaves its staging folder for the next start')
        # The next start removes it and builds both proxies, in order.
        self.mode('normal')
        second = self.start()
        self.assertEqual(self.staging() and [name for name in self.staging()], [])
        jobs = self.wait(second, lambda jobs: all(jobs[s]['state'] == 'ready' for s in sources), 90)
        self.assertEqual(len({j['result'] for j in jobs.values()}), 2)
        # A clean stop (the desktop window closing) keeps a running job queued for the next start.
        third_paths = [self.card / 'E2.mov']
        make_prores(third_paths[0], 30)
        self.mode('slow')
        second.close()
        third = self.start()
        src = self.link(third, third_paths)[0]['src']
        third.json('POST', '/api/ingest/enqueue', {'sources': [src]})
        self.wait(third, lambda jobs: jobs[src]['state'] == 'running', 30)
        third.close()
        self.assertEqual(self.encoders(), {})
        self.assertEqual(self.staging(), [])
        saved = json.loads((self.data / 'proxy-jobs.json').read_text())
        self.assertEqual({job['src']: job['state'] for job in saved['jobs']}[src], 'queued')
        self.mode('normal')
        fourth = self.start()
        self.wait(fourth, lambda jobs: jobs[src]['state'] == 'ready', 90)

    @unittest.skipUnless(POSIX, 'process groups, signals and /proc')
    def test_no_encoder_survives_a_killed_server_at_full_speed(self):
        """SIGKILL the server while four real full-speed encodes run (no -re: FFmpeg writes progress
        constantly, so the worker meets the broken pipe first). Ten times: no encoder and no worker
        may be left, not even briefly."""
        # A minute of 1080p ProRes (ten seconds made, looped by stream copy): each full-speed encode
        # takes several seconds, so an encoder left running would still be running when checked.
        # The other three are hard links: other paths (other proxies) without more disk.
        piece, source = self.card / 'piece.mov', self.card / 'G0.mov'
        make_prores(piece, 10, size='1920x1080')
        subprocess.run([FFMPEG, '-nostdin', '-v', 'error', '-y', '-stream_loop', '5', '-i', str(piece), '-c', 'copy',
                        str(source)], check=True)
        paths = [source] + [self.card / f'G{n}.mov' for n in range(1, 4)]
        for path in paths[1:]:
            os.link(source, path)
        for attempt in range(10):
            with self.subTest(attempt=attempt):
                self.data = self.temp / f'data-{attempt}'
                server = self.start(wrapped=False)
                server.json('POST', '/api/ingest/settings', {'concurrency': 4})
                sources = [entry['src'] for entry in self.link(server, paths)]
                status, data = server.json('POST', '/api/ingest/enqueue', {'sources': sources})
                self.assertEqual(status, 200, data)
                self.wait(server, lambda jobs: all(jobs[s]['state'] == 'running' and jobs[s]['progress'] > 0 for s in sources),
                          30, 'four encodes running')
                end = time.monotonic() + 10
                while len(self.encoders()) < 4 and time.monotonic() < end:
                    time.sleep(.02)
                self.assertEqual(len(self.encoders()), 4, 'four FFmpeg encoders at once')
                self.assertEqual(len(worker_processes(self.data)), 4)
                server.process.send_signal(signal.SIGKILL)
                server.process.wait(10)
                # A worker meets the broken pipe at FFmpeg's next progress report (every 0.5 s) or its
                # watch thread sees the server gone (every 0.5 s); either kills the group at once.
                time.sleep(1.5)
                left, workers = self.encoders(), worker_processes(self.data)
                for pid in [*left, *workers]:
                    try:
                        os.kill(pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                self.assertEqual(left, {}, f'attempt {attempt}: FFmpeg outlived the killed server')
                self.assertEqual(workers, [], f'attempt {attempt}: a proxy worker outlived the killed server')
                self.assertNotIn('Traceback', server.logs())
                server.close()
                self.servers.remove(server)

    @unittest.skipUnless(POSIX, 'process groups and /proc')
    def test_exports_read_originals_and_never_wait_for_proxies(self):
        self.mode('slow')
        path = self.card / 'F0.mov'
        make_prores(path, 30)
        server = self.start()
        entry, = self.link(server, [path])
        server.json('POST', '/api/ingest/enqueue', {'sources': [entry['src']]})
        self.wait(server, lambda jobs: jobs[entry['src']]['state'] == 'running', 30)
        # The editor sends the original as the source of a clip whose proxy is still building.
        project = dict(name='While proxies build', width=320, height=180, fps=25,
                       media=[dict(id='m', name='F0.mov', src=entry['src'], originalSrc=entry['src'], proxyPending=True,
                                   **entry['info'])],
                       clips=[dict(id='c', mediaId='m', type='video', track=1, start=0, duration=2, **{'in': 1})])
        started = time.monotonic()
        status, data = server.json('POST', '/api/exports', {'project': project, 'options': {'codec': 'h264'}})
        self.assertEqual(status, 202, data)
        end = time.monotonic() + 60
        while time.monotonic() < end:
            status, job = server.json('GET', f'/api/exports/{data["id"]}')
            if job.get('state') != 'rendering':
                break
            time.sleep(.2)
        self.assertEqual(job['state'], 'complete', job)
        self.assertLess(time.monotonic() - started, 30, 'the export waited for the proxy')
        self.assertEqual(self.jobs(server)[entry['src']]['state'], 'running', 'the proxy was still building')
        server.json('POST', '/api/ingest/cancel', {'all': True})



# A camera RAW decoder speaking Splice's CLI contract (raw_fixtures.write_mock_raw_cli), slowed to
# `delay` seconds a frame. Like a vendor decoder it ignores SIGPIPE and write errors and keeps
# going, so only a kill stops it. It logs its settings and records its pid.
SLOW_DECODER = r"""#!{python}
import argparse, json, os, signal, struct, sys, time
signal.signal(signal.SIGPIPE, signal.SIG_IGN)
parser = argparse.ArgumentParser()
for name in ('--input', '--pix-fmt', '--decode-using', '--colorspace', '--gamma', '--quality', '--output'):
    parser.add_argument(name)
for name in ('--width', '--height', '--start-frame', '--frames', '--iso', '--kelvin', '--highlight-recovery'):
    parser.add_argument(name, type=int, default=0)
for name in ('--exposure', '--tint'):
    parser.add_argument(name, type=float, default=0.0)
args = parser.parse_args()
folder = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(folder, 'decoder-%d.json' % os.getpid()), 'w') as log:
    json.dump(vars(args), log)
delay = float(open(os.path.join(folder, 'delay')).read())
level = max(0, min(65535, int(16384 * 2 ** args.exposure)))
frame = struct.pack('<HHH', level, level, level) * (args.width * args.height)
for index in range(args.frames):
    try:
        sys.stdout.buffer.write(frame)
        sys.stdout.buffer.flush()
    except OSError:
        pass
    time.sleep(delay)
"""


def processes_mentioning(text):
    """Live processes whose command line mentions ``text``: pid -> (command, nice)."""
    needle = os.fsencode(str(text))
    found = {}
    for entry in Path('/proc').iterdir():
        if not entry.name.isdigit() or int(entry.name) == os.getpid():
            continue
        try:
            command = (entry / 'cmdline').read_bytes()
            fields = (entry / 'stat').read_text().rsplit(')', 1)[1].split()
        except OSError:
            continue
        if needle in command and fields[0] not in 'ZX':
            # The whole command line: callers look for arguments that a long TMPDIR pushes far along it.
            found[int(entry.name)] = (command.replace(b'\0', b' ').decode(errors='replace'), int(fields[16]))
    return found


@unittest.skipUnless(FFMPEG and FFPROBE and POSIX, 'FFmpeg, ffprobe, process groups and /proc')
class RawIngestQueue(unittest.TestCase):
    """Camera RAW proxies are decoded by the background queue, never while linking: in parallel at
    low priority, with progress, cancel, retry, resume after a restart, and a fresh proxy (the
    stale one cancelled) when a clip's RAW settings change."""

    def setUp(self):
        self.temp = Path(tempfile.mkdtemp(prefix='splice-raw-ingest-'))
        self.addCleanup(shutil.rmtree, self.temp, True)
        self.data = self.temp / 'data'
        self.card = self.temp / 'card'
        self.card.mkdir()
        self.tools = self.temp / 'decoder'
        self.tools.mkdir()
        self.decoder = self.tools / 'splice-braw-decode'
        self.decoder.write_text(SLOW_DECODER.replace('{python}', sys.executable))
        self.decoder.chmod(0o755)
        self.delay(0)
        self.servers = []

    def tearDown(self):
        for server in self.servers:
            server.close()
        left = processes_mentioning(self.temp)
        for pid in left:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        self.assertEqual(left, {}, 'a RAW decoder or encoder outlived its test')

    def delay(self, seconds):
        (self.tools / 'delay').write_text(str(seconds))

    def start(self):
        server = ServerProcess(self.data)
        self.servers.append(server)
        status, data = server.json('POST', '/api/raw/settings', {'paths': {'braw': str(self.decoder)}})
        self.assertEqual(status, 200, data)
        return server

    def braw(self, name, seconds=0.5):
        return raw_fixtures.write_synthetic_braw(self.card / name, width=64, height=36, fps=24, duration=seconds,
                                                 with_audio=False, with_sidecar=False)

    def link(self, server, paths):
        status, data = server.json('POST', '/api/media/link', {'paths': [str(p) for p in paths], 'describe': True})
        self.assertEqual(status, 200, data)
        for entry in data['files']:
            self.assertNotIn('error', entry)
        return data['files']

    def enqueue(self, server, sources):
        status, data = server.json('POST', '/api/ingest/enqueue', {'sources': sources})
        self.assertEqual(status, 200, data)
        return data['jobs']

    def job(self, server, identifier):
        status, data = server.json('GET', '/api/ingest/jobs')
        self.assertEqual(status, 200, data)
        return next((job for job in data['jobs'] if job['id'] == identifier), None)

    def wait(self, server, identifier, predicate, timeout=60, message='the job did not get there'):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            job = self.job(server, identifier)
            if job and predicate(job):
                return job
            time.sleep(.1)
        self.fail(f'{message}: {job}')

    def decoders(self):
        return {pid: entry for pid, entry in processes_mentioning(self.decoder).items() if '--input' in entry[0]}

    def encoders(self):
        return {pid: entry for pid, entry in processes_mentioning(self.data / 'media').items()
                if 'ffmpeg' in entry[0].split(' ', 1)[0]}

    def logged_exposures(self):
        return sorted(json.loads(path.read_text())['exposure'] for path in self.tools.glob('decoder-*.json'))

    def test_linking_raw_is_metadata_only_and_the_queue_decodes_in_parallel_at_low_priority(self):
        first = self.braw('A001_C001.braw', 4)
        paths = [first] + [self.card / f'A001_C{n:03}.braw' for n in range(2, 31)]
        for path in paths[1:]:
            shutil.copy(first, path)
        server = self.start()
        started = time.monotonic()
        files = self.link(server, paths)
        elapsed = time.monotonic() - started
        self.assertLess(elapsed, 2.0, f'linking 30 RAW clips took {elapsed:.2f} s')
        for entry in files:
            self.assertTrue(entry['info']['raw'])
            self.assertTrue(entry['info']['proxyRecommended'])
        self.assertEqual(list(self.tools.glob('decoder-*.json')), [], 'linking ran the RAW decoder')
        media = self.data / 'media'
        self.assertEqual([p.name for p in media.iterdir() if p.is_dir()] if media.is_dir() else [], [],
                         'linking built a proxy')
        print(f'\nlinked and probed 30 RAW clips in {elapsed:.2f} s', file=sys.stderr)
        # The queue decodes them: three at once, at low priority, with progress.
        self.delay(0.05)
        server.json('POST', '/api/ingest/settings', {'concurrency': 3})
        jobs = self.enqueue(server, [entry['src'] for entry in files[:4]])
        self.assertEqual({job['state'] for job in jobs}, {'queued'})
        self.assertTrue(all(job['raw'] and not job['preview'] for job in jobs), jobs)
        end = time.monotonic() + 20
        while len(self.decoders()) < 3 and time.monotonic() < end:
            time.sleep(.05)
        decoders = self.decoders()
        self.assertEqual(len(decoders), 3, decoders)
        self.assertTrue(all(nice >= 10 for _, nice in decoders.values()), f'decoders must run at low priority: {decoders}')
        self.wait(server, jobs[0]['id'], lambda job: job['state'] == 'running' and 0 < job['progress'] < 1, 30,
                  'progress is reported')
        for job in jobs:
            done = self.wait(server, job['id'], lambda job: job['state'] == 'ready', 60)
            self.assertRegex(done['result'], r'^/media/[a-f0-9]{32}/edit\.mp4$')
            status, _, _ = server.request('HEAD', done['result'], element=True)
            self.assertEqual(status, 200)
        self.assertEqual(self.encoders(), {})
        self.assertFalse(any(media.glob('.ingest-*')))

    def test_cancel_stops_the_decoder_and_its_encoder_and_retry_builds_it(self):
        path = self.braw('B001_C001.braw', 20)
        server = self.start()
        src = self.link(server, [path])[0]['src']
        self.delay(0.05)
        job, = self.enqueue(server, [src])
        self.wait(server, job['id'], lambda job: job['state'] == 'running' and job['progress'] > 0.01, 30)
        self.assertTrue(self.decoders())
        self.assertTrue(self.encoders())
        status, data = server.json('POST', '/api/ingest/cancel', {'ids': [job['id']]})
        self.assertEqual(status, 200, data)
        self.assertEqual(next(j for j in data['jobs'] if j['id'] == job['id'])['state'], 'cancelled')
        # The reply comes once the decoder, its encoder and the staging folder are gone.
        self.assertEqual(self.decoders(), {})
        self.assertEqual(self.encoders(), {})
        self.assertFalse(any((self.data / 'media').glob('.ingest-*')))
        self.delay(0)
        server.json('POST', '/api/ingest/retry', {'ids': [job['id']]})
        self.wait(server, job['id'], lambda job: job['state'] == 'ready', 60)

    def test_cancel_stops_a_vendor_tool_and_everything_it_started(self):
        """REDline-style tools write frames to files and are run to completion (raw_decode._run_tool).
        In the queue they stay in the worker's process group, so cancel kills what they started too
        (here a helper process of the tool), not only the tool."""
        clip = raw_fixtures.write_synthetic_r3d(self.card / 'E001_C001.r3d', width=64, height=36, frames=240)
        tool = self.tools / 'REDline'
        tool.write_text(f"""#!{sys.executable}
import os, subprocess, sys, time
helper = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(300)', {str(self.tools)!r}])
open({str(self.tools / 'helper.pid')!r}, 'w').write(str(helper.pid))
time.sleep(300)
""")
        tool.chmod(0o755)
        server = self.start()
        status, data = server.json('POST', '/api/raw/settings', {'paths': {'r3d': str(tool)}})
        self.assertEqual(status, 200, data)
        src = self.link(server, [clip])[0]['src']
        job, = self.enqueue(server, [src])
        record = self.tools / 'helper.pid'
        end = time.monotonic() + 30
        while not (record.is_file() and record.read_text()) and time.monotonic() < end:
            time.sleep(.05)
        helper = int(record.read_text())
        self.assertIn(helper, processes_mentioning(self.tools))
        status, data = server.json('POST', '/api/ingest/cancel', {'ids': [job['id']]})
        self.assertEqual(next(j for j in data['jobs'] if j['id'] == job['id'])['state'], 'cancelled')
        end = time.monotonic() + 5
        while processes_mentioning(self.tools) and time.monotonic() < end:
            time.sleep(.05)
        self.assertEqual(processes_mentioning(self.tools), {}, 'the tool or its helper outlived the cancel')

    def test_a_settings_change_queues_a_fresh_proxy_and_cancels_the_stale_one(self):
        path = self.braw('C001_C001.braw', 20)
        server = self.start()
        src = self.link(server, [path])[0]['src']
        self.delay(0.05)
        first, = self.enqueue(server, [{'src': src, 'rawSettings': {'exposure': 1}}])
        self.assertTrue(first['preview'])
        self.assertEqual(first['rawSettings']['exposure'], 1)
        self.wait(server, first['id'], lambda job: job['state'] == 'running' and job['progress'] > 0.01, 30)
        stale = set(self.decoders())
        self.assertEqual(len(stale), 1)
        self.delay(0)
        second, = self.enqueue(server, [{'src': src, 'rawSettings': {'exposure': 2}, 'replaces': [first['id']]}])
        self.assertNotEqual(second['id'], first['id'])
        # The stale decode is cancelled before the reply, its processes gone.
        self.assertEqual(self.job(server, first['id'])['state'], 'cancelled')
        self.assertFalse(stale & set(self.decoders()), 'the stale RAW decoder is still running')
        done = self.wait(server, second['id'], lambda job: job['state'] == 'ready', 60)
        self.assertEqual(self.logged_exposures(), [1.0, 2.0])
        # A replaced id that is not a preview of this source (the default proxy, another source)
        # is never cancelled.
        self.delay(0.05)
        default, = self.enqueue(server, [src])
        self.assertFalse(default['preview'])
        third, = self.enqueue(server, [{'src': src, 'rawSettings': {'exposure': 3}, 'replaces': [default['id'], 'f' * 32]}])
        self.assertIn(self.job(server, default['id'])['state'], ('queued', 'running'))
        # The editor cancels a settings job that newer settings replaced before its id came back
        # (media-store.js) the same way: only clip-settings jobs, never the default proxy.
        status, data = server.json('POST', '/api/ingest/cancel', {'ids': [default['id'], third['id']], 'superseded': True})
        self.assertEqual(status, 200, data)
        self.assertIn(self.job(server, default['id'])['state'], ('queued', 'running'))
        self.assertEqual(self.job(server, third['id'])['state'], 'cancelled')
        status, data = server.json('POST', '/api/ingest/cancel', {'all': True})
        self.assertEqual(status, 200, data)
        self.assertNotEqual(done['result'], None)

    def test_a_raw_job_resumes_with_its_settings_after_the_server_is_killed(self):
        path = self.braw('D001_C001.braw', 20)
        server = self.start()
        src = self.link(server, [path])[0]['src']
        self.delay(0.05)
        job, = self.enqueue(server, [{'src': src, 'rawSettings': {'exposure': 1.5}}])
        self.wait(server, job['id'], lambda job: job['state'] == 'running' and job['progress'] > 0.01, 30)
        server.process.send_signal(signal.SIGKILL)
        server.process.wait(10)
        end = time.monotonic() + 5
        while (self.decoders() or self.encoders()) and time.monotonic() < end:
            time.sleep(.05)
        self.assertEqual(self.decoders(), {}, 'the RAW decoder outlived the killed server')
        self.assertEqual(self.encoders(), {}, 'the RAW encoder outlived the killed server')
        self.delay(0)
        for old in self.tools.glob('decoder-*.json'):
            old.unlink()
        second = self.start()
        done = self.wait(second, job['id'], lambda job: job['state'] == 'ready', 60)
        self.assertEqual(done['rawSettings']['exposure'], 1.5)
        self.assertEqual(self.logged_exposures(), [1.5])
        self.assertFalse(any((self.data / 'media').glob('.ingest-*')))

if __name__ == '__main__':
    unittest.main()
