#!/usr/bin/env bash
# A TAP test that sleeps 0.5 s or more (shell/perl sleep or executable SQL pg_sleep, including heredocs)
# for a state to arrive wastes wall time on fast hosts and still races on slow ones. Wait on an observable
# condition with wait_for / sess_wait (test/t/lib/common.bash), tap_tx_hold / tap_tx_wait_blocked
# (test/t/lib/conc.bash), or poll_query_until (perl). Query-text matches (pg_stat_activity / running) and
# documented product observation windows (`# sleep-ok: <reason>` or `-- sleep-ok: <reason>`) are exempt.
# Existing unmigrated sites are tracked in scripts/check/tap-sleeps.allow; counts may only decrease, and
# stale allowances (actual < allowed or missing file) fail.
#   scripts/check/tap-sleeps.sh [--selftest]
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
here=$(cd "$(dirname "$0")/../.." && pwd)
exec python3 -I - "$here" "${1:-}" <<'PY'
import os
import re
import sys
import tempfile

root, arg = sys.argv[1], sys.argv[2]

SHELL_SLEEP = re.compile(r'\bsleep\s*\(?\s*([1-9][0-9]*(?:\.[0-9]+)?|0\.[5-9][0-9]*)(?:\s|$|\)|;|&)')
SQL_SLEEP = re.compile(r'\bpg_sleep\s*\(\s*([1-9][0-9]*(?:\.[0-9]+)?|0\.[5-9][0-9]*)\s*\)', re.I)
SLEEP_OK = re.compile(r'(?:#|--)\s*sleep-ok:\s*\S')
QUERY_MATCH = re.compile(
    r'\bpg_stat_activity\b|\bquery\s*(?:=|LIKE|ILIKE|~)\s*[\'"]|\brunning\s+\S+\s+[\'"]',
    re.I,
)


def count_sleeps_in_text(text):
    n = 0
    for line in text.splitlines():
        s = line.lstrip()
        if not s or s.startswith('#') or s.startswith('--'):
            continue
        if SLEEP_OK.search(line):
            continue
        hit_sh = bool(SHELL_SLEEP.search(line))
        hit_sql = bool(SQL_SLEEP.search(line)) and not bool(QUERY_MATCH.search(line))
        if hit_sh or hit_sql:
            n += 1
    return n


def scan_tree(base):
    counts = {}
    tdir = os.path.join(base, 'test/t')
    if not os.path.isdir(tdir):
        return counts
    for r, _, files in os.walk(tdir):
        for fn in sorted(files):
            if not fn.endswith(('.sh', '.pl', '.bash')):
                continue
            p = os.path.join(r, fn)
            rel = os.path.relpath(p, tdir).replace(os.sep, '/')
            with open(p, encoding='utf-8', errors='replace') as fh:
                n = count_sleeps_in_text(fh.read())
            if n:
                counts[rel] = n
    return counts


def load_allow(path):
    sys.path.insert(0, os.path.join(root, 'scripts/lib'))
    from fragments import fragment_paths
    allow = {}
    for fp in fragment_paths(path):
        with open(fp, encoding='utf-8') as fh:
            for lineno, raw in enumerate(fh, 1):
                line = raw.strip()
                if not line or line.startswith('#'):
                    continue
                parts = line.split('\t')
                if len(parts) != 2 or not parts[1].isdigit():
                    raise ValueError(f'{fp}:{lineno}: expected FILE<TAB>COUNT, got {raw!r}')
                allow[parts[0]] = int(parts[1])
    return allow


def check_tree(base, allow_path):
    counts = scan_tree(base)
    allow = load_allow(allow_path)
    errs = []
    for rel in sorted(set(counts) | set(allow)):
        actual = counts.get(rel, 0)
        allowed = allow.get(rel, 0)
        if actual > allowed:
            errs.append(
                f"{rel}: {actual} sleep(s) of 0.5 s or more, {allowed} allowed: "
                "observe the state with wait_for/sess_wait (test/t/lib/common.bash), "
                "tap_tx_hold (test/t/lib/conc.bash), or poll_query_until (perl); "
                "for a product observation window add `# sleep-ok: <reason>`"
            )
        elif actual < allowed:
            action = 'delete the row' if actual == 0 else f'lower it to {actual}'
            errs.append(
                f"{rel}: stale allowance in scripts/check/tap-sleeps.allow "
                f"(allows {allowed}, found {actual}): {action}"
            )
    return errs


def selftest():
    base_tmp = '/dev/shm' if os.path.isdir('/dev/shm') else None
    with tempfile.TemporaryDirectory(dir=base_tmp) as d:
        os.makedirs(os.path.join(d, 'test/t/lib'), exist_ok=True)

        def put(rel, content):
            p = os.path.join(d, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, 'w', encoding='utf-8') as fh:
                fh.write(content)

        put('test/t/a.sh', 'sleep 2\nsleep 0.1\n# sleep 5\nx=$(sleep 1; echo)\n')
        put('test/t/b.sh', 'sleep 0.05\nwait_for true 5\nsleep 2 # sleep-ok: product backoff window\n')
        put('test/t/c.sh', 'sleep 1\n')
        put('test/t/d.pl', 'sleep(3);\nsleep 2;\nselect(undef, undef, undef, 0.1);\n# sleep 9;\nusleep(2000000);\n')
        put('test/t/heredoc.sh', "sql n <<'SQL'\n-- SELECT pg_sleep(5);\nSELECT pg_sleep(2);\nPERFORM pg_sleep(0.5);\nSELECT pg_sleep(1); -- sleep-ok: product retry window\nSQL\n")
        put('test/t/query_match.sh',
            "wait_for \"running ds '%pg_sleep(3)%'\" 30\n"
            "sql n \"SELECT pid FROM pg_stat_activity WHERE query LIKE '%pg_sleep(60)%'\"\n"
            "sql n \"SELECT count(*) FROM pg_stat_activity WHERE query = 'SELECT pg_sleep(6)'\"\n")
        put('test/t/empty_ok.sh', 'sleep 1 # sleep-ok:\n')
        put('test/t/lib/bad.bash', 'sleep 1\n')

        allow_file = os.path.join(d, 'allow')
        with open(allow_file, 'w', encoding='utf-8') as fh:
            fh.write('a.sh\t2\nstale.sh\t1\n')
        got = '\n'.join(check_tree(d, allow_file))
        assert 'c.sh: 1 sleep(s)' in got, f'unallowed shell sleep missed: {got}'
        assert 'd.pl: 2 sleep(s)' in got, f'perl sleeps missed: {got}'
        assert 'heredoc.sh: 2 sleep(s)' in got, f'heredoc SQL pg_sleep missed: {got}'
        assert 'empty_ok.sh: 1 sleep(s)' in got, f'empty sleep-ok passed: {got}'
        assert 'lib/bad.bash: 1 sleep(s)' in got, f'library sleep missed: {got}'
        assert 'stale.sh: stale allowance' in got, f'stale allowance missed: {got}'
        assert 'a.sh:' not in got, f'allowed sleeps refused: {got}'
        assert 'b.sh:' not in got, f'short or documented window refused: {got}'
        assert 'query_match.sh:' not in got, f'query-text match refused: {got}'

        with open(allow_file, 'w', encoding='utf-8') as fh:
            fh.write('a.sh\t1\n')
        got2 = '\n'.join(check_tree(d, allow_file))
        assert 'a.sh: 2 sleep(s)' in got2, f'over-allowance missed: {got2}'

        with open(allow_file, 'w', encoding='utf-8') as fh:
            fh.write('a.sh\t3\n')
        got3 = '\n'.join(check_tree(d, allow_file))
        assert 'a.sh: stale allowance' in got3, f'slack allowance missed: {got3}'

    print('check-tap-sleeps selftest ok')
    return 0


if arg == '--selftest':
    sys.exit(selftest())

errs = check_tree(root, os.path.join(root, 'scripts/check/tap-sleeps.allow'))
if errs:
    print('\n'.join(errs))
    sys.exit(1)
print('tap sleeps: all test/t sleeps match scripts/check/tap-sleeps.allow')
PY
