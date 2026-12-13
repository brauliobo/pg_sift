#!/usr/bin/env bash
# Every function in schema sift or sift_internal that fixes search_path must end it with ", pg_temp" (PostgreSQL searches pg_temp first for relations and types unless pg_temp is named
# explicitly), and every SQL or PL/pgSQL function added from 6.0 onward must fix its search_path. Mirrors test/sql/core/sql_search_path_pg_temp.sql and sql_security.sql without a server.
#
#   scripts/check/sql-search-path.sh
#   scripts/check/sql-search-path.sh --selftest
set -euo pipefail
here=$(cd "$(dirname "$0")/../.." && pwd)
exec python3 -I - "$here" "${1:-}" <<'PY'
import os
import re
import subprocess
import sys

root = sys.argv[1]
arg = sys.argv[2]
if arg not in ('', '--selftest'):
    sys.exit('usage: sql-search-path.sh [--selftest]')

CLAUSE_STOP = (
    r'AS|LANGUAGE|IMMUTABLE|STABLE|VOLATILE|STRICT|CALLED|RETURNS|PARALLEL|COST|ROWS|SUPPORT|'
    r'SET|SECURITY|LEAKPROOF|WINDOW|TRANSFORM|RETURN|BEGIN|ATOMIC|NOT\s+LEAKPROOF|EXTERNAL'
)
FUNC_START = re.compile(
    r'^(?:CREATE\s+(?:OR\s+REPLACE\s+)?|(?P<alter>ALTER)\s+)(?:FUNCTION|PROCEDURE)\s+'
    r'(?P<schema>sift|sift_internal)\.(?P<name>[A-Za-z_][A-Za-z0-9_]*)\s*\(',
    re.I,
)
LANG_RE = re.compile(r'\bLANGUAGE\s+([A-Za-z_]+)\b', re.I)
SP_RE = re.compile(
    rf'\bSET\s+search_path\s*(?:=|TO)\s*(.+?)(?=\s+(?:{CLAUSE_STOP})\b|$)',
    re.I | re.S,
)


def statements(text):
    """Yield (start_line, stmt) with comments, psql meta-commands, and dollar-quoted bodies stripped."""
    out, cur, i, n = [], [], 0, len(text)
    line, stmt_line = 1, 1

    def advance(k):
        nonlocal i, line
        line += text[i:k].count('\n')
        i = k

    while i < n:
        c = text[i]
        if c == '\\' and (i == 0 or text[i - 1] == '\n'):
            end = text.find('\n', i)
            advance(n if end < 0 else end)
        elif text.startswith('--', i):
            end = text.find('\n', i)
            advance(n if end < 0 else end)
        elif text.startswith('/*', i):
            end = text.find('*/', i + 2)
            advance(n if end < 0 else end + 2)
            cur.append(' ')
        elif c in ("'", '"'):
            j = i + 1
            while j < n:
                k = text.find(c, j)
                if k < 0:
                    j = n
                    break
                if text.startswith(c * 2, k):
                    j = k + 2
                    continue
                j = k + 1
                break
            if not cur:
                stmt_line = line
            cur.append(text[i:j])
            advance(j)
        elif c == '$':
            m = re.match(r'\$[A-Za-z_0-9]*\$', text[i:i + 64])
            if m:
                tag = m.group(0)
                j = text.find(tag, i + len(tag))
                end = n if j < 0 else j + len(tag)
                if not cur:
                    stmt_line = line
                cur.append("''")
                advance(end)
                continue
            if not cur:
                stmt_line = line
            cur.append(c)
            advance(i + 1)
        elif c == ';':
            s = ''.join(cur).strip()
            if s:
                out.append((stmt_line, s))
            cur = []
            advance(i + 1)
        else:
            if not cur:
                if c.isspace():
                    advance(i + 1)
                    continue
                stmt_line = line
            cur.append(c)
            advance(i + 1)
    s = ''.join(cur).strip()
    if s:
        out.append((stmt_line, s))
    return out


def matching_paren(s, open_idx):
    depth, i, n = 0, open_idx, len(s)
    while i < n:
        c = s[i]
        if c in ("'", '"'):
            i += 1
            while i < n:
                if s[i] == c:
                    if i + 1 < n and s[i + 1] == c:
                        i += 2
                        continue
                    break
                i += 1
        elif c == '(':
            depth += 1
        elif c == ')':
            depth -= 1
            if depth == 0:
                return i
        i += 1
    return -1


def strip_as_body(tail):
    """Drop single-quoted AS '...' / AS 'lib', 'sym' bodies so literal text inside bodies is ignored."""
    return re.sub(r"\bAS\s+'(?:[^']|'')*'(?:\s*,\s*'(?:[^']|'')*')?", "AS ''", tail, flags=re.I)


def check_file(path, text, require_sql_path):
    hits = []
    for lineno, stmt in statements(text):
        m = FUNC_START.match(stmt)
        if not m:
            continue
        close = matching_paren(stmt, m.end() - 1)
        if close < 0:
            continue
        tail = strip_as_body(stmt[close + 1:])
        fn = f"{m.group('schema')}.{m.group('name')}"
        sps = SP_RE.findall(tail)
        for sp in sps:
            parts = [p.strip().strip("'\"") for p in sp.split(',') if p.strip()]
            if len(parts) < 2 or parts[-1] != 'pg_temp':
                hits.append((path, lineno, fn, f'search_path "{sp.strip()}" does not end in ", pg_temp"'))
        if require_sql_path and not m.group('alter') and not sps:
            lm = LANG_RE.search(tail)
            if lm and lm.group(1).lower() in ('sql', 'plpgsql'):
                hits.append((path, lineno, fn, f'LANGUAGE {lm.group(1).lower()} function has no SET search_path ending in ", pg_temp"'))
    return hits


def is_checked(path):
    m = re.fullmatch(r'sql/(\d+)\.(\d+)/[^/]+\.sql', path)
    if m:
        ver = (int(m.group(1)), int(m.group(2)))
        return (ver >= (6, 0), True)
    if re.fullmatch(r'sql/pg_sift_(?:test|helpers)--[^/]+\.sql', path):
        return (True, False)
    return (False, False)


if arg == '--selftest':
    good = (
        "CREATE OR REPLACE FUNCTION sift.ok_c() RETURNS void\n"
        "AS 'MODULE_PATHNAME', 'sift_ok_c'\n"
        "LANGUAGE C VOLATILE SECURITY INVOKER SET search_path = pg_catalog, pg_temp;\n"
        "CREATE FUNCTION sift_internal.ok_sql(x int) RETURNS int\n"
        "LANGUAGE sql STABLE SET search_path = pg_catalog, sift, pg_temp AS $$\n"
        "SELECT x; SET search_path = pg_catalog;\n"
        "$$;\n"
        "CREATE FUNCTION sift.ok_c_no_path() RETURNS void AS 'MODULE_PATHNAME', 'f' LANGUAGE C;\n"
        "DO $fix$\nBEGIN\nEXECUTE format('ALTER FUNCTION %s SET search_path = %s, pg_temp', 'sift.x()', 'pg_catalog');\nEND $fix$;\n"
    )
    assert not check_file('sql/6.0/ok.sql', good, True), check_file('sql/6.0/ok.sql', good, True)
    bad_cases = (
        ("CREATE OR REPLACE FUNCTION sift.bad_c() RETURNS void AS 'MODULE_PATHNAME', 'f' LANGUAGE C SET search_path = pg_catalog;", 'bad_c'),
        ("CREATE FUNCTION sift_internal.bad_only_temp() RETURNS void AS 'MODULE_PATHNAME', 'f' LANGUAGE C SET search_path = pg_temp;", 'bad_only_temp'),
        ("CREATE FUNCTION sift.bad_sql() RETURNS int LANGUAGE sql AS $$ SELECT 1; $$;", 'bad_sql'),
        ("CREATE FUNCTION sift.bad_plpgsql() RETURNS int LANGUAGE plpgsql AS $fn$ BEGIN RETURN 1; END; $fn$;", 'bad_plpgsql'),
        ("ALTER FUNCTION sift.bad_alter() SET search_path = pg_catalog, sift;", 'bad_alter'),
    )
    for sql, name in bad_cases:
        got = check_file('sql/6.0/bad.sql', '\n' + sql, True)
        assert len(got) == 1 and got[0][1] == 2 and name in got[0][2], (name, got)
    assert not is_checked('sql/5.0/24-install-notices.sql')[0]
    assert not is_checked('sql/5.1/27-upgrade-check.sql')[0]
    assert is_checked('sql/6.0/43-resources.sql') == (True, True)
    assert is_checked('sql/pg_sift_test--1.0.sql') == (True, False)
    print('check-sql-search-path selftest: ok')
    sys.exit(0)

names = subprocess.run(
    ['git', '-C', root, 'ls-files', 'sql/'],
    capture_output=True, text=True, check=True,
).stdout.split()
hits = []
checked = 0
for path in names:
    check_it, require_sql_path = is_checked(path)
    if not check_it:
        continue
    checked += 1
    with open(os.path.join(root, path), encoding='utf-8', errors='replace') as f:
        hits.extend(check_file(path, f.read(), require_sql_path))
for path, lineno, fn, why in hits:
    print(f'{path}:{lineno}: {fn}: {why}')
print(f'check-sql-search-path: {len(hits)} violation(s) across {checked} SQL file(s)')
sys.exit(1 if hits else 0)
PY
