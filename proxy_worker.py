"""One background proxy encode, run by proxy_jobs.ProxyQueue as its own low-priority process.

    python proxy_worker.py <server pid> <job json>

The job is ``{"kind": "ffmpeg", "command": [...]}``: the FFmpeg command of an edit proxy, writing
``-progress pipe:1``. Progress goes to stdout as lines ``progress <seconds>``; the last line is
``done`` or ``error <message>``.

POSIX: the queue starts this process in a new session, so it, FFmpeg and anything FFmpeg starts
share one process group, which the queue kills on cancel. Windows: the queue stops the process
tree with taskkill /T. Either way this process lowers its own priority first (children inherit
it). An encode never outlives the Splice that asked for it, by four independent means:

* The server is the only reader of this process's stdout. Once it is gone (killed, crashed) the
  next write fails (a broken pipe), and that failure kills everything this process started, at
  once; it is never reported, since nobody is left to read it.
* A watch thread notices the server's exit within half a second even while FFmpeg is silent
  (POSIX: this process is re-parented; Windows: the server's process handle is signalled).
* Every way out of main(), an exception included, stops FFmpeg if it still runs.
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
    process = splice_platform.popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                    preexec_fn=splice_platform.die_with_parent())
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
        message = errors.decode(errors='replace').strip()[-400:] or f'FFmpeg exited with code {code}'
        _say('error ' + message)
        return 1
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
    try:
        if job.get('kind') == 'ffmpeg':
            return _run_ffmpeg(job['command'])
        _say('error Unknown proxy job')
        return 2
    except Exception as error:  # noqa: BLE001 - reported to the queue, which shows it with Retry
        _say(f'error {error}')
        return 1
    finally:
        _stop_encoders()


if __name__ == '__main__':
    sys.exit(main(sys.argv))
