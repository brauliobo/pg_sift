#!/usr/bin/env python3
"""The hygiene of the test manifests and of the high-level harnesses (Spec 84), in lint.sh.

  scripts/check/test-hygiene.py [--strict-harnesses] [--root DIR]
  scripts/check/test-hygiene.py --selftest

Manifests (no PostgreSQL, no build):
  - scripts/ci/regress-times.tsv names no test that test/sql no longer has, and no test twice;
  - every TESTING_REGRESS line of scripts/build/testing-regress{.mk,/*.mk} names a test (or a pattern with %) that test/sql has;
  - scripts/weights-*.tsv, scratch.tsv name no job twice (the loader keeps the last row, so the first one lied);
  - a regression test never sorts by a constant (`ORDER BY 1::text` casts the number 1, it names no column): its rows come out in scan order;
  - a regression test never runs EXPLAIN (SIFT ...) without a server_version_num >= 180000 guard (PostgreSQL 17 has no extension EXPLAIN options);
  - a psql table header in test/expected is as wide as the dashes under it: psql pads a centered header with trailing spaces, and the test diffs byte for byte;
  - the output of a plain EXPLAIN in an expected file shows no SubPlan N or InitPlan N: PostgreSQL 19 names and numbers them per kind (SubPlan any_1, InitPlan expr_1),
    so the test reads the plan through regexp_replace(..., 'SubPlan ([a-z]+_)?\\d+', 'SubPlan', 'g') (InitPlan alike), or an alternate NAME_N.out holds the other spelling;
  - a `# tap: pooled` shell test (test/t) that runs CREATE DATABASE pins no sift. setting in node_init: the pool sets it on the database of the node alone, never on the ones the test creates.
  - a `# tap: pooled` shell test connects through $(node_sock NAME), never $(dir NAME)/sock: a pooled node is a database of the cluster of the lane, its directory holds no socket.
  - a `# tap: pooled` shell test neither reads cluster-wide row-lock counts nor changes server configuration with ALTER SYSTEM.
  - a test/t compare never calls a SQL function after set_config in the same call: the function runs the plan it cached under the settings before (EXECUTE the query text).
High-level harnesses (test/{corpus,col,plan,fuzz,matrix}/, scripts/{corpus,coldiff,plangate,coverage,fast-gate}.sh) run on Format 1, Format 2.0 and the release library:
  - match aggregate providers by their names as a family, matching each JSON provider value individually.
  - the maintenance and the explanation go through the public 6.0 API (sift.promote, sift.merge, sift.maintain, sift.explain_why), never through the retired
    sift.col_promote, sift.col_merge, sift.table_maintain, sift.col_auto_merge, sift.enable_count or sift._test_explain_why.
The harnesses of the workstreams that have not landed (PENDING below, with the count of findings each had when this check was written) may not get another finding;
--strict-harnesses (and an empty PENDING) makes every finding an error. A pending file with no finding left is reported: delete its line.
"""
import argparse
import collections
import fnmatch
import glob
import os
import re
import subprocess
import sys
import tempfile
import unicodedata

HERE = os.path.dirname(os.path.abspath(__file__))
HARNESS_DIRS = ['test/corpus', 'test/col', 'test/plan', 'test/fuzz', 'test/matrix', 'scripts/load']
HARNESS_FILES = ['scripts/run/corpus.sh', 'scripts/run/coldiff.sh', 'scripts/run/plangate.sh', 'scripts/run/coverage.sh', 'scripts/fast-gate.sh']
SUFFIXES = ('.sql', '.py', '.sh', '.bash', '.tsv')
RULES = [
    (re.compile(r'Custom Scan \(Sift Aggregate\)|%"Sift Aggregate"%'),
     "an exact Sift Aggregate plan node: match the aggregate family against individual Custom Plan Provider values"),
    (re.compile(r"sift\.(?:col_promote|col_merge|table_maintain|col_auto_merge|enable_count|_test_explain_why)\b"),
     "a retired SQL name: use the public 6.0 API (sift.promote, sift.merge, sift.maintain, sift.explain_why), or drop the setting the harness no longer needs"),
]
# harness -> (workstream that owns it, findings it had): delete a line when its workstream has fixed the file
PENDING = {}


def rows(path):
    with open(path, encoding='utf-8') as f:
        for n, line in enumerate(f, 1):
            line = line.rstrip('\n')
            if line.strip() and not line.startswith('#'):
                yield n, line.split('\t')


def sql_tests(root):
    d = os.path.join(root, 'test/sql')
    return {os.path.relpath(os.path.join(r, f), d)[:-4] for r, _, files in os.walk(d) for f in files if f.endswith('.sql')}


def check_regress_times(root, tests):
    seen, errs = {}, []
    for n, c in rows(os.path.join(root, 'scripts/ci/regress-times.tsv')):
        if c[0] not in tests:
            errs.append(f"scripts/ci/regress-times.tsv:{n}: {c[0]} has no test/sql/{c[0]}.sql: delete the row (a test that was removed or renamed keeps no time)")
        elif c[0] in seen:
            errs.append(f"scripts/ci/regress-times.tsv:{n}: {c[0]} twice (first at line {seen[c[0]]}): keep the one row of the last measurement")
        seen[c[0]] = n
    return errs


def check_testing_regress(root, tests):
    errs = []
    lists = ['scripts/build/testing-regress.mk'] + sorted(os.path.relpath(f, root) for f in glob.glob(os.path.join(root, 'scripts/build/testing-regress/*.mk')))
    for rel in lists:
        with open(os.path.join(root, rel), encoding='utf-8') as f:
            for n, line in enumerate(f, 1):
                m = re.match(r'TESTING_REGRESS \+?= (.*)$', line.rstrip('\n'))
                if not m:
                    continue
                for pat in m.group(1).split():
                    if not any(fnmatch.fnmatchcase(t, pat.replace('%', '*')) for t in tests):
                        errs.append(f"{rel}:{n}: TESTING_REGRESS {pat} matches no test/sql/*.sql: delete the line, or name the test it was meant for")
    return errs


def check_weights(root):
    errs = []
    sd = os.path.join(root, 'scripts', 'ci')
    for name in sorted(f for f in os.listdir(sd) if re.fullmatch(r'(weights-[a-z]+|scratch)\.tsv', f)):
        seen = {}
        for n, c in rows(os.path.join(sd, name)):
            if c[0] in seen:
                errs.append(f"scripts/ci/{name}:{n}: {c[0]} twice (first at line {seen[c[0]]}): the loader keeps the last row, delete the stale one")
            seen[c[0]] = n
    return errs


POOLED_PIN = re.compile(r'node_init \S+ \d+ "([^"]*)"')
POOLED_SOCK = re.compile(r'\$\(dir [^)]+\)/sock')
POOLED_ROWLOCK_STATS = re.compile(r'\bsift\._test_rowlock_stats\s*\(', re.I)
POOLED_ALTER_SYSTEM = re.compile(r'\bALTER\s+SYSTEM\s+(?:SET|RESET)\b', re.I)


def tap_scripts(root, suffixes=('.sh',)):
    for r, _, files in os.walk(os.path.join(root, 'test/t')):
        for f in sorted(x for x in files if x.endswith(suffixes)):
            rel = os.path.relpath(os.path.join(r, f), root)
            with open(os.path.join(root, rel), encoding='utf-8', errors='replace') as fh:
                yield rel, fh.read()


def line_of(text, m):
    return text.count('\n', 0, m.start()) + 1


def check_pooled_taps(root):
    errs = []
    for rel, text in tap_scripts(root):
        if '\n# tap: pooled\n' not in text:
            continue
        errs += [f"{rel}:{line_of(text, m)}: a pooled node has no socket in its directory (it is a database of the cluster of the lane): connect through $(node_sock NAME)"
                 for m in POOLED_SOCK.finditer(text)]
        errs += [f"{rel}:{line_of(text, m)}: row-lock counts are cluster-wide: drop `# tap: pooled` to isolate the counts and transaction horizon"
                 for m in POOLED_ROWLOCK_STATS.finditer(text)]
        errs += [f"{rel}:{line_of(text, m)}: ALTER SYSTEM changes the entire cluster: drop `# tap: pooled` to isolate its configuration"
                 for m in POOLED_ALTER_SYSTEM.finditer(text)]
        for m in POOLED_PIN.finditer(text):
            if 'CREATE DATABASE' in text and re.search(r'^sift\.[a-z0-9_]+ = ', m.group(1), re.M):
                errs.append(f"{rel}:{line_of(text, m)}: a pooled node pins a sift. setting and the test runs CREATE DATABASE, where the pool never sets it: "
                            "drop `# tap: pooled`, so the setting is the server's")
    return sorted(errs)


SETTING_THEN_CALL = re.compile(r"set_config\([^)]*\);\s*\w+ := \w+\(\)")


def check_cached_compares(root):
    return sorted(f"{rel}:{line_of(text, m)}: a SQL function called after set_config runs the plan it cached under the settings before, so the compare reads one plan twice: "
                  "EXECUTE the query text after each setting" for rel, text in tap_scripts(root, ('.sh', '.pl')) for m in SETTING_THEN_CALL.finditer(text))


CONSTANT_ORDER = re.compile(r'\bORDER BY \d+::', re.I)
EXPLAIN_SIFT = re.compile(r'\bEXPLAIN\s*\([^)]*\bSIFT\b', re.I)
SERVER_VERSION_GUARD = re.compile(r'\bserver_version_num\b', re.I)


def check_constant_order(root):
    errs = []
    d = os.path.join(root, 'test/sql')
    for r, _, files in os.walk(d):
        for f in sorted(x for x in files if x.endswith('.sql')):
            rel = os.path.relpath(os.path.join(r, f), root)
            with open(os.path.join(root, rel), encoding='utf-8', errors='replace') as fh:
                errs += [f"{rel}:{n}: ORDER BY a cast number sorts by a constant, so the rows come in scan order: sort by the column itself "
                         "(e.g. `ORDER BY idx::text COLLATE \"C\"`)" for n, line in enumerate(fh, 1) if CONSTANT_ORDER.search(line)]
    return sorted(errs)


def check_explain_sift_guard(root):
    errs = []
    d = os.path.join(root, 'test/sql')
    for r, _, files in os.walk(d):
        for f in sorted(x for x in files if x.endswith('.sql')):
            rel = os.path.relpath(os.path.join(r, f), root)
            with open(os.path.join(root, rel), encoding='utf-8', errors='replace') as fh:
                text = fh.read()
            clean = re.sub(r'--[^\n]*', lambda m: ' ' * len(m.group(0)), text)
            matches = list(EXPLAIN_SIFT.finditer(clean))
            if not matches or SERVER_VERSION_GUARD.search(clean):
                continue
            exp_base = os.path.join(root, 'test/expected', os.path.relpath(os.path.join(r, f), d)[:-4])
            if glob.glob(exp_base + '_[0-9].out'):
                continue
            for m in matches:
                errs.append(f"{rel}:{line_of(clean, m)}: EXPLAIN (SIFT) is PostgreSQL 18+ only: guard it with "
                            "current_setting('server_version_num')::int >= 180000 (do not delete the check)")
    return sorted(errs)


PLAN_LABEL = re.compile(r'\b(?:SubPlan|InitPlan) \d+\b')
EXPLAIN_START = re.compile(r'(?:step \S+: )?EXPLAIN\b', re.I)
EXPLAIN_END = re.compile(r'\(\d+ rows?\)$|ERROR: |step ')
SOURCES = {'test/expected': ('test/sql', '.sql'), 'test/isolation/expected': ('test/isolation/specs', '.spec')}


def alternate(root, d, rel):
    m = re.fullmatch(r'(.*)_\d+\.out', rel)
    src, ext = SOURCES[d]
    return bool(m) and os.path.isfile(os.path.join(root, d, m.group(1) + '.out')) and not os.path.isfile(os.path.join(root, src, rel[:-4] + ext))


def check_plan_labels(root):
    errs = []
    for d in SOURCES:
        for r, _, files in os.walk(os.path.join(root, d)):
            for f in sorted(x for x in files if x.endswith('.out')):
                path = os.path.join(r, f)
                if alternate(root, d, os.path.relpath(path, os.path.join(root, d))) or glob.glob(path[:-4] + '_[0-9].out'):
                    continue
                explain = False
                with open(path, encoding='utf-8', errors='replace') as fh:
                    for n, line in enumerate(fh, 1):
                        if EXPLAIN_START.match(line):
                            explain = True
                        elif EXPLAIN_END.match(line):
                            explain = False
                        elif explain and PLAN_LABEL.search(line):
                            errs.append(f"{os.path.relpath(path, root)}:{n}: a plain EXPLAIN shows {PLAN_LABEL.search(line).group(0)}, which PostgreSQL 19 names and numbers "
                                        "per kind (SubPlan any_1): read the plan through regexp_replace(..., '(SubPlan|InitPlan) ([a-z]+_)?\\d+', '\\1', 'g')")
    return errs


TABLE_RULE = re.compile(r'^-+(\+-+)*$')


def display_width(text):
    return sum(0 if unicodedata.combining(c) else 2 if unicodedata.east_asian_width(c) in 'WF' else 1 for c in text)


def check_table_headers(root):
    errs = []
    for r, _, files in os.walk(os.path.join(root, 'test/expected')):
        for f in sorted(x for x in files if x.endswith('.out')):
            path = os.path.join(r, f)
            with open(path, encoding='utf-8', errors='replace') as fh:
                lines = fh.read().split('\n')
            errs += [f"{os.path.relpath(path, root)}:{n}: the header is {display_width(head)} columns wide and the rule under it {len(rule)}: psql pads "
                     "the header with trailing spaces, keep the bytes the test prints" for n, (head, rule) in enumerate(zip(lines, lines[1:]), 1)
                     if rule != '--' and TABLE_RULE.match(rule) and head and not TABLE_RULE.match(head) and display_width(head) != len(rule)]
    return errs


SQL_MAX_DEPTH = 3
SQL_INC_RE = re.compile(r'^\s*\\(i|ir)\s+(\S+)')
DELIVERY_LABEL_RE = re.compile(
    r'(?:^|[_-])(?:rc|w|r|spec|prompt|ticket|task|item|track|phase|stage|wave|batch)[_-]?\d+(?:[_-]|$)',
    re.I,
)


def check_sql_depth(root, tests):
    errs = []
    for t in sorted(tests):
        depth = t.count('/')
        if depth > SQL_MAX_DEPTH:
            errs.append(
                f"test/sql/{t}.sql: directory depth {depth} exceeds Makefile discovery limit of {SQL_MAX_DEPTH} "
                "subdirectories beneath test/sql: move the test shallower so make installcheck and CI discover it"
            )
    return errs


def check_orphan_stems(root, tests):
    errs = []
    for out_dir, (src_dir, ext) in SOURCES.items():
        full_out = os.path.join(root, out_dir)
        full_src = os.path.join(root, src_dir)
        if not os.path.isdir(full_out):
            continue
        if out_dir == 'test/expected':
            srcs = tests
        else:
            srcs = (
                {os.path.relpath(os.path.join(r, f), full_src)[:-len(ext)]
                 for r, _, files in os.walk(full_src) for f in files if f.endswith(ext)}
                if os.path.isdir(full_src) else set()
            )
        outs = {
            os.path.relpath(os.path.join(r, f), full_out)[:-4]
            for r, _, files in os.walk(full_out) for f in files if f.endswith('.out')
        }
        for stem in sorted(outs):
            if stem in srcs:
                continue
            m = re.fullmatch(r'(.*)_\d+', stem)
            if m and m.group(1) in srcs and m.group(1) in outs:
                continue
            errs.append(
                f"{out_dir}/{stem}.out: orphan expected output with no {src_dir}/{stem}{ext}: "
                "delete the orphan output or restore its test"
            )
    focus_dir = os.path.join(root, 'scripts/focus')
    if os.path.isdir(focus_dir):
        for r, _, files in os.walk(focus_dir):
            for f in sorted(x for x in files if x.endswith('.tsv')):
                stem = os.path.relpath(os.path.join(r, f), focus_dir)[:-4]
                if stem == '_hot':
                    continue
                if stem not in tests:
                    errs.append(
                        f"scripts/focus/{stem}.tsv: orphan focus row with no test/sql/{stem}.sql: "
                        "delete the stale focus file or regenerate scripts/focus/"
                    )
    return errs


def _resolve_sql_include(root, rel_file, kind, target, is_top_level):
    if kind == 'ir' and not is_top_level:
        return os.path.normpath(os.path.join(os.path.dirname(rel_file), target))
    return os.path.normpath(target)


def check_sql_includes(root):
    errs = []
    graph = {}
    roots_to_scan = []
    for base in ('test/sql', 'test/common/sql'):
        full = os.path.join(root, base)
        if not os.path.isdir(full):
            continue
        for r, _, files in os.walk(full):
            for f in sorted(x for x in files if x.endswith('.sql')):
                rel = os.path.relpath(os.path.join(r, f), root)
                roots_to_scan.append((rel, base == 'test/sql'))
    for rel, is_top in roots_to_scan:
        edges = []
        with open(os.path.join(root, rel), encoding='utf-8', errors='replace') as fh:
            for n, line in enumerate(fh, 1):
                m = SQL_INC_RE.match(line)
                if not m:
                    continue
                kind, raw_target = m.group(1), m.group(2).strip('\'"')
                if raw_target.startswith(':') or '$' in raw_target or '`' in raw_target:
                    errs.append(
                        f"{rel}:{n}: dynamic \\{kind} {raw_target} cannot be statically resolved: "
                        "use a literal path or declare explicit callers"
                    )
                    continue
                resolved = _resolve_sql_include(root, rel, kind, raw_target, is_top)
                if not os.path.isfile(os.path.join(root, resolved)):
                    errs.append(
                        f"{rel}:{n}: \\{kind} {raw_target} resolves to missing {resolved}: "
                        "fix the include path or restore the included SQL file"
                    )
                    continue
                edges.append(resolved)
        graph[rel] = edges
    # Cycle detection over the resolved include graph
    state = {}
    reported_cycles = set()

    def dfs(node, stack):
        state[node] = 1
        stack.append(node)
        for nxt in graph.get(node, ()):
            st = state.get(nxt, 0)
            if st == 1:
                idx = stack.index(nxt)
                cyc = tuple(stack[idx:] + [nxt])
                if cyc not in reported_cycles:
                    reported_cycles.add(cyc)
                    errs.append(f"{cyc[0]}: SQL include cycle detected ({' -> '.join(cyc)}): break the circular include")
            elif st == 0 and nxt in graph:
                dfs(nxt, stack)
        stack.pop()
        state[node] = 2

    for node in sorted(graph):
        if state.get(node, 0) == 0:
            dfs(node, [])
    return errs


def check_stale_selectors(root, tests):
    errs = []
    pins = os.path.join(root, 'scripts/ci/focus-pins.tsv')
    if os.path.isfile(pins):
        for n, cols in rows(pins):
            src = cols[0]
            if not os.path.exists(os.path.join(root, src)):
                errs.append(
                    f"scripts/ci/focus-pins.tsv:{n}: pinned source {src} does not exist: "
                    "update or remove the stale pin row"
                )
            if len(cols) >= 2:
                for t in cols[1].split():
                    if t not in tests:
                        errs.append(
                            f"scripts/ci/focus-pins.tsv:{n}: pinned test {t} has no test/sql/{t}.sql: "
                            "update the pin to the surviving test or delete it"
                        )
    for name in ('smoke', 'behavior'):
        rel = f'scripts/ci/{name}.txt'
        if os.path.isfile(os.path.join(root, rel)):
            errs += [f"{rel}:{n}: {name} test {cols[0].strip()} has no test/sql/{cols[0].strip()}.sql: update {rel} to the surviving test or delete the stale row"
                     for n, cols in rows(os.path.join(root, rel)) if cols[0].strip() not in tests]
    cassert = os.path.join(root, 'scripts/ci/regress-times-cassert.tsv')
    if os.path.isfile(cassert):
        seen = {}
        for n, cols in rows(cassert):
            t = cols[0]
            if t not in tests:
                errs.append(
                    f"scripts/ci/regress-times-cassert.tsv:{n}: {t} has no test/sql/{t}.sql: "
                    "delete the stale cassert timing row"
                )
            elif t in seen:
                errs.append(
                    f"scripts/ci/regress-times-cassert.tsv:{n}: {t} twice (first at line {seen[t]}): "
                    "keep one row per test"
                )
            seen[t] = n
    return errs


def check_delivery_label_paths(paths):
    errs = []
    for rel in sorted(paths):
        if not rel.startswith(('test/sql/', 'test/t/', 'test/isolation/specs/', 'test/unit/')):
            continue
        base = os.path.splitext(os.path.basename(rel))[0]
        m = DELIVERY_LABEL_RE.search(base)
        if m:
            tok = m.group(0).strip('_-')
            errs.append(
                f"{rel}: basename uses delivery label '{tok}': "
                "name new tests after the behavior they exercise, not a wave/ticket/rc label"
            )
    return errs


def check_delivery_labels(root, base_ref):
    if not base_ref:
        return []
    res = subprocess.run(
        ['git', '-C', root, 'diff', '--no-renames', '--diff-filter=A', '--name-only', base_ref, '--',
         'test/sql', 'test/t', 'test/isolation/specs', 'test/unit'],
        capture_output=True, text=True, check=False,
    )
    if res.returncode != 0:
        return [f"delivery-label check failed: git diff against {base_ref}: {res.stderr.strip()}"]
    added = [line.strip() for line in res.stdout.splitlines() if line.strip()]
    return check_delivery_label_paths(added)


def harness_files(root):
    out = [f for f in HARNESS_FILES if os.path.isfile(os.path.join(root, f))]
    for d in HARNESS_DIRS:
        for r, dirs, files in os.walk(os.path.join(root, d)):
            dirs[:] = [x for x in dirs if x != '__pycache__']
            out += [os.path.relpath(os.path.join(r, f), root) for f in files if f.endswith(SUFFIXES)]
    return sorted(out)


def findings(root, rel):
    out = []
    with open(os.path.join(root, rel), encoding='utf-8', errors='replace') as f:
        for n, line in enumerate(f, 1):
            out += [(n, why) for rx, why in RULES for _ in rx.finditer(line)]
    return out


def check_harnesses(root, strict):
    errs, notes = [], []
    pending = {} if strict else dict(PENDING)
    seen = set()
    for rel in harness_files(root):
        found = findings(root, rel)
        seen.add(rel)
        if rel in pending:
            ws, allowed = pending[rel]
            if not found:
                notes.append(f"{rel}: clean, {ws} has landed: delete it from PENDING in scripts/check/test-hygiene.py")
            elif len(found) > allowed:
                errs += [f"{rel}:{n}: {why} ({ws} has not landed, and this file may not get more than {allowed})" for n, why in found]
            continue
        errs += [f"{rel}:{n}: {why}" for n, why in found]
    for rel in pending:
        if rel not in seen:
            notes.append(f"{rel}: no such harness any more: delete it from PENDING in scripts/check/test-hygiene.py")
    return errs, notes


COPIED_LAUNCHER_NAME = re.compile(
    r'^\s*(?:function\s+)?(psql_fresh|psql_sess|psqlf|psql_hfsc|psql_q|psql_sjo|psql_srr|psql_n)\s*\(\)',
    re.M,
)
COPIED_LAUNCHER_BODY = re.compile(
    r'^\s*(?:function\s+)?(\w+)\s*\(\)\s*\{[^}]*\bpsql\b[^}]*-h\s*"?\$\(node_sock\b[^}]*-p\s*"?\$\(port\b[^}]*-d\s*"?\$\(node_db\b[^}]*\}',
    re.M | re.S,
)
EXISTING_COPIED_LAUNCHERS = {
    'test/t/col/f2/lookup_compaction_delta.sh': 1,
    'test/t/col/f2/scope_par_fused_barrier.sh': 1,
}


def check_copied_launchers(root):
    errs = []
    for rel, text in tap_scripts(root):
        found = []
        for m in COPIED_LAUNCHER_NAME.finditer(text):
            found.append((line_of(text, m), m.group(1)))
        for m in COPIED_LAUNCHER_BODY.finditer(text):
            body = m.group(0)
            if any(tok in body for tok in ('mkfifo', 'coproc', 'notice', 'min_parallel', '\\!', '\\\\!')):
                continue
            if '-v ON_ERROR_STOP=1' not in body or '$@' not in body:
                continue
            pos = (line_of(text, m), m.group(1))
            if pos not in found:
                found.append(pos)
        allowed = EXISTING_COPIED_LAUNCHERS.get(rel, 0)
        if len(found) > allowed:
            for ln, fn in found:
                errs.append(
                    f"{rel}:{ln}: copied raw psql launcher `{fn}`: reuse node_psql or sql from test/t/lib/common.bash"
                )
    return sorted(errs)


UNCONSUMED_WAIT = re.compile(r'^\s*wait_for\s+(?!\()')


def check_unconsumed_wait_lines(rel, lines, only_lines=None):
    errs = []
    for i, line in enumerate(lines, 1):
        if only_lines is not None and i not in only_lines:
            continue
        s = line.strip()
        if not s or s.startswith('#') or not UNCONSUMED_WAIT.match(line):
            continue
        if '||' in s or '&&' in s or s.endswith('}'):
            continue
        nxt = ''
        for j in range(i, len(lines)):
            t = lines[j].strip()
            if t and not t.startswith('#'):
                nxt = t
                break
        if nxt == '}':
            continue
        errs.append(
            f"{rel}:{i}: unconsumed setup wait `wait_for`: check its status (e.g. `wait_for ... || bail ...`, "
            "`check ... wait_for ...`, or `sess_wait` in test/t/lib/common.bash) so a missed rendezvous fails promptly"
        )
    return errs


def check_unconsumed_waits(root, base_ref=None):
    errs = []
    lib_dir = os.path.join(root, 'test/t/lib')
    if os.path.isdir(lib_dir):
        for fn in sorted(os.listdir(lib_dir)):
            if not fn.endswith('.bash'):
                continue
            rel = f'test/t/lib/{fn}'
            with open(os.path.join(root, rel), encoding='utf-8', errors='replace') as fh:
                errs += check_unconsumed_wait_lines(rel, fh.read().splitlines())
    if base_ref:
        res = subprocess.run(
            ['git', '-C', root, 'diff', '--unified=0', base_ref, '--', 'test/t'],
            capture_output=True, text=True, check=False,
        )
        if res.returncode == 0:
            cur_rel = None
            added_lines = collections.defaultdict(set)
            cur_line = 0
            for raw in res.stdout.splitlines():
                if raw.startswith('+++ b/'):
                    cur_rel = raw[6:]
                elif raw.startswith('@@ '):
                    m = re.search(r'\+(\d+)', raw)
                    cur_line = int(m.group(1)) if m else 0
                elif raw.startswith('+') and not raw.startswith('+++') and cur_rel:
                    added_lines[cur_rel].add(cur_line)
                    cur_line += 1
            for rel, lset in sorted(added_lines.items()):
                if not rel.endswith(('.sh', '.bash')) or rel.startswith('test/t/lib/'):
                    continue
                full = os.path.join(root, rel)
                if not os.path.isfile(full):
                    continue
                with open(full, encoding='utf-8', errors='replace') as fh:
                    errs += check_unconsumed_wait_lines(rel, fh.read().splitlines(), only_lines=lset)
    return sorted(errs)


def run(root, strict, base_ref=None):
    tests = sql_tests(root)
    errs = (
        check_regress_times(root, tests)
        + check_testing_regress(root, tests)
        + check_weights(root)
        + check_pooled_taps(root)
        + check_copied_launchers(root)
        + check_unconsumed_waits(root, base_ref=base_ref)
        + check_cached_compares(root)
        + check_constant_order(root)
        + check_explain_sift_guard(root)
        + check_plan_labels(root)
        + check_table_headers(root)
        + check_sql_depth(root, tests)
        + check_orphan_stems(root, tests)
        + check_sql_includes(root)
        + check_stale_selectors(root, tests)
        + check_delivery_labels(root, base_ref)
    )
    h_errs, notes = check_harnesses(root, strict)
    return errs + h_errs, notes


def report(root, strict, base_ref=None):
    errs, notes = run(root, strict, base_ref=base_ref)
    for e in errs:
        print(e)
    for n in notes:
        print('note: ' + n)
    left = collections.Counter(ws for rel, (ws, _) in PENDING.items() if os.path.isfile(os.path.join(root, rel)))
    pend = ', '.join(f'{ws} {n} file(s)' for ws, n in sorted(left.items())) or 'none'
    if errs:
        print(f"check-test-hygiene: {len(errs)} finding(s); fix the manifest or the harness, do not widen PENDING")
        return 1
    print(f"check-test-hygiene: ok (manifests clean; harnesses clean{'' if strict else ', pending: ' + pend})")
    return 0


# ---------- the selftest: a tree of its own for every rule ----------
def put(root, rel, text):
    p = os.path.join(root, rel)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, 'w', encoding='utf-8') as f:
        f.write(text)


def tree(root, **over):
    files = {'test/sql/a.sql': '', 'test/sql/b.sql': '', 'scripts/build/testing-regress.mk': 'TESTING_REGRESS =\n',
             'scripts/build/testing-regress/x.mk': 'TESTING_REGRESS += a\nTESTING_REGRESS += b%\n',
             'scripts/ci/regress-times.tsv': '# h\na\t1.0\nb\t2.0\n', 'scripts/ci/weights-quick.tsv': '# h\nj1\t1\t2\nj2\t3\t4\n', 'scripts/ci/scratch.tsv': 'j1\t5\n',
             'test/corpus/run.py': 'ok\n', 'scripts/run/plangate.sh': "ok 'Custom Scan (Sift (Aggregate|Ordered Scan)'\n"}
    files.update(over)
    for rel, text in files.items():
        put(root, rel, text)


def selftest():
    bad = 0
    global PENDING
    saved = PENDING
    cases = [
        ('a clean tree passes', {}, False, {}, []),
        ('a stale regress-times row', {'scripts/ci/regress-times.tsv': 'a\t1\ngone\t3\n'}, False, {}, ['regress-times.tsv:2: gone has no test/sql/gone.sql']),
        ('a regress-times row twice', {'scripts/ci/regress-times.tsv': 'a\t1\na\t2\n'}, False, {}, ['regress-times.tsv:2: a twice']),
        ('a stale TESTING_REGRESS name', {'scripts/build/testing-regress/x.mk': 'TESTING_REGRESS += a\nTESTING_REGRESS += gone\n'}, False, {}, ['scripts/build/testing-regress/x.mk:2: TESTING_REGRESS gone matches no test']),
        ('a TESTING_REGRESS pattern with no test', {'scripts/build/testing-regress.mk': 'TESTING_REGRESS =\nTESTING_REGRESS += zz%\n'}, False, {}, ['scripts/build/testing-regress.mk:2: TESTING_REGRESS zz% matches no test']),
        ('a duplicate weights key', {'scripts/ci/weights-quick.tsv': 'j1\t1\nj1\t2\n'}, False, {}, ['weights-quick.tsv:2: j1 twice']),
        ('a duplicate scratch key', {'scripts/ci/scratch.tsv': 'j1\t1\nj1\t2\n'}, False, {}, ['scratch.tsv:2: j1 twice']),
        ('a pooled test that pins a setting and creates a database',
         {'test/t/x.sh': '#!/bin/bash\n# tap: pooled\nnode_init r 3 "autovacuum = off\nsift.test_create_format1 = on"\nq "CREATE DATABASE d"\n'}, False, {},
         ['test/t/x.sh:3: a pooled node pins a sift. setting']),
        ('a pooled test that pins a setting in its own database is fine', {'test/t/x.sh': '#!/bin/bash\n# tap: pooled\nnode_init r 3 "sift.test_create_format1 = on"\n'}, False, {}, []),
        ('a server of its own may pin and create databases', {'test/t/x.sh': '#!/bin/bash\nnode_init r 3 "sift.test_create_format1 = on"\nq "CREATE DATABASE d"\n'}, False, {}, []),
        ('a pooled test that creates databases without a pin is fine',
         {'test/t/x.sh': '#!/bin/bash\n# tap: pooled\nnode_init r 3 "autovacuum = off"\nq "CREATE DATABASE d"\n'}, False, {}, []),
        ('a pooled test that connects to the socket of its node directory', {'test/t/x.sh': '#!/bin/bash\n# tap: pooled\npsql -h "$(dir rd)/sock" -p "$(port rd)"\n'}, False, {},
         ['test/t/x.sh:3: a pooled node has no socket in its directory']),
        ('a pooled test that connects through node_sock is fine', {'test/t/x.sh': '#!/bin/bash\n# tap: pooled\npsql -h "$(node_sock rd)" -p "$(port rd)"\n'}, False, {}, []),
        ('a server of its own may use the socket of its directory', {'test/t/x.sh': '#!/bin/bash\npsql -h "$(dir rd)/sock"\n'}, False, {}, []),
        ('a pooled test reads cluster-wide row-lock statistics',
         {'test/t/x.sh': '#!/bin/bash\n# tap: pooled\nq "SELECT chunks FROM sift._test_rowlock_stats()"\n'}, False, {},
         ['test/t/x.sh:3: row-lock counts are cluster-wide']),
        ('a pooled test changes server configuration',
         {'test/t/x.sh': '#!/bin/bash\n# tap: pooled\nq "ALTER SYSTEM SET sift.async_maintenance = off"\n'}, False, {},
         ['test/t/x.sh:3: ALTER SYSTEM changes the entire cluster']),
        ('a compare that calls a SQL function after set_config',
         {'test/t/x.sh': "#!/bin/bash\nq \"BEGIN\n PERFORM set_config('sift.enable_agg', 'off', true); n := answers(); END\"\n"}, False, {},
         ['test/t/x.sh:3: a SQL function called after set_config runs the plan it cached']),
        ('a compare that EXECUTEs the query text after set_config is fine',
         {'test/t/x.sh': "#!/bin/bash\nq \"BEGIN\n PERFORM set_config('sift.enable_agg', 'off', true); EXECUTE q INTO n; END\"\n"}, False, {}, []),
        ('a sort by a constant', {'test/sql/a.sql': 'SELECT r::regclass FROM t ORDER BY 1::text;\n'}, False, {}, ['test/sql/a.sql:1: ORDER BY a cast number']),
        ('a sort by a column is fine', {'test/sql/a.sql': 'SELECT r::regclass FROM t ORDER BY 1, r::text COLLATE "C";\n'}, False, {}, []),
        ('unguarded EXPLAIN (SIFT) in a SQL test', {'test/sql/a.sql': "EXECUTE 'EXPLAIN (ANALYZE, SIFT) SELECT 1';\n"}, False, {},
         ['test/sql/a.sql:1: EXPLAIN (SIFT) is PostgreSQL 18+ only: guard it with current_setting']),
        ('EXPLAIN (SIFT) guarded by server_version_num is fine',
         {'test/sql/a.sql': "IF current_setting('server_version_num')::int >= 180000 THEN\n  EXECUTE 'EXPLAIN (SIFT, COSTS OFF) SELECT 1';\nEND IF;\n"}, False, {}, []),
        ('EXPLAIN (SIFT) in a comment is fine', {'test/sql/a.sql': '-- EXPLAIN (SIFT) needs PG18\nSELECT 1;\n'}, False, {}, []),
        ('EXPLAIN (SIFT) with an alternate expected file is fine',
         {'test/sql/a.sql': 'EXPLAIN (SIFT, COSTS OFF) SELECT 1;\n', 'test/expected/a.out': '', 'test/expected/a_1.out': ''}, False, {}, []),
        ('a SubPlan number in a plain EXPLAIN', {'test/expected/a.out': 'EXPLAIN (COSTS OFF) SELECT 1;\n QUERY PLAN\n Result\n   SubPlan 1\n(2 rows)\n'}, False, {},
         ['test/expected/a.out:4: a plain EXPLAIN shows SubPlan 1']),
        ('an InitPlan number in a plain EXPLAIN', {'test/expected/a.out': 'EXPLAIN SELECT 1;\n Result\n   InitPlan 2\n(2 rows)\n'}, False, {},
         ['test/expected/a.out:3: a plain EXPLAIN shows InitPlan 2']),
        ('a lowercase explain', {'test/expected/a.out': 'explain (costs off) select 1;\n Result\n   SubPlan 1\n(2 rows)\n'}, False, {},
         ['test/expected/a.out:3: a plain EXPLAIN shows SubPlan 1']),
        ('an isolation step that explains', {'test/isolation/specs/a.spec': '', 'test/isolation/expected/a.out': 'step s1: EXPLAIN (COSTS OFF) SELECT 1;\nQUERY PLAN\nResult\n  SubPlan 1\n'}, False, {},
         ['test/isolation/expected/a.out:4: a plain EXPLAIN shows SubPlan 1']),
        ('an EXPLAIN that fails ends the plan', {'test/expected/a.out': 'EXPLAIN SELECT x;\nERROR:  column "x" does not exist\nSELECT 1;\n SubPlan 1\n'}, False, {}, []),
        ('a normalized plan is fine', {'test/expected/a.out': "SELECT regexp_replace(l, 'SubPlan ([a-z]+_)?\\d+', 'SubPlan', 'g') FROM p();\n SubPlan\n(1 row)\n"}, False, {}, []),
        ('a plan with an alternate is fine', {'test/expected/a.out': 'EXPLAIN SELECT 1;\n   SubPlan 1\n(1 row)\n', 'test/expected/a_1.out': 'EXPLAIN SELECT 1;\n   SubPlan any_1\n(1 row)\n'}, False, {}, []),
        ('a header that lost its trailing spaces', {'test/expected/a.out': 'SELECT 1 AS m, 2 AS long_name;\n m | long_name\n---+-----------\n 1 |         2\n'}, False, {},
         ['test/expected/a.out:2: the header is 14 columns wide and the rule under it 15']),
        ('a wide or combining header is measured in columns', {'test/expected/a.out': ' \u540d\u524d \n------\n x\n e\u0301 \n---\n'}, False, {}, []),
        ('a padded header is fine', {'test/expected/a.out': ' m |   x   \n---+-------\n 1 | value\n-- a comment\n--\n'}, False, {}, []),
        ('a test named NAME_N is no alternate', {'test/sql/a_2.sql': '', 'test/expected/a.out': '', 'test/expected/a_2.out': 'EXPLAIN SELECT 1;\n   SubPlan 1\n(1 row)\n'}, False, {},
         ['test/expected/a_2.out:2: a plain EXPLAIN shows SubPlan 1']),
        ('an exact spaced aggregate in a text plan', {'test/plan/run.sql': "p LIKE '%Custom Scan (Sift Aggregate)%'\n"}, False, {},
         ['test/plan/run.sql:1: an exact Sift Aggregate plan node']),
        ('an exact spaced aggregate in serialized JSON', {'test/plan/run.sql': "j::text LIKE '%\"Sift Aggregate\"%'\n"}, False, {},
         ['test/plan/run.sql:1: an exact Sift Aggregate plan node']),
        ('a spaced provider as an individual JSON value', {'test/plan/run.sql': """jsonb_path_exists(j, '$.p ? (@."Custom Plan Provider" == "Sift Aggregate")')\n"""}, False, {}, []),
        ('a retired call in a fuzzer', {'test/fuzz/x.py': "q('SELECT sift.col_merge(i)')\n"}, False, {}, ['test/fuzz/x.py:1: a retired SQL name']),
        ('the family is fine', {'test/col/run.sql': "p ~ 'Sift (Aggregate|Ordered Scan|Top-N)'\n"}, False, {}, []),
        ('the public API is fine', {'test/fuzz/x.py': "q('SELECT sift.merge(i), sift.maintain(t), sift.explain_why(q)')\n"}, False, {}, []),
        ('a pending file keeps its findings', {'test/col/run.sql': "'Custom Scan (Sift Aggregate)'\n"}, False, {'test/col/run.sql': ('WS-84-2', 1)}, []),
        ('a pending file may not get another finding', {'test/col/run.sql': "'Custom Scan (Sift Aggregate)'\n'Custom Scan (Sift Aggregate)'\n"}, False, {'test/col/run.sql': ('WS-84-2', 1)},
         ['test/col/run.sql:1: an exact Sift Aggregate plan node', 'test/col/run.sql:2: an exact Sift Aggregate plan node']),
        ('strict reports a pending file', {'test/col/run.sql': "'Custom Scan (Sift Aggregate)'\n"}, True, {'test/col/run.sql': ('WS-84-2', 1)}, ['test/col/run.sql:1: an exact Sift Aggregate plan node']),
        ('a pending file that is clean is noted', {'test/col/run.sql': 'ok\n'}, False, {'test/col/run.sql': ('WS-84-2', 1)}, ['NOTE test/col/run.sql: clean']),
        ('a pending file that is gone is noted', {}, False, {'test/col/gone.sql': ('WS-84-2', 1)}, ['NOTE test/col/gone.sql: no such harness']),
        ('excessive SQL discovery depth fails', {'test/sql/a/b/c/d/deep.sql': ''}, False, {}, ['test/sql/a/b/c/d/deep.sql: directory depth 4 exceeds Makefile discovery limit']),
        ('SQL discovery depth 3 is fine', {'test/sql/a/b/c/ok.sql': ''}, False, {}, []),
        ('orphan expected output fails', {'test/expected/ghost.out': ''}, False, {}, ['test/expected/ghost.out: orphan expected output']),
        ('valid alternate expected output is fine', {'test/expected/a.out': '', 'test/expected/a_1.out': ''}, False, {}, []),
        ('orphan alternate without base fails', {'test/expected/ghost_1.out': ''}, False, {}, ['test/expected/ghost_1.out: orphan expected output']),
        ('orphan focus file fails', {'scripts/focus/ghost.tsv': 'x\n'}, False, {}, ['scripts/focus/ghost.tsv: orphan focus row']),
        ('broken nested include fails', {'test/sql/a.sql': '\\ir test/common/sql/h.sql\n', 'test/common/sql/h.sql': '\\ir missing.sql\n'}, False, {}, ['test/common/sql/h.sql:1: \\ir missing.sql resolves to missing']),
        ('valid nested include is fine', {'test/sql/a.sql': '\\ir test/common/sql/h.sql\n', 'test/common/sql/h.sql': '\\ir sub.sql\n', 'test/common/sql/sub.sql': 'SELECT 1;\n'}, False, {}, []),
        ('include cycle fails', {'test/sql/a.sql': '\\ir test/common/sql/c1.sql\n', 'test/common/sql/c1.sql': '\\ir c2.sql\n', 'test/common/sql/c2.sql': '\\ir c1.sql\n'}, False, {}, ['SQL include cycle detected']),
        ('obsolete focus pin test fails', {'src/x.c': '', 'scripts/ci/focus-pins.tsv': 'src/x.c\ta gone\n'}, False, {}, ['scripts/ci/focus-pins.tsv:1: pinned test gone has no test/sql/gone.sql']),
        ('obsolete focus pin source fails', {'scripts/ci/focus-pins.tsv': 'src/missing.c\ta\n'}, False, {}, ['scripts/ci/focus-pins.tsv:1: pinned source src/missing.c does not exist']),
        ('stale smoke entry fails', {'scripts/ci/smoke.txt': 'a\ngone\n'}, False, {}, ['scripts/ci/smoke.txt:2: smoke test gone has no test/sql/gone.sql']),
        ('stale behavior entry fails', {'scripts/ci/behavior.txt': 'a\ngone\n'}, False, {}, ['scripts/ci/behavior.txt:2: behavior test gone has no test/sql/gone.sql']),
        ('stale cassert timing row fails', {'scripts/ci/regress-times-cassert.tsv': 'a\t1.0\ngone\t2.0\n'}, False, {}, ['scripts/ci/regress-times-cassert.tsv:2: gone has no test/sql/gone.sql']),
        ('copied psql_fresh launcher fails',
         {'test/t/x.sh': '#!/bin/bash\npsql_fresh() { psql -X -At -q -v ON_ERROR_STOP=1 -h "$(node_sock p)" -p "$(port p)" -U postgres -d "$(node_db p)" "$@"; }\n'},
         False, {}, ['test/t/x.sh:2: copied raw psql launcher `psql_fresh`: reuse node_psql']),
        ('custom database psql helper is fine',
         {'test/t/x.sh': '#!/bin/bash\ndbsql() { local db=$1; shift; psql -X -At -q -v ON_ERROR_STOP=1 -h "$(node_sock p)" -p "$(port p)" -U postgres -d "$db" "$@"; }\n'},
         False, {}, []),
        ('unconsumed wait_for in test/t/lib fails',
         {'test/t/lib/x.bash': 'f() {\n\twait_for "true" 10\n\techo next\n}\n'},
         False, {}, ['test/t/lib/x.bash:2: unconsumed setup wait `wait_for`']),
        ('consumed and function-final wait_for in test/t/lib is fine',
         {'test/t/lib/x.bash': 'f() {\n\twait_for "true" 10 || bail "x"\n\twait_for "true" 10\n}\n'},
         False, {}, []),
    ]
    for name, over, strict, pend, want in cases:
        with tempfile.TemporaryDirectory(dir='/dev/shm' if os.path.isdir('/dev/shm') else None) as d:
            tree(d, **over)
            PENDING = pend
            errs, notes = run(d, strict)
            got = errs + ['NOTE ' + n for n in notes]
            ok = len(got) == len(want) and all(w in g for w, g in zip(want, got))
            if not ok:
                bad = 1
                print(f"FAIL: {name}: want {want}, got {got}")
    PENDING = saved
    # diff-scoped unconsumed wait_for helper check
    uw_bad = check_unconsumed_wait_lines('test/t/x.sh', ['#!/bin/bash', 'wait_for "ready" 30', 'sql n "SELECT 1"'], only_lines={2})
    if len(uw_bad) != 1 or 'unconsumed setup wait' not in uw_bad[0]:
        bad = 1
        print(f"FAIL: unconsumed wait_for line check: got {uw_bad}")
    uw_ok = check_unconsumed_wait_lines('test/t/x.sh', ['#!/bin/bash', 'wait_for "ready" 30 || bail "x"', 'check "ok" wait_for "ready" 30'], only_lines={2, 3})
    if uw_ok:
        bad = 1
        print(f"FAIL: consumed wait_for line check: got {uw_ok}")
    # delivery-label basename checks (new tests only, preserving format/boundary tokens)
    dl_bad = check_delivery_label_paths(['test/sql/agg/w10_bad_name.sql', 'test/sql/agg/rc13_foo.sql', 'test/sql/agg/ticket_42_bar.sql'])
    if len(dl_bad) != 3:
        bad = 1
        print(f"FAIL: delivery-label negative cases: want 3, got {dl_bad}")
    dl_ok = check_delivery_label_paths(['test/sql/agg/shape_widths_f1.sql', 'test/sql/col/f2/f24_wire_contract.sql', 'test/sql/agg/group/rows_257_sets.sql'])
    if dl_ok:
        bad = 1
        print(f"FAIL: delivery-label positive cases: want [], got {dl_ok}")
    # the tree this runs in: every PENDING row names a harness that exists and still has a finding of the count it names or fewer
    root = os.path.dirname(os.path.dirname(HERE))
    if os.path.isdir(os.path.join(root, 'test/sql')):
        for rel, (ws, n) in PENDING.items():
            if os.path.isfile(os.path.join(root, rel)) and len(findings(root, rel)) > n:
                bad = 1
                print(f"FAIL: PENDING {rel} allows {n} finding(s) of {ws} and the file has {len(findings(root, rel))}")
    if not bad:
        print(f"check-test-hygiene: selftest ok ({len(cases)} cases)")
    return bad


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--strict-harnesses', action='store_true', help='every finding of a harness is an error, PENDING or not')
    ap.add_argument('--root', default=os.path.dirname(os.path.dirname(HERE)))
    ap.add_argument('--base', default=None, help='git base ref for diff-aware checks (e.g. newly added delivery-label basenames)')
    ap.add_argument('--selftest', action='store_true')
    a = ap.parse_args()
    if a.selftest:
        return selftest()
    return report(a.root, a.strict_harnesses or not PENDING, base_ref=a.base)


if __name__ == '__main__':
    sys.exit(main())
