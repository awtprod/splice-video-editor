"""Installation paths for the desktop editor."""
import os
from pathlib import Path
import shutil
import subprocess
import sys


# Windows: start console programs (FFmpeg, taskkill) without a console window.
# 0 elsewhere, the only creationflags value POSIX accepts.
HIDE_CONSOLE = getattr(subprocess, "CREATE_NO_WINDOW", 0)


# Every child process Splice starts (FFmpeg, ffprobe, RAW decoders, taskkill, ...) goes through
# run/popen/check_output below, so none opens a console window on Windows however the server itself
# was started, and none outlives the process that started it (see die_with_parent).
# tests/test_windows_installer.py fails if a shipped module calls subprocess directly.
CREATE_BREAKAWAY_FROM_JOB = 0x01000000


def _options(options, outlive_parent):
    if "preexec_fn" in options:
        # It would replace die_with_parent's (or run before an exec this module does not see).
        raise TypeError("splice_platform sets preexec_fn itself; do not pass one")
    if outlive_parent is not True and outlive_parent is not False:
        raise TypeError("outlive_parent must be True or False")
    options["creationflags"] = options.get("creationflags", 0) | HIDE_CONSOLE
    if outlive_parent:
        if _job is not None:  # Windows: leave this process's kill-on-close job (kill_tree_on_exit).
            options["creationflags"] |= CREATE_BREAKAWAY_FROM_JOB
    else:
        preexec = die_with_parent()
        if preexec is not None:
            options["preexec_fn"] = preexec
    return options


# The desktop app sets SPLICE_FFMPEG_DIR to its bundled FFmpeg folder. Then every "ffmpeg"
# and "ffprobe" Splice runs or looks up is that folder's, by absolute path. A bare name is
# not enough: Windows looks in the Python folder, the working folder and System32 before PATH,
# and PATH also holds the user's folders (searched for camera RAW decoders).
FFMPEG_TOOLS = ("ffmpeg", "ffprobe")


def _bundled_tool(name):
    folder = os.environ.get("SPLICE_FFMPEG_DIR")
    if not folder:
        return None
    return str(Path(folder) / (name + (".exe" if sys.platform == "win32" else "")))


def ffmpeg_tool(name):
    """Path of ``ffmpeg`` or ``ffprobe``: the bundled one in the desktop app, else the one on
    PATH. None when it is missing."""
    bundled = _bundled_tool(name)
    if bundled is not None:
        return bundled if os.path.isfile(bundled) else None
    return shutil.which(name)


def _command(command):
    if isinstance(command, (list, tuple)) and command and command[0] in FFMPEG_TOOLS:
        bundled = _bundled_tool(command[0])
        if bundled is not None:
            # Even a missing bundled file is run by its path, so it fails rather than falling back.
            return [bundled, *command[1:]]
    return command


# Why a child ended, in words: FFmpeg killed by a signal (or by the file-size limit) leaves nothing
# on stderr, so a failure message must say this itself rather than end in an empty tail.
_SIGNAL_REASONS = {'SIGXFSZ': 'the file size limit was exceeded', 'SIGKILL': 'it was killed',
                   'SIGTERM': 'it was stopped', 'SIGSEGV': 'it crashed', 'SIGABRT': 'it aborted',
                   'SIGBUS': 'it crashed', 'SIGPIPE': 'its output closed', 'SIGINT': 'it was interrupted'}


def exit_reason(returncode):
    """'stopped by signal 9 (SIGKILL: it was killed)', 'exit code 1', or '' for success."""
    if not returncode:
        return ''
    if returncode < 0:
        import signal
        number = -returncode
        try:
            name = signal.Signals(number).name
        except ValueError:
            return f'stopped by signal {number}'
        reason = _SIGNAL_REASONS.get(name)
        return f'stopped by signal {number} ({name}: {reason})' if reason else f'stopped by signal {number} ({name})'
    if returncode > 0x7fffffff or (os.name == 'nt' and returncode >= 0xC0000000):
        return f'exit code 0x{returncode & 0xffffffff:08X}'
    return f'exit code {returncode}'


def failure_message(what, returncode, errors, limit=1500):
    """'<what> failed (<exit reason>): <stderr tail>'; the reason is never left out, and the
    message never ends in an empty tail."""
    tail = (''.join(errors) if not isinstance(errors, str) else errors)[-limit:].strip()
    reason = exit_reason(returncode) or 'no exit status'
    return f'{what} failed ({reason})' + (f': {tail}' if tail else '.')


def run(command, *, outlive_parent=False, **options):
    """subprocess.run without a console window. The child dies with this process (see
    die_with_parent) unless ``outlive_parent``."""
    return subprocess.run(_command(command), **_options(options, outlive_parent))


def popen(command, *, outlive_parent=False, **options):
    """subprocess.Popen without a console window. The child dies with this process, and on Linux
    with the thread that starts it, which must therefore be the one that waits for it (or live at
    least as long as the child should). ``outlive_parent=True`` is for the few children that must
    not: a file manager revealing an export, the user's browser."""
    options = _options(options, outlive_parent)
    try:
        return subprocess.Popen(_command(command), **options)
    except PermissionError:
        # Windows refuses CREATE_BREAKAWAY_FROM_JOB when an outer job (one this process was started
        # in) forbids it; such a child then stays in the jobs, as it would without this flag.
        if not options.get("creationflags", 0) & CREATE_BREAKAWAY_FROM_JOB:
            raise
        options["creationflags"] &= ~CREATE_BREAKAWAY_FROM_JOB
        return subprocess.Popen(_command(command), **options)


def die_with_parent():
    """A ``preexec_fn`` that makes a child die with the thread that starts it (Linux only; None
    elsewhere). PR_SET_PDEATHSIG sends the child SIGKILL when its parent thread exits, however it
    exits (SIGKILL included), so a child that ignores SIGPIPE, like FFmpeg, cannot outlive it. The
    thread that starts the child must be the one that waits for it. If the parent is already gone
    when the child runs, the child exits at once instead.

    run/popen/check_output apply it to every child unless told ``outlive_parent=True``.

    It reaches only the child itself: the signal is not inherited by the child's own children (a
    tool's helper, a wrapper script that does not exec). FFmpeg and ffprobe start none, but a
    vendor tool may. So where Splice runs such tools it runs them in a worker that owns a process
    group and kills that group when the server dies: the background proxy worker
    (proxy_worker.py, which turns its own SIGKILL into a catchable signal, on_parent_death) and the
    export worker (export_jobs.py). A tool the server runs itself, in a request (a synchronous
    proxy, a RAW decode for a preview, a waveform, the stabilizer's analysis), dies with a killed
    server, but a child of that tool's own outlives it. Closing that gap would take a separate
    process that outlives the server to kill the tools' groups (nothing of a SIGKILLed server
    runs), and a process group id it held could be reused by an unrelated one by the time it acts.

    Why ``preexec_fn``, which CPython documents as unsafe in a process with threads: PDEATHSIG can
    only be set by the child itself, between fork and exec, and ``preexec_fn`` is the only way the
    standard library runs anything there. ``process_group`` and ``start_new_session`` (used where
    a whole tree must be killed on cancel) only group processes: they do nothing when the server is
    SIGKILLed, because then no code of the server runs at all. The documented hazard is a lock held
    by another thread at fork time that the child's Python code then needs (an import, logging, an
    allocator lock), which deadlocks the child before exec. This callable needs none: no import, no
    logging, no I/O; it makes one call through a ctypes function prepared here, in the parent, and
    one os.getppid(). CPython re-initialises the GIL and its own runtime locks in the child, and
    glibc's malloc is fork-safe.

    The cost: with a ``preexec_fn`` subprocess must fork (copying the server's page tables) instead
    of using vfork or posix_spawn, and it holds the GIL while it does, so the whole server waits.
    Measured per spawn: about 1.5 ms at the server's usual 50 MB, about 12 ms at 200 MB and 150 ms
    at 2 GB, against under 1 ms without one; roughly 10 ms per GB of server memory. The
    alternative, posix_spawn of a small Python shim that sets the signal and execs the tool, costs
    about 9 ms per spawn whatever the server's size (Python's start-up), so it is slower until the
    server holds about half a gigabyte; posix_spawn itself cannot set the signal, and a compiled
    shim (or util-linux's setpriv) is not something every install has."""
    if not sys.platform.startswith("linux"):
        return None
    prctl = _prctl()
    if prctl is None:
        return None
    parent, kill = os.getpid(), _SIGKILL

    def preexec():
        prctl(1, kill, 0, 0, 0)  # PR_SET_PDEATHSIG
        if os.getppid() != parent:
            os._exit(1)
    return preexec


def on_parent_death(callback, parent):
    """Linux: run ``callback`` (in the main thread, as a SIGTERM handler) when the thread that
    started this process ends, instead of being SIGKILLed then; returns whether it is armed. For a
    long-lived worker started through popen (whose die_with_parent sends SIGKILL, before the
    worker's own code can run) that owns a process group: the callback kills the group, which
    holds what no parent-death signal reaches (a tool's own children). ``parent`` is the pid the
    worker was started by; if it is already gone, ``callback`` runs at once. Call it from the main
    thread, before starting anything."""
    if not sys.platform.startswith("linux"):
        return False
    prctl = _prctl()
    if prctl is None:
        return False
    import signal
    signal.signal(signal.SIGTERM, lambda number, frame: callback())
    if prctl(1, signal.SIGTERM, 0, 0, 0) != 0:  # PR_SET_PDEATHSIG
        return False
    if os.getppid() != parent:  # the parent died before the signal was re-armed
        callback()
    return True


_prctl_function = False
_SIGKILL = 9


def _prctl():
    global _prctl_function
    if _prctl_function is False:
        import ctypes
        try:
            function = ctypes.CDLL(None, use_errno=True).prctl
            function.argtypes = (ctypes.c_int, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong)
            function.restype = ctypes.c_int
        except (OSError, AttributeError):
            function = None
        _prctl_function = function
    return _prctl_function


_job = None


def kill_tree_on_exit():
    """Windows: put this process in a new job object that the system closes when this process
    ends, however it ends (TerminateProcess included), and that kills every process still in it
    then. Children started afterwards are in the job too, except those started with
    ``outlive_parent=True`` (the job allows them to break away). server.py calls this at start, so
    nothing it starts outlives it; proxy_worker.py too, for its encoder. Returns whether it worked
    (it can fail where the process is already in a job that allows no nested job); POSIX returns
    False."""
    global _job
    if os.name != "nt":
        return False
    if _job is not None:
        return True
    import ctypes
    from ctypes import wintypes

    class IoCounters(ctypes.Structure):
        _fields_ = [(name, ctypes.c_ulonglong) for name in ("ReadOperationCount", "WriteOperationCount",
                    "OtherOperationCount", "ReadTransferCount", "WriteTransferCount", "OtherTransferCount")]

    class BasicLimits(ctypes.Structure):
        _fields_ = [("PerProcessUserTimeLimit", ctypes.c_int64), ("PerJobUserTimeLimit", ctypes.c_int64),
                    ("LimitFlags", wintypes.DWORD), ("MinimumWorkingSetSize", ctypes.c_size_t),
                    ("MaximumWorkingSetSize", ctypes.c_size_t), ("ActiveProcessLimit", wintypes.DWORD),
                    ("Affinity", ctypes.c_size_t), ("PriorityClass", wintypes.DWORD), ("SchedulingClass", wintypes.DWORD)]

    class ExtendedLimits(ctypes.Structure):
        _fields_ = [("BasicLimitInformation", BasicLimits), ("IoInfo", IoCounters),
                    ("ProcessMemoryLimit", ctypes.c_size_t), ("JobMemoryLimit", ctypes.c_size_t),
                    ("PeakProcessMemoryUsed", ctypes.c_size_t), ("PeakJobMemoryUsed", ctypes.c_size_t)]

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateJobObjectW.restype = wintypes.HANDLE
    kernel32.CreateJobObjectW.argtypes = (ctypes.c_void_p, wintypes.LPCWSTR)
    kernel32.SetInformationJobObject.argtypes = (wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD)
    kernel32.AssignProcessToJobObject.argtypes = (wintypes.HANDLE, wintypes.HANDLE)
    kernel32.GetCurrentProcess.restype = wintypes.HANDLE
    kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
    job = kernel32.CreateJobObjectW(None, None)  # not inheritable: only this process holds it
    if not job:
        return False
    limits = ExtendedLimits()
    # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK (for outlive_parent children)
    limits.BasicLimitInformation.LimitFlags = 0x00002000 | 0x00000800
    extended_limit_information = 9
    if not (kernel32.SetInformationJobObject(job, extended_limit_information, ctypes.byref(limits), ctypes.sizeof(limits))
            and kernel32.AssignProcessToJobObject(job, kernel32.GetCurrentProcess())):
        kernel32.CloseHandle(job)
        return False
    _job = job  # Kept open for the life of the process; its exit closes it.
    return True


def check_output(command, *, outlive_parent=False, **options):
    """subprocess.check_output without a console window, dying with this process (as run)."""
    return subprocess.check_output(_command(command), **_options(options, outlive_parent))


def data_directory(*, browser=False):
    """The per-user data folder, with symlinks resolved so the media checks
    that compare resolved paths agree with it (a symlinked home included)."""
    override = os.environ.get("SPLICE_DATA_DIR")
    if override:
        return Path(override).expanduser().resolve()
    home = Path.home()
    if sys.platform == "darwin":
        path = home / "Library" / "Application Support" / "Splice"
    elif sys.platform == "win32":
        path = Path(os.environ.get("LOCALAPPDATA") or home / "AppData" / "Local") / "Splice"
    else:
        base = os.environ.get("XDG_DATA_HOME") if browser else None
        path = Path(base or home / ".local" / "share") / "splice"
    return path.resolve()


def browser_executable():
    override = os.environ.get("SPLICE_BROWSER")
    if override:
        return shutil.which(override)
    names = ("chromium", "chromium-browser", "google-chrome-stable", "google-chrome", "msedge")
    for name in names:
        candidate = shutil.which(name)
        if candidate:
            return candidate
    if sys.platform == "darwin":
        roots = (Path("/Applications"), Path.home() / "Applications")
        for name in ("Google Chrome", "Chromium", "Microsoft Edge"):
            for root in roots:
                path = root / (name + ".app") / "Contents" / "MacOS" / name
                if path.is_file():
                    return str(path)
    elif sys.platform == "win32":
        roots = [Path(os.environ[key]) for key in ("ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA")
                 if os.environ.get(key)]
        for relative in ("Google/Chrome/Application/chrome.exe", "Microsoft/Edge/Application/msedge.exe",
                         "Chromium/Application/chrome.exe"):
            for root in roots:
                path = root / relative
                if path.is_file():
                    return str(path)
    return None


def font_roots():
    if sys.platform == "darwin":
        return (Path("/System/Library/Fonts"), Path("/Library/Fonts"), Path.home() / "Library/Fonts")
    if sys.platform == "win32":
        local = Path(os.environ.get("LOCALAPPDATA") or Path.home() / "AppData/Local")
        return (Path(os.environ.get("SystemRoot", r"C:\Windows")) / "Fonts", local / "Microsoft/Windows/Fonts")
    return (Path("/usr/share/fonts"),)


def installed_font(family):
    roots = font_roots()
    if sys.platform == "win32":
        import winreg
        key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts"
        for hive, root in zip((winreg.HKEY_LOCAL_MACHINE, winreg.HKEY_CURRENT_USER), roots):
            try:
                with winreg.OpenKey(hive, key) as fonts:
                    for index in range(winreg.QueryInfoKey(fonts)[1]):
                        name, value, kind = winreg.EnumValue(fonts, index)
                        if name.split(" (", 1)[0].casefold() == family.casefold() and kind in (winreg.REG_SZ, winreg.REG_EXPAND_SZ):
                            candidate = (root / os.path.expandvars(value)).resolve()
                            if candidate.is_file() and any(candidate.is_relative_to(folder.resolve()) for folder in roots):
                                return name, candidate
            except FileNotFoundError:
                continue
    if sys.platform in ("darwin", "win32"):
        if Path(family).name != family or family in (".", ".."):
            return None
        for root in roots:
            for directory in (root, root / "Supplemental"):
                for name in (family, family.replace(" ", "")):
                    for extension in (".ttf", ".ttc", ".otf"):
                        candidate = (directory / (name + extension)).resolve()
                        if candidate.is_file() and candidate.is_relative_to(root.resolve()):
                            return family, candidate
    return None
