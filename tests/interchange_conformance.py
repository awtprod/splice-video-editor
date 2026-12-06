"""The reference's timeline interchange tests against the native port, counted honestly.

Runs the interchange suites with ``SPLICE_INTERCHANGE_RENDERER`` set to the native binary and
``SPLICE_INTERCHANGE_TRACE`` recording every call that reaches it, then sorts each test into:

* **native**: it called the binary at least once and passed;
* **native, failed**: it called the binary and failed or errored;
* **reference only**: it passed without calling the binary (it tests a reference-only part, or
  only fixtures);
* **skipped**: skipped (``native_skip``: a test of the reference's internals, or a missing tool).

    python3 tests/interchange_conformance.py native/target/release/splice-interchange [--json summary.json]

Exit status 1 when any test failed. The per-test table is printed; ``--json`` writes it too.

``--baseline`` first runs the same suites on the reference (in a child process) and then fails
only for tests the reference passes and the native port does not; tests that fail on the
reference too (on this platform) are listed apart. CI uses it on Windows, where the reference's
interchange suites never ran before; on Linux every reference test passes, so the two agree.
"""
import subprocess
import importlib.util  # noqa: F401  (tests/test_interchange.py reads importlib.util through __import__)
import json
import os
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MODULES = ['tests.test_interchange', 'tests.test_interchange_hardening', 'tests.test_interchange_linked',
           'tests.test_interchange_regressions', 'tests.test_interchange_round2', 'tests.test_interchange_xmeml',
           'tests.test_markers_interchange']


class Recorder(unittest.TextTestResult):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.outcomes = {}

    def addSuccess(self, test):
        super().addSuccess(test)
        self.outcomes[test.id()] = 'pass'

    def addFailure(self, test, err):
        super().addFailure(test, err)
        self.outcomes[test.id()] = 'fail'

    def addError(self, test, err):
        super().addError(test, err)
        self.outcomes[test.id() if hasattr(test, 'id') else str(test)] = 'error'

    def addSkip(self, test, reason):
        super().addSkip(test, reason)
        self.outcomes[test.id()] = f'skip: {reason}'

    def addExpectedFailure(self, test, err):
        super().addExpectedFailure(test, err)
        self.outcomes[test.id()] = 'expected failure'

    def addUnexpectedSuccess(self, test):
        super().addUnexpectedSuccess(test)
        self.outcomes[test.id()] = 'unexpected success'


def reference_outcomes():
    """Each test's outcome on the reference, run in a child process with the switch unset."""
    with tempfile.TemporaryDirectory() as scratch:
        out = Path(scratch) / 'reference.json'
        env = {k: v for k, v in os.environ.items() if k not in ('SPLICE_INTERCHANGE_RENDERER', 'SPLICE_INTERCHANGE_TRACE')}
        subprocess.run([sys.executable, str(Path(__file__).resolve()), '--reference', str(out)], env=env, timeout=3600)
        return json.loads(out.read_text())


def main():
    args = [a for a in sys.argv[1:]]
    sys.path.insert(0, str(ROOT))
    sys.path.insert(0, str(ROOT / 'tests'))
    if args and args[0] == '--reference':
        suite = unittest.defaultTestLoader.loadTestsFromNames(MODULES)
        result = unittest.TextTestRunner(verbosity=1, resultclass=Recorder, stream=sys.stderr).run(suite)
        Path(args[1]).write_text(json.dumps(result.outcomes))
        return 0
    summary_path = None
    if '--json' in args:
        index = args.index('--json')
        summary_path = args[index + 1]
        del args[index:index + 2]
    baseline = None
    if '--baseline' in args:
        args.remove('--baseline')
        baseline = reference_outcomes()
    exe = str(Path(args[0]).resolve())
    with tempfile.TemporaryDirectory() as scratch:
        trace = Path(scratch) / 'trace.jsonl'
        trace.touch()
        os.environ['SPLICE_INTERCHANGE_RENDERER'] = exe
        os.environ['SPLICE_INTERCHANGE_TRACE'] = str(trace)
        suite = unittest.defaultTestLoader.loadTestsFromNames(MODULES)
        started = time.monotonic()
        runner = unittest.TextTestRunner(verbosity=2, resultclass=Recorder, stream=sys.stderr)
        result = runner.run(suite)
        took = time.monotonic() - started
        calls = {}
        for line in trace.read_text().splitlines():
            record = json.loads(line)
            calls.setdefault(record['test'], []).append(f"{record['op']}{':' + record['format'] if record.get('format') else ''}")
    rows = []
    for test, outcome in sorted(result.outcomes.items()):
        used = calls.get(test, [])
        if outcome.startswith('skip'):
            kind = 'skipped'
        elif outcome == 'pass':
            kind = 'native' if used else 'reference only'
        else:
            kind = 'native, failed' if used else 'reference only, failed'
        rows.append({'test': test, 'outcome': outcome, 'kind': kind, 'calls': len(used), 'ops': sorted(set(used))})
    counts = {}
    for row in rows:
        counts[row['kind']] = counts.get(row['kind'], 0) + 1
    print(f'{"test":100} {"kind":24} calls')
    for row in rows:
        print(f'{row["test"][:100]:100} {row["kind"]:24} {row["calls"]}')
    print(f'\n{len(rows)} tests in {took:.0f} s: ' + ', '.join(f'{kind} {count}' for kind, count in sorted(counts.items())))
    unattributed = sum(len(v) for k, v in calls.items() if k == '?')
    if unattributed:
        print(f'{unattributed} binary calls made outside a test (setUpClass fixtures)')
    failed = [row for row in rows if 'failed' in row['kind']]
    if baseline is not None:
        both = [row for row in failed if baseline.get(row['test']) not in ('pass', None)]
        failed = [row for row in failed if row not in both]
        for row in both:
            print(f'fails on the reference too here: {row["test"]} (reference: {baseline.get(row["test"])})')
        print(f'{len(both)} tests fail on the reference too on this platform; {len(failed)} fail only on the native port')
    if summary_path:
        Path(summary_path).write_text(json.dumps({'counts': counts, 'tests': rows, 'seconds': round(took, 1),
                                                  'baseline': baseline}, indent=2) + '\n')
    for row in failed:
        print(f'FAILED natively: {row["test"]}')
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
