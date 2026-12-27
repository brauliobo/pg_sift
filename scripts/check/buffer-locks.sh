#!/usr/bin/env bash
# A buffer lock mode that crosses a sift function is SIFT_BUF_LOCK_*: the Rust library is one build for every PostgreSQL major and BufferLockMode is renumbered by
# PostgreSQL 19 (BUFFER_LOCK_EXCLUSIVE is 3, was 2). PostgreSQL's names are only the literal mode of a LockBuffer call; a variable mode goes to sift_pg_lock_buffer.
#   scripts/check/buffer-locks.sh              the tracked sources of src/
#   scripts/check/buffer-locks.sh --selftest
set -euo pipefail
cd "$(dirname "$0")/../.."
exec python3 -I - "$@" <<'PY'
import re, subprocess, sys

LITERAL = re.compile(r'\bLockBuffer\s*\((?:[^,()]|\([^()]*\))*,\s*BUFFER_LOCK_\w+\s*\)')
RULES = ((re.compile(r'\bBUFFER_LOCK_\w+'), 'pass SIFT_BUF_LOCK_*: PostgreSQL lock modes are only the literal mode of LockBuffer'),
         (re.compile(r'\bLockBuffer\s*\('), 'a mode that is not a literal goes through sift_pg_lock_buffer'))


def findings(path, text):
    code = re.sub(r'/\*.*?\*/|//[^\n]*', lambda m: '\n' * m[0].count('\n'), text, flags=re.S)
    code = LITERAL.sub('', code)
    return [f'{path}:{n}: {why}' for n, line in enumerate(code.split('\n'), 1) for rx, why in RULES if rx.search(line)]


if sys.argv[1:] == ['--selftest']:
    assert not findings('a.c', 'LockBuffer((Buffer) a->i[0], BUFFER_LOCK_SHARE); ConditionalLockBuffer(b); /* BUFFER_LOCK_SHARE */\n')
    for bad in ('LockBuffer(b, mode);', 'f(rel, BUFFER_LOCK_EXCLUSIVE);', 'if (mode == BUFFER_LOCK_EXCLUSIVE)'):
        assert findings('a.c', bad), bad
    print('check-buffer-locks selftest: ok')
    sys.exit(0)

files = subprocess.check_output(['git', 'ls-files', '-z', 'include/*.h', 'postgres/*.c', 'postgres/*.h'], text=True).rstrip('\0').split('\0')
found = [f for p in files for f in findings(p, open(p).read())]
print('\n'.join(found) if found else 'check-buffer-locks: ok')
sys.exit(1 if found else 0)
PY
