"""Local export jobs. Each render owns a process group and a locked work directory.

POSIX: the worker starts its own session; FFmpeg and anything FFmpeg starts
stay in that process group, and the whole group is killed on cancel, on a
watchdog kill, when the worker ends (a process left holding FFmpeg's pipes
dies with it) and at shutdown. A job leaves the *rendering* state only once
every process of its group has exited and (unless it completed) its scratch
folder is gone, so the next render never overlaps a stopped one. A render of
nested sequences or raw clips also writes a folder under the media directory
(the renderer reads its sources by /media/ URL); its name starts with the job's
own prefix, and the job removes it the same way, whatever ended the render.
Windows has no process groups that can be killed this way: the worker's process tree is
stopped with taskkill /T while it is alive, and the renderer stops each FFmpeg
tree the same way.

Renders have no wall-clock deadline: a feature-length master can take hours.
A job fails only when it stops making progress (see JOB_STALL_GRACE) or the
user cancels it.
"""
import multiprocessing
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import threading
import time
import uuid
import warnings

import splice_platform


# Seconds beyond the renderer's own FFmpeg stall limit before the job itself is
# declared stuck (covers time spent outside FFmpeg, such as probing media).
JOB_STALL_GRACE = 120

# How long a stopped job waits for its killed processes to exit before it lets
# go anyway. SIGKILL is normally acted on within milliseconds; only a process
# stuck in the kernel (a hung network drive) takes longer.
GROUP_EXIT_SECONDS = 10

# Outputs a browser can play back in the export dialog.
PREVIEWABLE = {('h264', 'mp4'), ('wav', 'wav')}
IMAGE_FOLDER = re.compile(r'[A-Za-z0-9][A-Za-z0-9 _.\-]{0,79}')


def _orphan_guard():
    """End this worker and everything it started if the server process dies (killed, crashed).

    The worker runs in its own session, so nothing else would stop its FFmpeg children; the
    parent's sentinel becomes ready when the parent is gone. The job's scratch folder (and any
    nested-render folder under the media directory) is unlocked by the exit and removed by
    reap_stale_work on the next start."""
    parent = multiprocessing.parent_process()
    if parent is None:
        return

    def watch():
        from multiprocessing.connection import wait
        wait([parent.sentinel])
        _kill_own_tree()
    threading.Thread(target=watch, daemon=True, name='splice-orphan-guard').start()


def _kill_own_tree():
    """Kill this worker and everything it started (its process group; on Windows its tree)."""
    try:
        if os.name == 'nt':
            taskkill = Path(os.environ.get('SystemRoot', r'C:\Windows')) / 'System32' / 'taskkill.exe'
            splice_platform.run([str(taskkill), '/PID', str(os.getpid()), '/T', '/F'], capture_output=True, timeout=10)
        else:
            os.killpg(0, signal.SIGKILL)
    finally:
        os._exit(1)


def _tell(connection, message):
    """Send to the server. The pipe fails only once the server is gone (killed, crashed): then end
    everything this worker started at once, rather than racing the orphan guard to the exit."""
    try:
        connection.send(message)
    except (OSError, EOFError):
        _kill_own_tree()


def _worker(project, options, output, progress, beat, cancelled, connection, nested_prefix=None):
    if os.environ.get('SPLICE_TEST_TRACE'):
        import faulthandler
        faulthandler.dump_traceback_later(10)
    # A cancelled render must stop its FFmpeg children as well as Python.
    if os.name != 'nt':
        os.setsid()
        # A vendor RAW tool (REDline, ...) stays in this group too, so the group kill (cancel, the
        # orphan guard) also ends what the tool started; in its own session only the tool would
        # die with this process (splice_platform), not its children.
        import raw_decode
        raw_decode.TOOLS_IN_OWN_SESSION = False
    _orphan_guard()
    _tell(connection, ('ready', os.name != 'nt'))
    try:
        from render_movie import NESTED_PREFIX, render_to_file

        def advance(fraction):
            progress.value = min(1, max(0, float(fraction)))

        def alive():
            with beat.get_lock():
                beat.value += 1

        report = {}
        with warnings.catch_warnings(record=True) as notices:
            warnings.simplefilter('once')
            # Scratch files go inside the job's own folder, and nested renders into media-directory
            # folders named with the job's prefix; the parent removes both even when it has to kill
            # this process.
            render_to_file(project, output, options=options, progress=advance, cancelled=cancelled, heartbeat=alive,
                           work_directory=Path(output).parent, report=report, nested_prefix=nested_prefix or NESTED_PREFIX)
        _tell(connection, ('done', {'warnings': list(dict.fromkeys(str(note.message) for note in notices)), 'report': report}))
    except Exception as error:
        _tell(connection, ('error', str(error)))
    finally:
        connection.close()


def _remove(directory, attempts=3):
    """Remove a job's scratch folder; retry briefly (a file still closing, an antivirus scan on Windows)."""
    for attempt in range(attempts):
        try:
            directory.cleanup()
            return True
        except OSError:
            if attempt + 1 < attempts:
                time.sleep(.2)
    return False


def _remove_nested(prefix, attempts=3):
    """Remove a job's nested-render folders under the media directory; retry briefly like _remove."""
    from render_movie import remove_nested_work
    for attempt in range(attempts):
        try:
            if remove_nested_work(prefix):
                return True
        except OSError:
            pass
        if attempt + 1 < attempts:
            time.sleep(.2)
    return False


def _kill_group(group):
    """Kill every process left in a job's process group (POSIX)."""
    try:
        os.killpg(group, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def _group_running(group):
    """Whether a process of the group still runs. Exited processes not yet reaped (zombies) hold no files."""
    try:
        os.killpg(group, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    proc = Path('/proc')
    if not proc.is_dir():
        return True  # No process table to read: wait until the group is reaped.
    for entry in proc.iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / 'stat').read_text()
        except OSError:
            continue
        fields = stat[stat.rfind(')') + 2:].split()
        if len(fields) > 2 and fields[2] == str(group) and fields[0] not in ('Z', 'X'):
            return True
    return False


def _stop_group(group, timeout=GROUP_EXIT_SECONDS):
    """Kill a job's process group and wait until none of its processes runs; returns whether they all exited.

    Joining the worker is not enough: FFmpeg processes killed with it are orphans that can still be
    exiting, with their files open, after the worker has been reaped."""
    end = time.monotonic() + timeout
    while True:
        _kill_group(group)
        if not _group_running(group):
            return True
        if time.monotonic() >= end:
            return False
        time.sleep(.01)


class ExportJobs:
    def __init__(self):
        self.jobs = {}
        self.closed = False
        self.lock = threading.RLock()
        self.context = multiprocessing.get_context('spawn')
        from render_movie import reap_stale_work
        try:
            reap_stale_work()
        except OSError as error:
            warnings.warn(f'Could not clean up old export files: {error}', stacklevel=2)
        except ValueError as error:
            # The scratch folder cannot be used (SPLICE_TEMP_DIR read-only or missing): Splice
            # still starts, says so plainly, and each export says it again until it is fixed.
            print(f'Splice: {error} Exports will fail until then.', file=sys.stderr, flush=True)

    def start(self, project, options, *, folder_name='frames'):
        """Start a render; ``folder_name`` names an image sequence's folder and files."""
        if not isinstance(project, dict) or not isinstance(options, dict):
            raise ValueError('Invalid export settings')
        import delivery
        spec = delivery.normalize({key: value for key, value in options.items() if not str(key).startswith('_')})
        reason = delivery.unavailable_reason({key: value for key, value in options.items() if not str(key).startswith('_')})
        if reason:
            raise ValueError(f'{spec["profile_label"] or spec["label"]} is not available on this machine: {reason}')
        if not IMAGE_FOLDER.fullmatch(folder_name or '') or folder_name.strip(' .') != folder_name:
            raise ValueError('Invalid image sequence name')
        extension, mime = spec['extension'], spec['mime']
        previewable = (spec['codec'], spec['container']) in PREVIEWABLE
        images = spec['kind'] == 'images'
        with self.lock:
            if self.closed:
                raise ValueError('The server is shutting down')
            self.reap()
            if any(job['state'] == 'rendering' for job in self.jobs.values()):
                raise ValueError('An export is already running')
            identifier = uuid.uuid4().hex
            from render_movie import NESTED_PREFIX, WorkDirectory, _stall_seconds
            nested = f'{NESTED_PREFIX}{identifier}-'
            stall = _stall_seconds() + JOB_STALL_GRACE
            temp = WorkDirectory('splice-export-')
            out = Path(temp.name) / (folder_name if images else 'output.'+extension)
            progress = self.context.Value('d', 0)
            beat = self.context.Value('q', 0)
            cancelled = self.context.Event()
            reader, writer = self.context.Pipe(duplex=False)
            process = self.context.Process(target=_worker, args=(
                project, options, out, progress, beat, cancelled, writer, nested))
            try:
                # multiprocessing starts the worker (not splice_platform.popen), so it has no
                # PR_SET_PDEATHSIG: that would fire when this request's thread ends (a proxy
                # worker, started by the queue's long-lived dispatcher, re-arms it to a catchable
                # SIGTERM instead: splice_platform.on_parent_death). It dies with the server through
                # _orphan_guard (the server's end of a pipe closing, which needs no signal) and _tell,
                # both of which kill its whole process group first, and on Windows through the
                # server's kill-on-close job; its FFmpeg children die with it (splice_platform).
                process.start()
            except BaseException:
                reader.close()
                temp.cleanup()
                raise
            finally:
                writer.close()
            job = dict(state='rendering', directory=temp, nested=nested, output=out, process=process, extension=extension or 'folder', mime=mime,
                       previewable=previewable, images=images, started=time.monotonic(),
                       progress=progress, beat=beat, stall=stall, cancelled=cancelled, error='', warnings=[], report={}, finished=0,
                       group=None, settled=threading.Event())
            self.jobs[identifier] = job
            threading.Thread(target=self._watch, args=(job, reader), daemon=True).start()
            return identifier

    def _watch(self, job, reader):
        error, done, grouped = '', False, False
        process = job['process']
        stall = job['stall']
        last_change, last_seen = time.monotonic(), None
        try:
            while True:
                if reader.poll(.15):
                    try:
                        kind, message = reader.recv()
                    except EOFError:
                        break
                    if kind == 'ready':
                        grouped = message
                        if grouped:
                            job['group'] = process.pid
                    elif kind == 'done':
                        done = True
                        job['warnings'] = message.get('warnings') or []
                        job['report'] = message.get('report') or {}
                    elif kind == 'error':
                        error = message
                seen = (job['beat'].value, job['progress'].value)
                if seen != last_seen:
                    last_seen, last_change = seen, time.monotonic()
                stuck = not done and time.monotonic() - last_change > stall
                if job['cancelled'].is_set() or stuck:
                    if not job['cancelled'].is_set():
                        error = f'Export made no progress for {stall:g} seconds and was stopped'
                    try:
                        if os.name == 'nt':
                            # Let the renderer terminate FFmpeg first. If it is
                            # blocked in a probe, stop this exact process tree.
                            if job['cancelled'].is_set():
                                process.join(.6)
                            if process.is_alive():
                                taskkill = Path(os.environ.get('SystemRoot', r'C:\Windows')) / 'System32' / 'taskkill.exe'
                                try:
                                    splice_platform.run([str(taskkill), '/PID', str(process.pid), '/T', '/F'],
                                                        capture_output=True, timeout=4, check=True)
                                except (OSError, subprocess.SubprocessError):
                                    process.kill()
                        elif grouped:
                            os.killpg(process.pid, signal.SIGKILL)
                        else:
                            process.kill()
                    except ProcessLookupError:
                        pass
                    break
                if not process.is_alive() and not reader.poll():
                    break
        except BrokenPipeError:
            # Windows can report a closed worker pipe while polling. The
            # exit code and completion message still determine the outcome.
            if not done and not error and not job['cancelled'].is_set():
                error = 'Export stopped before completion'
        finally:
            reader.close()
            process.join()
            # The job stays *rendering* until nothing of it is left: no process of its
            # group runs, its nested-render folders are removed and, unless it completed, its
            # scratch folder is removed. Only then can the next render start or a caller see
            # the job as stopped.
            stopped = True
            if grouped:
                # The worker has exited (or was killed); its session still holds anything
                # FFmpeg left running (such as a process holding its pipes) and FFmpeg
                # processes that were killed but are still exiting.
                stopped = _stop_group(process.pid)
            state = ('cancelled' if job['cancelled'].is_set() else
                     'complete' if done and process.exitcode == 0 else 'failed')
            notes = []
            try:
                if not stopped:
                    notes.append('A process of this export did not exit when it was stopped')
                if state != 'complete' and not _remove(job['directory']):
                    notes.append('Its scratch folder could not be removed now; Splice removes it when it starts again')
                # A render that ran to its end removed its nested-render folders itself; a killed one
                # could not, so they go here, before the job can show as finished.
                if not _remove_nested(job['nested']):
                    notes.append('Its nested-render folder could not be removed now; Splice removes it when it starts again')
            finally:
                with self.lock:
                    job['state'] = state
                    job['error'] = error or ('' if done else 'Export stopped before completion')
                    job['warnings'] = job['warnings'] + notes
                    job['finished'] = time.monotonic()
                    process.close()
                    job['settled'].set()

    def reap(self):
        for identifier, job in list(self.jobs.items()):
            if job['finished'] and time.monotonic() - job['finished'] > 3600:
                try:
                    job['directory'].cleanup()
                except PermissionError:
                    continue  # Windows still has this export open for streaming.
                del self.jobs[identifier]

    def status(self, identifier, cancel=False):
        with self.lock:
            self.reap()
            job = self.jobs[identifier]
            if cancel and job['state'] == 'rendering':
                job['cancelled'].set()
        if cancel:
            job['settled'].wait(timeout=6)
        with self.lock:
            return {'state': job['state'], 'progress': 1 if job['state'] == 'complete' else job['progress'].value,
                    'error': job['error'], 'warnings':job['warnings'], 'report': job['report'], 'extension':job['extension'],
                    'mime':job['mime'], 'previewable':job['previewable']}

    def open_file(self, identifier):
        with self.lock:
            job = self.jobs[identifier]
            if job['state'] != 'complete':
                raise ValueError('Export is not ready')
            if job['images']:
                raise ValueError('An image sequence is a folder: find it in the render queue')
            return job['output'].open('rb')

    def outputs(self, identifier):
        """The finished output (file or image folder) and its sidecar files, for the render queue to move."""
        with self.lock:
            job = self.jobs[identifier]
            if job['state'] != 'complete':
                raise ValueError('Export is not ready')
            output = job['output']
            sidecars = [] if job['images'] else [output.with_suffix('.' + Path(name).suffix.lstrip('.'))
                                                  for name in job['report'].get('sidecars', [])]
            return output, [path for path in sidecars if path.is_file()]

    def release(self, identifier):
        """Forget a settled job and remove its scratch folder now (if that fails, reap_stale_work does on a later start)."""
        with self.lock:
            job = self.jobs.get(identifier)
            if job is None or not job['settled'].is_set():
                return
            del self.jobs[identifier]
        _remove(job['directory'])

    def running(self):
        with self.lock:
            return any(job['state'] == 'rendering' for job in self.jobs.values())

    def shutdown(self):
        with self.lock:
            self.closed = True
            jobs = list(self.jobs.values())
            for job in jobs:
                if job['state'] == 'rendering':
                    job['cancelled'].set()
        end = time.monotonic() + 5
        while time.monotonic() < end and any(j['state'] == 'rendering' for j in jobs):
            time.sleep(.05)
        for job in jobs:
            if job['group'] is not None and not job['settled'].is_set():
                _kill_group(job['group'])
            job['settled'].wait(timeout=5)
        for job in jobs:
            if job['state'] != 'rendering':
                job['directory'].cleanup()
