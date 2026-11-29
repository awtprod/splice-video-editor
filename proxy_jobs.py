"""The background ingest queue: edit proxies built in parallel, at low priority, after linking.

Linking a camera original only reads its metadata; the editor uses the clip at once and plays the
original wherever the browser decodes it. A proxy is then queued here when the source needs one
(media_proxy.describe's ``proxyRecommended``), and the editor swaps it in when it is ready.

* Parallel: up to ``concurrency`` encodes at once (the "ingest concurrency" setting, at most the
  CPU count), each with ``cpu_count // concurrency`` FFmpeg threads.
* Low priority: every encode runs in proxy_worker.py at nice 10 (BELOW_NORMAL on Windows), so
  editing, playback and exports keep the CPU they need. Exports read originals, never proxies,
  and never wait for this queue.
* Cancel and stop follow export_jobs: POSIX jobs own a process group (the worker's session) and
  the whole group is killed; Windows stops the worker's tree with taskkill /T. A job leaves
  *running* (to cancelled, failed or ready) only once its processes are gone and its staging
  folder is removed. Staging folders are ``.ingest-*`` under the media directory, locked while
  their job runs, so a later start removes the ones a killed server left behind.
* Durable: the job list is kept in ``proxy-jobs.json`` beside the media directory. Jobs queued or
  running when the server stopped are queued again when it starts.
"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import unquote

import splice_platform
from export_jobs import GROUP_EXIT_SECONDS, _stop_group
from media_links import mark
from premiere import MEDIA_ROOT, _playback_url
from render_movie import LOCK_NAME, _lock_exclusive

ROOT = Path(__file__).resolve().parent
STAGING_PREFIX = '.ingest-'
# A job whose encoder reports no progress for this long is stopped and marked failed (Retry).
STALL_SECONDS = 180
MAX_FINISHED = 2000
STATES = ('queued', 'running', 'ready', 'failed', 'cancelled')
BELOW_NORMAL_PRIORITY_CLASS = 0x00004000
CREATE_NEW_PROCESS_GROUP = 0x00000200


def cpu_count():
    return max(1, os.cpu_count() or 1)


def default_concurrency():
    return max(1, min(4, cpu_count() // 4))


def _write_json(path, payload):
    path.parent.mkdir(parents=True, exist_ok=True)
    handle, name = tempfile.mkstemp(dir=path.parent, prefix='.' + path.stem + '-', suffix='.json')
    try:
        with os.fdopen(handle, 'w', encoding='utf-8') as sink:
            json.dump(payload, sink)
        os.replace(name, path)
    except BaseException:
        Path(name).unlink(missing_ok=True)
        raise


def _read_json(path):
    try:
        data = json.loads(path.read_text(encoding='utf-8'))
    except (OSError, ValueError):
        return None
    return data if isinstance(data, dict) else None


def pending_jobs(folder=None):
    """Whether a previous run left proxy jobs queued or running (the server resumes them at start)."""
    saved = _read_json((Path(folder) if folder else MEDIA_ROOT.parent) / 'proxy-jobs.json') or {}
    jobs = saved.get('jobs') if isinstance(saved.get('jobs'), list) else []
    return any(isinstance(job, dict) and job.get('state') in ('queued', 'running') for job in jobs)


class _Staging:
    """A ``.ingest-*`` folder under the media directory, locked while its job runs."""

    def __init__(self):
        MEDIA_ROOT.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.path = Path(tempfile.mkdtemp(prefix=STAGING_PREFIX, dir=MEDIA_ROOT))
        try:
            self._lock = open(self.path / LOCK_NAME, 'a+b')
            _lock_exclusive(self._lock)
        except BaseException:
            shutil.rmtree(self.path, ignore_errors=True)
            raise

    def remove(self, attempts=5):
        """Remove the folder (retrying briefly: a file still closing, a virus scan). Whether it is gone."""
        if self._lock is not None:
            self._lock.close()
            self._lock = None
        for attempt in range(attempts):
            shutil.rmtree(self.path, ignore_errors=True)
            if not self.path.exists():
                return True
            time.sleep(.2 * (attempt + 1))
        return False


def reap_stale_staging():
    """Remove ``.ingest-*`` folders whose job is gone (the server was killed). Returns the count."""
    removed = 0
    if not MEDIA_ROOT.is_dir():
        return 0
    for entry in MEDIA_ROOT.iterdir():
        if not entry.name.startswith(STAGING_PREFIX) or entry.is_symlink() or not entry.is_dir():
            continue
        lock = entry / LOCK_NAME
        try:
            handle = open(lock, 'r+b') if lock.exists() else None
        except OSError:
            continue
        if handle is not None:
            try:
                _lock_exclusive(handle)
            except OSError:
                handle.close()
                continue  # A live job (another Splice on this data folder) owns it.
            handle.close()
        shutil.rmtree(entry, ignore_errors=True)
        removed += not entry.exists()
    return removed


class _Run:
    """One running encode: the worker process, its staging folder and its progress."""

    def __init__(self, job, plan, process, staging, out):
        self.job, self.plan, self.process, self.staging, self.out = job, plan, process, staging, out
        self.progress_at = time.monotonic()
        self.cancelled = False
        self.error = None
        self.finished = threading.Event()


class ProxyQueue:
    def __init__(self, folder=None, server_pid=None):
        folder = Path(folder) if folder else MEDIA_ROOT.parent
        self.path = folder / 'proxy-jobs.json'
        self.settings_path = folder / 'ingest-settings.json'
        self.server_pid = server_pid or os.getpid()
        self.lock = threading.Condition()
        self.jobs = {}
        self.runs = {}
        self.closed = False
        self.thread = None
        settings = _read_json(self.settings_path) or {}
        self.concurrency = self._valid_concurrency(settings.get('concurrency', default_concurrency()), quiet=True)
        reap_stale_staging()
        saved = _read_json(self.path) or {}
        for job in saved.get('jobs', []) if isinstance(saved.get('jobs'), list) else []:
            if not isinstance(job, dict) or not isinstance(job.get('id'), str) or not isinstance(job.get('src'), str):
                continue
            if job.get('state') not in STATES:
                continue
            if job['state'] == 'running':
                job['state'] = 'queued'  # Interrupted by a stop or a crash: start it again.
            if job['state'] == 'ready' and not self._ready_file(job):
                continue
            job['progress'] = 1 if job['state'] == 'ready' else 0
            self.jobs[job['id']] = job
        if any(job['state'] == 'queued' for job in self.jobs.values()):
            self._start()

    # -- settings -----------------------------------------------------------------------------
    @staticmethod
    def _valid_concurrency(value, quiet=False):
        if isinstance(value, bool) or not isinstance(value, int) or not 1 <= value <= cpu_count():
            if quiet:
                return default_concurrency()
            raise ValueError(f'Ingest concurrency is a whole number from 1 to {cpu_count()} (this computer\'s CPU count)')
        return value

    def settings(self):
        return {'concurrency': self.concurrency, 'maxConcurrency': cpu_count(), 'defaultConcurrency': default_concurrency(),
                'threadsPerJob': self._threads()}

    def set_settings(self, payload):
        concurrency = self._valid_concurrency(payload.get('concurrency'))
        with self.lock:
            self.concurrency = concurrency
            _write_json(self.settings_path, {'concurrency': concurrency})
            self.lock.notify_all()
        return self.settings()

    def _threads(self):
        return max(2, min(8, cpu_count() // self.concurrency))

    # -- requests from the editor -------------------------------------------------------------
    @staticmethod
    def _ready_file(job):
        result = job.get('result')
        return isinstance(result, str) and result.startswith('/media/') and \
            (MEDIA_ROOT / unquote(result[len('/media/'):].split('?')[0])).is_file()

    def _public(self, job):
        out = {k: job.get(k) for k in ('id', 'src', 'name', 'state', 'progress', 'error', 'result', 'duration')}
        run = self.runs.get(job['id'])
        if run is not None and run.cancelled:
            out['state'] = 'cancelling'
        return out

    def enqueue(self, sources):
        """Queue the default edit proxy of each source (or report the one already queued or built).
        Returns one job per source, in order; a source that needs no proxy gets ``{'src', 'state':
        'none'}``. A source that cannot be read (moved, unreadable) gets a failed job like any other,
        with an id, so Retry works: retrying it reads the source again (see retry)."""
        from media_proxy import proxy_plan
        if not isinstance(sources, list) or not 0 < len(sources) <= 2000:
            raise ValueError('Choose between 1 and 2000 sources')
        results, added = [], False
        for src in sources:
            if not isinstance(src, str):
                raise ValueError('Invalid media source')
            try:
                plan = proxy_plan(src)
            except (ValueError, OSError, subprocess.SubprocessError) as error:
                with self.lock:
                    results.append(self._public(self._unplanned(src, str(error))))
                continue
            if not plan['info'].get('proxyRecommended') or plan['info'].get('raw'):
                # Camera RAW decodes its proxy when it is linked (raw_decode), not here.
                results.append({'src': src, 'state': 'none'})
                continue
            identifier = plan['key'][:32]
            with self.lock:
                self.jobs.pop(self._unplanned_id(src), None)  # it can be read now
                job = self.jobs.get(identifier)
                if plan['target'].is_file():
                    job = job or {'id': identifier, 'src': src, 'name': plan['original'].name, 'created': time.time()}
                    job.update(state='ready', progress=1, error=None, result=_playback_url(plan['target']),
                               duration=plan['info']['duration'])
                    self.jobs[identifier] = job
                elif job is None or (job['state'] == 'ready' and not self._ready_file(job)):
                    job = {'id': identifier, 'src': src, 'name': plan['original'].name, 'state': 'queued', 'progress': 0,
                           'error': None, 'result': None, 'duration': plan['info']['duration'], 'created': time.time()}
                    self.jobs[identifier] = job
                    added = True
                results.append(self._public(job))
        with self.lock:
            self._save()
            if added:
                self._start()
                self.lock.notify_all()
        return results

    @staticmethod
    def _unplanned_id(src):
        return 'u' + hashlib.sha256(src.encode('utf-8', 'surrogateescape')).hexdigest()[:31]

    def _unplanned(self, src, error):
        """The failed job of a source that could not even be planned (its proxy's id comes from the
        file, which could not be read): an id of its own, from the source URL."""
        identifier = self._unplanned_id(src)
        job = self.jobs.get(identifier) or {'id': identifier, 'src': src, 'name': unquote(src.rsplit('/', 1)[-1]),
                                            'created': time.time()}
        job.update(state='failed', progress=0, error=error, result=None, duration=None, unplanned=True)
        self.jobs[identifier] = job
        return job

    def list(self, ids=None):
        with self.lock:
            jobs = [self._public(job) for job in self.jobs.values() if ids is None or job['id'] in ids]
            return {'jobs': jobs, 'settings': self.settings(),
                    'active': sum(job['state'] in ('queued', 'running') for job in self.jobs.values())}

    def retry(self, ids):
        """Queue failed and cancelled jobs again. A job whose source could not be read when it was
        queued is planned again from its source, as if it were queued for the first time."""
        again = []
        with self.lock:
            for identifier in self.ids(ids):
                job = self.jobs.get(identifier)
                if not job or job['state'] not in ('failed', 'cancelled'):
                    continue
                if job.get('unplanned'):
                    del self.jobs[identifier]
                    again.append(job['src'])
                else:
                    job.update(state='queued', progress=0, error=None)
            self._save()
            self._start()
            self.lock.notify_all()
        if again:
            self.enqueue(again)
        return self.list()

    def cancel(self, ids=None):
        """Cancel queued and running jobs (all when ``ids`` is None). Returns once every cancelled
        encode's processes are gone and its staging folder is removed (or GROUP_EXIT_SECONDS)."""
        waiting = []
        with self.lock:
            chosen = list(self.jobs) if ids is None else self.ids(ids)
            for identifier in chosen:
                job = self.jobs.get(identifier)
                if not job:
                    continue
                if job['state'] == 'queued':
                    job.update(state='cancelled', progress=0)
                elif job['state'] == 'running' and identifier in self.runs:
                    run = self.runs[identifier]
                    run.cancelled = True
                    self._kill(run)
                    waiting.append(run)
            self._save()
        for run in waiting:
            run.finished.wait(GROUP_EXIT_SECONDS + 5)
        return self.list()

    @staticmethod
    def ids(ids):
        if not isinstance(ids, list) or len(ids) > 5000 or not all(isinstance(i, str) for i in ids):
            raise ValueError('Invalid list of proxy jobs')
        return ids

    # -- the dispatcher -----------------------------------------------------------------------
    def _save(self):
        finished = [job for job in self.jobs.values() if job['state'] not in ('queued', 'running')]
        for job in sorted(finished, key=lambda j: j.get('created', 0))[:max(0, len(finished) - MAX_FINISHED)]:
            self.jobs.pop(job['id'], None)
        keep = ('id', 'src', 'name', 'state', 'error', 'result', 'duration', 'created', 'unplanned')
        try:
            _write_json(self.path, {'version': 1, 'jobs': [{k: job.get(k) for k in keep} for job in self.jobs.values()]})
        except OSError as error:
            print(f'Splice could not save the proxy queue ({error})', file=sys.stderr, flush=True)

    def _start(self):
        if self.thread is None and not self.closed:
            self.thread = threading.Thread(target=self._dispatch, daemon=True, name='splice-proxy-queue')
            self.thread.start()

    def _dispatch(self):
        with self.lock:
            while not self.closed:
                now = time.monotonic()
                for run in list(self.runs.values()):
                    if not run.cancelled and run.error is None and now - run.progress_at > STALL_SECONDS:
                        run.error = f'The proxy encoder made no progress for {STALL_SECONDS} s'
                        self._kill(run)
                queued = [job for job in self.jobs.values() if job['state'] == 'queued']
                while queued and len(self.runs) < self.concurrency:
                    job = queued.pop(0)
                    try:
                        self._launch(job)
                    except Exception as error:  # noqa: BLE001 - one unreadable source must not stop the queue
                        job.update(state='failed', error=str(error), progress=0)
                        self._save()
                self.lock.wait(.5)

    def _launch(self, job):
        from media_proxy import proxy_plan
        plan = proxy_plan(job['src'], threads=self._threads())
        if plan['target'].is_file():
            job.update(state='ready', progress=1, error=None, result=_playback_url(plan['target']))
            self._save()
            return
        if shutil.disk_usage(MEDIA_ROOT if MEDIA_ROOT.is_dir() else MEDIA_ROOT.parent).free < plan['free_needed']:
            raise ValueError('There is not enough free space for this proxy')
        staging = _Staging()
        out = staging.path / plan['target'].name
        if plan['command'] is None:
            staging.remove()
            raise ValueError('Camera RAW proxies are decoded when the source is linked')
        spec = {'kind': 'ffmpeg', 'command': plan['command'](out, progress=True)}
        options = dict(cwd=ROOT, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        if os.name == 'nt':
            options['creationflags'] = BELOW_NORMAL_PRIORITY_CLASS | CREATE_NEW_PROCESS_GROUP
        else:
            options['start_new_session'] = True
        try:
            process = splice_platform.popen([sys.executable, '-u', str(ROOT / 'proxy_worker.py'), str(self.server_pid),
                                             json.dumps(spec)], **options)
        except BaseException:
            staging.remove()
            raise
        run = _Run(job, plan, process, staging, out)
        self.runs[job['id']] = run
        job.update(state='running', progress=0, error=None)
        self._save()
        threading.Thread(target=self._follow, args=(run,), daemon=True, name='splice-proxy-job').start()

    def _kill(self, run):
        process = run.process
        if os.name == 'nt':
            taskkill = Path(os.environ.get('SystemRoot', r'C:\Windows')) / 'System32' / 'taskkill.exe'
            try:
                splice_platform.run([str(taskkill), '/PID', str(process.pid), '/T', '/F'], capture_output=True, timeout=10)
            except (OSError, subprocess.SubprocessError):
                pass
            if process.poll() is None:
                process.kill()
        else:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass

    def _follow(self, run):
        """Read one worker's progress until it exits, then finish the job (processes gone and
        staging removed first, whatever ended it)."""
        duration = max(1e-6, float(run.plan['info']['duration'] or 0))
        message = None
        try:
            for raw in run.process.stdout:
                line = raw.decode(errors='replace').strip()
                if line.startswith('progress '):
                    try:
                        seconds = float(line.split(' ', 1)[1])
                    except ValueError:
                        continue
                    with self.lock:
                        run.progress_at = time.monotonic()
                        run.job['progress'] = round(min(.999, max(0, seconds / duration)), 4)
                elif line.startswith('error '):
                    message = line[6:]
            code = run.process.wait()
        finally:
            run.process.stdout.close()
        gone = True
        if os.name != 'nt':
            gone = _stop_group(run.process.pid)
        with self.lock:
            cancelled, error = run.cancelled, run.error
        finished = code == 0 and not cancelled and error is None and run.out.is_file()
        if finished:
            try:
                directory, target = run.plan['directory'], run.plan['target']
                directory.mkdir(mode=0o700, parents=True, exist_ok=True)
                mark(directory, 'derived')
                try:
                    os.link(run.out, target)
                except FileExistsError:
                    pass  # Another Splice on this data folder built the same proxy meanwhile.
            except OSError as failure:
                finished, error = False, f'Could not store the proxy ({failure})'
        removed = run.staging.remove()
        with self.lock:
            job = run.job
            if not (gone and removed):
                job.update(state='failed', progress=0,
                           error='The proxy encoder could not be stopped completely; its scratch folder remains')
            elif cancelled:
                job.update(state='cancelled', progress=0, error=None)
            elif finished:
                job.update(state='ready', progress=1, error=None, result=_playback_url(run.plan['target']))
            else:
                job.update(state='failed', progress=0,
                           error=error or message or f'The proxy encoder stopped (exit code {code})')
            self.runs.pop(job['id'], None)
            self._save()
            self.lock.notify_all()
        run.finished.set()

    def shutdown(self):
        """Stop every encode (processes gone, staging removed). Jobs that were running stay queued in
        the saved list, so the next start builds them again."""
        with self.lock:
            self.closed = True
            runs = list(self.runs.values())
            for run in runs:
                run.cancelled = True
                self._kill(run)
            self.lock.notify_all()
        for run in runs:
            run.finished.wait(GROUP_EXIT_SECONDS + 5)
        with self.lock:
            for run in runs:
                run.job.update(state='queued', progress=0, error=None)
            self._save()
