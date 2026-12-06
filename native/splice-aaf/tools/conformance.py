"""Runs the reference's AAF tests one by one against the native writer and counts, per test,
whether it passed and how many times it started the `splice-aaf` binary.

    SPLICE_AAF_WRITER=native/target/release/splice-aaf python native/splice-aaf/tools/conformance.py [log.jsonl]

Run from the repository root with pyaaf2 and olefile installed (tests/aaf-test-requirements.txt).
Prints one line per test and a total; exits 1 if a test failed or a test that ran started the
binary zero times without being listed as reference-only.
"""
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, os.getcwd())
MODULES = ['tests.test_aaf_container', 'tests.test_aaf_export']


def tests():
    loader = unittest.TestLoader()
    for module in MODULES:
        suite = loader.loadTestsFromName(module)
        stack = [suite]
        while stack:
            item = stack.pop(0)
            if isinstance(item, unittest.TestSuite):
                stack = list(item) + stack
            else:
                yield item.id()


def main():
    if not os.environ.get('SPLICE_AAF_WRITER'):
        sys.exit('set SPLICE_AAF_WRITER to the splice-aaf binary')
    out = Path(sys.argv[1]) if len(sys.argv) > 1 else None
    rows, failed = [], False
    for test in tests():
        with tempfile.NamedTemporaryFile(suffix='.jsonl', delete=False) as log:
            log_path = log.name
        env = dict(os.environ, SPLICE_AAF_LOG=log_path, SPLICE_AAF_TEST=test)
        run = subprocess.run([sys.executable, '-m', 'unittest', test], capture_output=True, text=True, env=env, timeout=1800)
        calls = [json.loads(line) for line in Path(log_path).read_text().splitlines() if line.strip()]
        os.unlink(log_path)
        tail = run.stderr.strip().splitlines()[-1] if run.stderr.strip() else ''
        skipped = 'skipped' in tail
        status = 'pass' if run.returncode == 0 and not skipped else 'skip' if run.returncode == 0 else 'FAIL'
        commands = sorted({' '.join(c['command']) for c in calls})
        rows.append({'test': test, 'status': status, 'binaryRuns': len(calls), 'commands': commands})
        print(f"{status:4} {len(calls):4} runs  {test}  {', '.join(commands)}", flush=True)
        if status == 'FAIL':
            failed = True
            print(run.stderr[-3000:], flush=True)
        if status == 'pass' and not calls:
            failed = True
            print('     passed without starting the binary', flush=True)
    passed = sum(r['status'] == 'pass' for r in rows)
    native = sum(r['status'] == 'pass' and r['binaryRuns'] > 0 for r in rows)
    print(f'{len(rows)} tests: {passed} pass ({native} started the binary), '
          f"{sum(r['status'] == 'skip' for r in rows)} skipped, {sum(r['status'] == 'FAIL' for r in rows)} failed")
    if out:
        out.write_text(''.join(json.dumps(r) + '\n' for r in rows))
    sys.exit(1 if failed else 0)


if __name__ == '__main__':
    main()
