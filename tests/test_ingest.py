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


if __name__ == '__main__':
    unittest.main()
