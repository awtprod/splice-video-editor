"""One background proxy encode, run by proxy_jobs.ProxyQueue as its own low-priority process.

    python proxy_worker.py <server pid> <job json>

The job is one of

* ``{"kind": "ffmpeg", "command": [...]}``: the FFmpeg command of an edit proxy, writing
  ``-progress pipe:1``;
* ``{"kind": "raw", "spec": "<path of a JSON file>"}``: a camera RAW proxy, decoded by
  raw_decode.decode_to_proxy with the file's ``path``, ``out``, ``settings``, ``info`` and
  ``audioStream``. The decoder and its encoder run in this process group like FFmpeg above.

Progress goes to stdout as lines ``progress <seconds>`` (and ``alive`` while a RAW decoder works
without a frame count); the last line is ``done`` or ``error <message>``.

POSIX: the queue starts this process in a new session, so it, FFmpeg and anything FFmpeg starts
share one process group, which the queue kills on cancel. Windows: the queue stops the process
tree with taskkill /T. Either way this process lowers its own priority first (children inherit
it). An encode never outlives the Splice that asked for it, by five independent means:

* The server is the only reader of this process's stdout. Once it is gone (killed, crashed) the
  next write fails (a broken pipe), and that failure kills everything this process started, at
  once; it is never reported, since nobody is left to read it.
* A watch thread notices the server's exit within half a second even while FFmpeg is silent
  (POSIX: this process is re-parented; Windows: the server's process handle is signalled).
* Every way out of main(), an exception included, stops FFmpeg if it still runs.
* Linux: the server's death sends this process SIGTERM (PR_SET_PDEATHSIG, re-armed from the
  SIGKILL splice_platform.popen gives it), whose handler kills the group at once.
* If this process itself is killed: on Linux FFmpeg has PR_SET_PDEATHSIG and gets SIGKILL with
  it; on Windows this process is in a job object that kills FFmpeg when this process ends. On
  macOS nothing kills FFmpeg in that case (no such mechanism); the server never kills a worker
  without its process group, so only an outside SIGKILL of this process alone leaves one.
"""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import threading
import time

import splice_platform

STDERR_TAIL = 2000
_encoders = []  # The FFmpeg processes this worker started.


def _lower_priority():
    if os.name == 'nt':
        return  # The queue starts this process BELOW_NORMAL; FFmpeg inherits that class.
    try:
        os.nice(10)
    except OSError:
        pass


def _kill_everything():
    """Kill this process and everything it started. Does not return normally."""
    try:
        if os.name == 'nt':
            for process in _encoders:
                try:
                    process.kill()
                except OSError:
                    pass
            taskkill = Path(os.environ.get('SystemRoot', r'C:\Windows')) / 'System32' / 'taskkill.exe'
            splice_platform.run([str(taskkill), '/PID', str(os.getpid()), '/T', '/F'], capture_output=True, timeout=10)
        else:
            os.killpg(0, signal.SIGKILL)
    finally:
        os._exit(1)


def _watch_server(server_pid):
    """End this job and everything it started once the server process is gone."""
    if os.name == 'nt':
        import ctypes
        synchronize, infinite = 0x00100000, 0xFFFFFFFF
        kernel32 = ctypes.windll.kernel32
        kernel32.OpenProcess.restype = ctypes.c_void_p
        kernel32.OpenProcess.argtypes = (ctypes.c_uint32, ctypes.c_int, ctypes.c_uint32)
        kernel32.WaitForSingleObject.argtypes = (ctypes.c_void_p, ctypes.c_uint32)
        handle = kernel32.OpenProcess(synchronize, False, server_pid)
        if not handle:
            _kill_everything()

        def wait():
            kernel32.WaitForSingleObject(handle, infinite)
            _kill_everything()
    else:
        if os.getppid() != server_pid:
            _kill_everything()

        def wait():
            stop = threading.Event()
            while os.getppid() == server_pid:
                stop.wait(.5)
            _kill_everything()
    threading.Thread(target=wait, daemon=True, name='splice-proxy-server-watch').start()


def _say(line):
    """Tell the server. A failed write means it is gone (its end of the pipe closed): stop
    everything now, before FFmpeg (which ignores SIGPIPE) can keep encoding for nobody."""
    try:
        sys.stdout.write(line.replace('\n', ' ') + '\n')
        sys.stdout.flush()
    except (OSError, ValueError):  # BrokenPipeError and the rest; ValueError: stdout closed
        _kill_everything()


def _run_ffmpeg(command):
    # splice_platform.popen gives FFmpeg PR_SET_PDEATHSIG on Linux (it dies with this thread).
    process = splice_platform.popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    _encoders.append(process)
    errors = bytearray()

    def drain():
        while chunk := process.stderr.read(65536):
            errors.extend(chunk)
            del errors[:-STDERR_TAIL]
    reader = threading.Thread(target=drain, daemon=True)
    reader.start()
    for raw in process.stdout:
        line = raw.decode(errors='replace').strip()
        if line.startswith('out_time_us=') or line.startswith('out_time_ms='):  # both are microseconds
            try:
                seconds = int(line.split('=', 1)[1]) / 1e6
            except ValueError:
                continue
            _say(f'progress {seconds:.3f}')
    code = process.wait()
    reader.join(5)
    if code:
        message = splice_platform.failure_message('FFmpeg', code, errors.decode(errors='replace'), 400)
        _say('error ' + message)
        return 1
    _say('done')
    return 0


def _run_raw(spec_path):
    import raw_decode
    raw_decode.TOOLS_IN_OWN_SESSION = False  # The queue kills this process group; the tools stay in it.
    spec = json.loads(Path(spec_path).read_text(encoding='utf-8'))
    info = spec['info']
    duration = max(1e-6, float(info.get('duration') or 0))
    said = {'progress': 0.0, 'alive': 0.0}

    def progress(fraction):
        now = time.monotonic()
        if now - said['progress'] >= .25 or fraction >= 1:
            said['progress'] = said['alive'] = now
            _say(f'progress {fraction * duration:.3f}')

    def heartbeat():
        now = time.monotonic()
        if now - said['alive'] >= 1:
            said['alive'] = now
            _say('alive')
    raw_decode.decode_to_proxy(spec['path'], spec['out'], spec.get('settings'), info=info,
                               audio_stream=spec.get('audioStream'), heartbeat=heartbeat, progress=progress)
    _say('done')
    return 0


def _stop_encoders():
    for process in _encoders:
        if process.poll() is None:
            try:
                process.kill()
                process.wait(10)
            except (OSError, subprocess.TimeoutExpired):
                pass


def main(argv):
    server_pid, job = int(argv[1]), json.loads(argv[2])
    _lower_priority()
    splice_platform.kill_tree_on_exit()  # Windows: FFmpeg dies with this process, however it ends.
    _watch_server(server_pid)
    # Linux: the queue starts this process through splice_platform.popen, whose parent-death
    # signal is SIGKILL: on a killed server the kernel would end this process before it could kill
    # its group, and a tool's own children (a vendor decoder's helper, a wrapper that does not
    # exec), which no parent-death signal reaches, would outlive Splice. Make it SIGTERM, handled
    # by the group kill.
    splice_platform.on_parent_death(_kill_everything, server_pid)
    try:
        if job.get('kind') == 'ffmpeg':
            return _run_ffmpeg(job['command'])
        if job.get('kind') == 'raw':
            return _run_raw(job['spec'])
        _say('error Unknown proxy job')
        return 2
    except Exception as error:  # noqa: BLE001 - reported to the queue, which shows it with Retry
        _say(f'error {error}')
        return 1
    finally:
        _stop_encoders()


if __name__ == '__main__':
    sys.exit(main(sys.argv))
