"""One background proxy encode, run by proxy_jobs.ProxyQueue as its own low-priority process.

    python proxy_worker.py <server pid> <job json>

The job is ``{"kind": "ffmpeg", "command": [...]}``: the FFmpeg command of an edit proxy, writing
``-progress pipe:1``. Progress goes to stdout as lines ``progress <seconds>``; the last line is
``done`` or ``error <message>``.

POSIX: the queue starts this process in a new session, so it, FFmpeg and anything FFmpeg starts
share one process group, which the queue kills on cancel. Windows: the queue stops the process
tree with taskkill /T. Either way this process lowers its own priority first (children inherit
it), and kills everything it started if the server goes away (killed, crashed), so an encode
never outlives the Splice that asked for it.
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


def _lower_priority():
    if os.name == 'nt':
        return  # The queue starts this process BELOW_NORMAL; FFmpeg inherits that class.
    try:
        os.nice(10)
    except OSError:
        pass


def _kill_everything():
    if os.name == 'nt':
        taskkill = Path(os.environ.get('SystemRoot', r'C:\Windows')) / 'System32' / 'taskkill.exe'
        splice_platform.run([str(taskkill), '/PID', str(os.getpid()), '/T', '/F'], capture_output=True, timeout=10)
    else:
        os.killpg(0, signal.SIGKILL)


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
            return

        def wait():
            kernel32.WaitForSingleObject(handle, infinite)
            _kill_everything()
    else:
        def wait():
            stop = threading.Event()
            while os.getppid() == server_pid:
                stop.wait(.5)
            _kill_everything()
    threading.Thread(target=wait, daemon=True, name='splice-proxy-server-watch').start()


def _say(line):
    sys.stdout.write(line.replace('\n', ' ') + '\n')
    sys.stdout.flush()


def _run_ffmpeg(command):
    process = splice_platform.popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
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
                _say(f'progress {int(line.split("=", 1)[1]) / 1e6:.3f}')
            except ValueError:
                pass
    code = process.wait()
    reader.join(5)
    if code:
        message = errors.decode(errors='replace').strip()[-400:] or f'FFmpeg exited with code {code}'
        _say('error ' + message)
        return 1
    _say('done')
    return 0


def main(argv):
    server_pid, job = int(argv[1]), json.loads(argv[2])
    _lower_priority()
    _watch_server(server_pid)
    try:
        if job.get('kind') == 'ffmpeg':
            return _run_ffmpeg(job['command'])
        _say('error Unknown proxy job')
        return 2
    except Exception as error:  # noqa: BLE001 - reported to the queue, which shows it with Retry
        _say(f'error {error}')
        return 1


if __name__ == '__main__':
    sys.exit(main(sys.argv))
