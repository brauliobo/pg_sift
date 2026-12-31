#!/usr/bin/env bash
# Governance check for the fixed limits registry (src/core/limits.h):
#   - Every *_MAX_*, *_LIMIT*, *_ENTRIES, *_SLOTS, *_QUEUE or *_WORKERS macro in src/ is registered in SIFT_LIMITS or justified in scripts/gen/limits.allow.
#   - Every registered row in SIFT_LIMITS is well-formed, matches its #define (or file for literal "-" rows), and has a live caller in src/ (zero dead entries).
#   - Every hooked=1 row has at least one sift_limit(id, ...) / sift_limit_or(id, ...) caller (and vice versa), with matching macro name.
#   - Every registered limit has a test reference in test/ or an explicit justified exemption in scripts/check/limits-test.allow (with no stale exemptions).
#
#   scripts/check-limits.sh            run all checks against the repository
#   scripts/check-limits.sh --owners     list unresolved resource owners by source, call kinds and functions
#   scripts/check-limits.sh --report     print per-phase and per-area coverage report
#   scripts/check-limits.sh --selftest   run self-tests on synthetic trees
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
exec python3 -I - "$ROOT" "${1:-}" <<'PY'
import os
import re
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
os.chdir(sys.argv[1])
sys.path.insert(0, 'scripts/gen')
from limits_layout import CONST, OFFSETOF, SIZEOF
from bounds import registry, render, selftest as bounds_selftest
sys.path.insert(0, 'scripts/check')
import phase_coverage

MODE = sys.argv[2] if len(sys.argv) > 2 else ''
if MODE not in ('', '--selftest', '--owners', '--report'):
    print('usage: check-limits.sh [--selftest|--owners|--report]', file=sys.stderr)
    sys.exit(2)


def read(path):
    with open(path, encoding='utf-8', errors='replace') as f:
        return f.read()


_C_COMMENT_RE = re.compile(r'/\*.*?\*/|//[^\n]*', re.S)
_C_STR_COMMENT_RE = re.compile(
    r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'|(/\*.*?\*/|//[^\n]*)', re.S)
_PY_STR_COMMENT_RE = re.compile(
    r'\'\'\'(?:\\.|(?!\'\'\').)*\'\'\'|"""(?:\\.|(?!""").)*"""'
    r'|"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'|(#[^\n]*)', re.S)
_SH_STR_COMMENT_RE = re.compile(
    r'"(?:\\.|[^"\\])*"|\'[^\']*\'|(?<![^\s;&|({])(#[^\n]*)', re.S)
_SQL_SKIP_RE = re.compile(r'([\'"]|\$(?:[A-Za-z_]\w*)?\$|--|/\*)')
_BLANK_RE = re.compile(r'[^\n]')


def _blank_comment(s):
    return _BLANK_RE.sub(' ', s) if '\n' in s else ' ' * len(s)


def strip_comments(text):
    if '/*' not in text and '//' not in text:
        return text
    return _C_COMMENT_RE.sub(lambda m: _blank_comment(m.group(0)), text)


def strip_test_comments(text, path):
    if path.endswith(('.c', '.h')):
        if '/*' not in text and '//' not in text:
            return text
        return _C_STR_COMMENT_RE.sub(
            lambda m: _blank_comment(m.group(1)) if m.group(1) else m.group(0), text)
    if path.endswith('.sql'):
        if '--' not in text and '/*' not in text:
            return text
        out, i, n = [], 0, len(text)
        while i < n:
            m = _SQL_SKIP_RE.search(text, i)
            if not m:
                out.append(text[i:])
                break
            s = m.start()
            if s > i:
                out.append(text[i:s])
            tok = m.group(1)
            if tok == "'":
                esc = s > 0 and text[s - 1] in ('e', 'E') and (s < 2 or not (text[s - 2].isalnum() or text[s - 2] == '_'))
                j = s + 1
                while j < n:
                    if esc and text[j] == '\\' and j + 1 < n:
                        j += 2
                    elif text[j] == "'":
                        if j + 1 < n and text[j + 1] == "'":
                            j += 2
                        else:
                            j += 1
                            break
                    else:
                        j += 1
                out.append(text[s:j])
                i = j
            elif tok == '"':
                j = s + 1
                while j < n:
                    if text[j] == '"':
                        if j + 1 < n and text[j + 1] == '"':
                            j += 2
                        else:
                            j += 1
                            break
                    else:
                        j += 1
                out.append(text[s:j])
                i = j
            elif tok[0] == '$':
                j = text.find(tok, s + len(tok))
                j = n if j < 0 else j + len(tok)
                out.append(text[s:j])
                i = j
            elif tok == '--':
                j = text.find('\n', s)
                j = n if j < 0 else j
                out.append(' ' * (j - s))
                i = j
            else:  # '/*'
                depth, j = 1, s + 2
                while depth and j < n:
                    if text.startswith('/*', j):
                        depth += 1
                        j += 2
                    elif text.startswith('*/', j):
                        depth -= 1
                        j += 2
                    else:
                        j += 1
                out.append(_blank_comment(text[s:j]))
                i = j
        return ''.join(out)
    if path.endswith('.py'):
        if '#' not in text:
            return text
        return _PY_STR_COMMENT_RE.sub(
            lambda m: ' ' * len(m.group(1)) if m.group(1) else m.group(0), text)
    if path.endswith('.sh'):
        if '#' not in text:
            return text
        return _SH_STR_COMMENT_RE.sub(
            lambda m: ' ' * len(m.group(1)) if m.group(1) else m.group(0), text)
    if path.endswith('.pl'):
        if '#' not in text:
            return text
        return _SH_STR_COMMENT_RE.sub(
            lambda m: ' ' * len(m.group(1)) if m.group(1) else m.group(0), text)
    return text


def split_args(s):
    out, cur, depth, q, i, n = [], [], 0, False, 0, len(s)
    while i < n:
        c = s[i]
        if q:
            cur.append(c)
            if c == '\\' and i + 1 < n:
                i += 1
                cur.append(s[i])
            elif c == '"':
                q = False
        elif c == '"':
            q = True
            cur.append(c)
        elif c in '([':
            depth += 1
            cur.append(c)
        elif c in ')]':
            depth -= 1
            cur.append(c)
        elif c == ',' and depth == 0:
            out.append(''.join(cur).strip())
            cur = []
        else:
            cur.append(c)
        i += 1
    if cur or out:
        out.append(''.join(cur).strip())
    return out


LIMIT_NAME = re.compile(r'_MAX_|_LIMIT|_ENTRIES$|_SLOTS$|_QUEUE$|_WORKERS$')


def ev(expr, rel, defs, depth=0):
    if depth > 12:
        raise ValueError('macro nesting too deep')
    e = re.sub(r'\b\d[\d_]*\d\b', lambda m: m.group(0).replace('_', ''), expr)
    e = re.sub(r'\bUINT64CONST\s*\(', '(', e)
    e = re.sub(r'\boffsetof\(\s*(\w+)\s*,\s*([\w.]+)\s*\)', lambda m: str(OFFSETOF[m[1], m[2]]), e)
    e = re.sub(r'\bsizeof\s*\(\s*(%s)\s*\)' % '|'.join(SIZEOF), lambda m: str(SIZEOF[m.group(1)]), e)
    e = re.sub(r'\bMAXALIGN\(([^()]*)\)', r'((\1 + 7) & ~7)', e)
    e = re.sub(r'\(\s*(?:Size|uint32|uint64|int64|int|unsigned|long|double)\s*\)', '', e)
    e = re.sub(r'\bi32::MAX\b', str(0x7FFFFFFF), e)
    e = re.sub(r'\bas\s+(?:usize|u64|u32|i64|i32)\b', '', e)
    e = re.sub(r'\b(0[xX][0-9a-fA-F]+|\d+)[uUlL]+\b', r'\1', e)
    e = re.sub(r'\bM(in|ax)\(', lambda m: 'm' + m.group(1) + '(', e)
    e = e.replace('/', '//')

    def sub(m):
        name = m.group(0)
        if name in ('min', 'max'):
            return name
        if name in CONST:
            return str(CONST[name])
        cands = [d for d in defs.get(name, []) if not d[3]]
        same = [d for d in cands if d[0] == rel]
        pick = same or cands
        if not pick or len({d[2] for d in pick}) != 1:
            raise ValueError('cannot evaluate %s' % name)
        return '(' + str(ev(pick[0][2], pick[0][0], defs, depth + 1)) + ')'

    e = re.sub(r'\b[A-Za-z_]\w*\b', sub, e)
    return int(eval(e, {'__builtins__': {}}, {'min': min, 'max': max}))


def parse_limits_h(limits_h_path):
    hdr = strip_comments(read(limits_h_path))
    if '#define SIFT_LIMITS(X)' not in hdr:
        return [], ['core/limits.h: missing SIFT_LIMITS(X)']
    block = hdr[hdr.index('#define SIFT_LIMITS(X)'):]
    end_idx = block.find('\n\n')
    if end_idx >= 0:
        block = block[:end_idx]
    block = block.replace('\\\n', ' ')[len('#define SIFT_LIMITS(X)'):]
    rows, errs = [], []
    pos = 0
    while True:
        k = block.find('X(', pos)
        if k < 0:
            break
        j, depth = k + 2, 1
        while depth and j < len(block):
            c = block[j]
            if c == '"':
                j += 1
                while j < len(block) and block[j] != '"':
                    j += 2 if block[j] == '\\' else 1
            elif c == '(':
                depth += 1
            elif c == ')':
                depth -= 1
            j += 1
        a = split_args(block[k + 2:j - 1])
        if len(a) != 9:
            errs.append('limits.h: a row has %d columns, not 9: %s' % (len(a), a[0] if a else '?'))
        else:
            def unq(s):
                return s[1:-1].replace('\\"', '"') if len(s) >= 2 and s[0] == '"' else s
            if a[8] not in ('0', '1'):
                errs.append('limits.h: %s: hooked must be 0 or 1, got %s' % (a[0], a[8]))
            else:
                rows.append(dict(id=a[0], macro=unq(a[1]), file=unq(a[2]), value=a[3],
                                 unit=unq(a[4]), what=unq(a[5]), beh=unq(a[6]),
                                 setting=unq(a[7]), hooked=int(a[8])))
        pos = j
    return rows, errs


def list_src_files(root):
    src = os.path.join(root, 'src')
    inc = os.path.join(root, 'include')
    pg_inc = os.path.join(root, 'postgres', 'include')
    res = []
    for base_d, rel_base in ((src, src), (inc, inc), (pg_inc, pg_inc), (os.path.join(root, 'postgres'), root)):
        if not os.path.isdir(base_d):
            continue
        for dp, _, fns in os.walk(base_d):
            if base_d == os.path.join(root, 'postgres') and (dp == pg_inc or dp.startswith(pg_inc + os.sep)):
                continue
            for fn in sorted(fns):
                if fn.endswith(('.c', '.h')):
                    res.append(os.path.relpath(os.path.join(dp, fn), rel_base))
    return sorted(set(res))


def list_test_files(root):
    test_dir = os.path.join(root, 'test')
    if not os.path.isdir(test_dir):
        return []
    if os.path.exists(os.path.join(root, '.git')):
        out = subprocess.check_output(['git', '-C', root, 'ls-files', 'test/'], text=True)
        files = {os.path.join(root, f) for f in out.splitlines() if f}
        for sub in ('sql', 'unit', 't'):
            sub_dir = os.path.join(test_dir, sub)
            if os.path.isdir(sub_dir):
                for dp, dirnames, fns in os.walk(sub_dir):
                    dirnames[:] = [d for d in dirnames if d not in ('expected', 'results', '.git')]
                    for fn in fns:
                        files.add(os.path.join(dp, fn))
        return sorted(p for p in files
                      if p.endswith(('.sql', '.c', '.h', '.sh', '.pl', '.py'))
                      and '/expected/' not in p and '/results/' not in p and '/fixtures/' not in p)
    res = []
    for dp, dirnames, fns in os.walk(test_dir):
        dirnames[:] = [d for d in dirnames if d not in ('expected', 'results', 'fixtures', '.git')]
        for fn in sorted(fns):
            if fn.endswith(('.sql', '.c', '.h', '.sh', '.pl', '.py')):
                res.append(os.path.join(dp, fn))
    return res


def check_repo(root, check_tests=True):
    src = os.path.join(root, 'src')
    inc = os.path.join(root, 'include')
    pg_inc = os.path.join(root, 'postgres', 'include')
    errors = []
    limits_h = os.path.join(inc, 'core', 'limits.h') if os.path.exists(os.path.join(inc, 'core', 'limits.h')) else os.path.join(src, 'core', 'limits.h')
    if not os.path.exists(limits_h):
        return ['missing include/core/limits.h']

    rows, parse_errs = parse_limits_h(limits_h)
    errors.extend(parse_errs)
    src_files = list_src_files(root)

    defs = {}
    sites = []
    all_src_words = {}  # file_rel -> set of words outside #define NAME lines and limits.{h,c}
    src_texts = {}
    for rel in src_files:
        if rel.startswith('postgres/'):
            path = os.path.join(root, rel)
        elif os.path.exists(os.path.join(inc, rel)):
            path = os.path.join(inc, rel)
        elif os.path.exists(os.path.join(pg_inc, rel)):
            path = os.path.join(pg_inc, rel)
        else:
            path = os.path.join(src, rel)
        raw = read(path)
        text = strip_comments(raw)
        src_texts[rel] = text
        lines = text.split('\n')
        i = 0
        non_def_lines = []
        while i < len(lines):
            start = i
            line = lines[i]
            while line.rstrip().endswith('\\') and i + 1 < len(lines):
                i += 1
                line = line.rstrip()[:-1] + ' ' + lines[i]
            i += 1
            m = re.match(r'\s*#\s*define\s+(\w+)(\()?\s*(.*)$', line)
            if m:
                defs.setdefault(m.group(1), []).append((rel, start + 1, m.group(3).strip(), bool(m.group(2))))
                non_def_lines.append(m.group(3).strip())
            else:
                non_def_lines.append(line)
        if rel not in ('core/limits.h', 'core/limits.c'):
            for tok in re.findall(r'\b[A-Za-z_]\w*\b', '\n'.join(non_def_lines)):
                all_src_words.setdefault(tok, set()).add(rel)
            for m in re.finditer(r'\bsift_limit(?:_or)?\(\s*(\w+)\s*,\s*([^;]*?)\)', text):
                sites.append((rel, text.count('\n', 0, m.start()) + 1, m.group(1), m.group(2).strip(),
                              m.group(0).startswith('sift_limit_or')))

    rust_dir = os.path.join(root, 'rust')
    rust_defs = {}
    if os.path.isdir(rust_dir):
        for dp, _, fns in os.walk(rust_dir):
            for fn in sorted(fns):
                if not fn.endswith('.rs'):
                    continue
                p = os.path.join(dp, fn)
                rel = os.path.relpath(p, root)
                text = strip_comments(read(p))
                for m in re.finditer(r'^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?const[ \t]+([A-Z][A-Z0-9_]*)[ \t]*:[^=]+=[ \t]*([^;]+);', text, re.M):
                    rust_defs.setdefault(m.group(1), []).append((rel, text.count('\n', 0, m.start()) + 1, m.group(2).strip(), False))
                for tok in re.findall(r'\b[A-Za-z_]\w*\b', text):
                    all_src_words.setdefault(tok, set()).add(rel)
                for m in re.finditer(r'\b(?:host_limit|opt_limit|f1_limit|f1_limit_get|sift_host_limit_get|sift_r3_f1_limit_get|limit_get|limit_of|test_limit)\(\s*(?:c"(\w+)"|b"(\w+)\\0")', text):
                    rid = m.group(1) or m.group(2)
                    sites.append((rel, text.count('\n', 0, m.start()) + 1, rid, '', True))

    ids = [r['id'] for r in rows]
    for r in rows:
        if ids.count(r['id']) > 1:
            errors.append('limits.h: id %s is duplicated' % r['id'])
        pool = rust_defs if r['file'].startswith('rust/') else defs
        try:
            r['v'] = ev(r['value'], r['file'], pool)
        except Exception as ex:
            errors.append('limits.h: %s: %s' % (r['id'], ex))
            r['v'] = 0
        if r['file'].startswith(('rust/', 'postgres/', 'include/')):
            target_path = os.path.join(root, r['file'])
        elif os.path.exists(os.path.join(inc, r['file'])):
            target_path = os.path.join(inc, r['file'])
        elif os.path.exists(os.path.join(pg_inc, r['file'])):
            target_path = os.path.join(pg_inc, r['file'])
        else:
            target_path = os.path.join(src, r['file'])
        if not os.path.exists(target_path):
            errors.append('limits.h: %s: %s does not exist' % (r['id'], r['file']))
        elif r['macro'] != '-':
            d = [d for d in pool.get(r['macro'], []) if d[0] == r['file'] and not d[3]]
            if not d:
                errors.append('limits.h: %s: %s is not defined in %s' % (r['id'], r['macro'], r['file'] if r['file'].startswith(('rust/', 'postgres/')) else 'src/' + r['file']))
            else:
                try:
                    if ev(d[0][2], r['file'], pool) != r['v']:
                        errors.append('limits.h: %s: value %s differs from #define %s %s in %s' % (
                            r['id'], r['value'], r['macro'], d[0][2], r['file']))
                except Exception as ex:
                    errors.append('limits.h: %s: %s' % (r['id'], ex))

    # Every limit macro matching LIMIT_NAME in src/ is registered or in limits.allow
    registered = {r['macro'] for r in rows if r['macro'] != '-'}
    allow_path = os.path.join(root, 'scripts', 'gen', 'limits.allow')
    allow = {}
    if os.path.exists(allow_path):
        for n, line in enumerate(read(allow_path).split('\n'), 1):
            if not line.strip() or line.startswith('#'):
                continue
            name, _, why = line.partition('\t')
            if not why.strip():
                errors.append('limits.allow:%d: %s has no reason' % (n, name))
            if name in registered:
                errors.append('limits.allow:%d: %s is already registered in limits.h' % (n, name))
            if not [d for d in defs.get(name, []) if not d[3] and not d[0].startswith('rust/')]:
                errors.append('limits.allow:%d: %s is not defined in src/' % (n, name))
            allow[name] = why
    for name, ds in sorted(defs.items()):
        c_ds = [d for d in ds if not d[3] and not d[0].startswith('rust/')]
        if LIMIT_NAME.search(name) and not name.endswith('_H') and name not in registered and name not in allow and c_ds:
            d = c_ds[0]
            errors.append('src/%s:%d: %s is not in limits.h or scripts/gen/limits.allow' % (d[0], d[1], name))

    # Hook sites vs hooked=1 & live caller check
    by_id = {r['id']: r for r in rows}
    seen_sites = set()
    for rel, line, rid, mac, is_or in sites:
        r = by_id.get(rid)
        if r is None:
            errors.append('src/%s:%d: sift_limit(%s, ...) is not in limits.h' % (rel, line, rid))
            continue
        seen_sites.add(rid)
        if not is_or and r['macro'] != '-' and mac != r['macro']:
            errors.append('src/%s:%d: sift_limit(%s, %s): registry names %s' % (rel, line, rid, mac, r['macro']))

    for r in rows:
        if r['hooked'] and r['id'] not in seen_sites:
            errors.append('limits.h: %s is hooked=1 but has no sift_limit() caller' % r['id'])
        if not r['hooked'] and r['id'] in seen_sites:
            errors.append('limits.h: %s has a sift_limit() caller but hooked=0' % r['id'])
        if r['macro'] != '-' and not all_src_words.get(r['macro']) and not (r['hooked'] and r['id'] in seen_sites):
            errors.append('limits.h: %s (%s): macro has no live caller in src/ (dead entry)' % (r['id'], r['macro']))

    # Test reference or justified exemption in scripts/check/limits-test.allow
    if root == sys.argv[1]:
        try:
            schema, outputs = render(registry(by_id, src_texts), by_id)
            fixture = lambda path: strip_test_comments(read(path), path)
            errors.extend(phase_coverage.check(schema, outputs, src_texts, MODE == '--owners', fixture, report=MODE == '--report'))
            for path, content in outputs.items():
                if not os.path.exists(path) or read(path) != content:
                    errors.append(path + ': regenerate phase declarations with scripts/gen/limits.sh')
        except ValueError as e:
            errors.append(str(e))

    if check_tests:
        test_words = set()
        for tf in list_test_files(root):
            test_words.update(re.findall(r'\b[A-Za-z_]\w*\b', strip_test_comments(read(tf), tf)))
        exempt_path = os.path.join(root, 'scripts', 'check', 'limits-test.allow')
        exempt = {}
        if os.path.exists(exempt_path):
            for n, line in enumerate(read(exempt_path).split('\n'), 1):
                if not line.strip() or line.startswith('#'):
                    continue
                lid, _, why = line.partition('\t')
                if not why.strip():
                    errors.append('limits-test.allow:%d: %s has no reason (ID<tab>reason)' % (n, lid))
                if lid not in by_id:
                    errors.append('limits-test.allow:%d: unknown limit id %s (stale exemption)' % (n, lid))
                if lid in exempt:
                    errors.append('limits-test.allow:%d: duplicate entry %s' % (n, lid))
                exempt[lid] = n

        for r in rows:
            has_test = (r['id'] in test_words) or (r['macro'] != '-' and r['macro'] in test_words)
            if has_test and r['id'] in exempt:
                errors.append('limits-test.allow:%d: %s already has a test reference (remove stale exemption)' % (
                    exempt[r['id']], r['id']))
            elif not has_test and r['id'] not in exempt:
                errors.append('limits.h: %s (%s) has no test reference in test/ and no exemption in scripts/check/limits-test.allow' % (
                    r['id'], r['macro']))

    return errors, len(rows), sum(1 for r in rows if r['hooked'])


def write_tree(base, files):
    for rel, content in files.items():
        p = os.path.join(base, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, 'w', encoding='utf-8') as f:
            f.write(content)


def selftest():
    core_dir = 'src/' + 'core/'
    base_files = {
        core_dir + 'limits.h': (
            '#define SIFT_LIMITS(X) \\\n'
            '\tX(foo_max, "FOO_MAX", "core/foo.h", 8, "items", "w", "b", "-", 1) \\\n'
            '\tX(bar_doc, "-", "core/foo.c", 2, "x", "w", "b", "-", 0)\n'
        ),
        core_dir + 'foo.h': '#define FOO_MAX 8\n',
        core_dir + 'foo.c': '#include "core/foo.h"\nint f(int n) { return n > sift_limit(foo_max, FOO_MAX); }\n',
        'scripts/gen/limits.allow': 'INTERNAL_MAX_SLOTS\tinternal fixed ring\n',
        core_dir + 'internal.h': '#define INTERNAL_MAX_SLOTS 4\nint use(void) { return INTERNAL_MAX_SLOTS; }\n',
        'scripts/check/limits-test.allow': 'bar_doc\tdocumented ratio with no runtime counter\n',
        'test/sql/core/foo.sql': "SET sift.test_limits = 'foo_max=2';\n",
    }

    with tempfile.TemporaryDirectory() as d:
        write_tree(d, base_files)
        errs, total, hooked = check_repo(d)
        assert not errs and total == 2 and hooked == 1, 'clean tree failed: %r' % (errs,)

    # Dead macro with no caller
    with tempfile.TemporaryDirectory() as d:
        f = dict(base_files)
        f[core_dir + 'foo.c'] = 'int f(int n) { return n; }\n'
        f[core_dir + 'limits.h'] = (
            '#define SIFT_LIMITS(X) \\\n'
            '\tX(foo_max, "FOO_MAX", "core/foo.h", 8, "items", "w", "b", "-", 0) \\\n'
            '\tX(bar_doc, "-", "core/foo.c", 2, "x", "w", "b", "-", 0)\n'
        )
        f['scripts/check/limits-test.allow'] += 'foo_max\texempt\n'
        write_tree(d, f)
        errs, _, _ = check_repo(d)
        assert any('no live caller' in e for e in errs), 'dead macro not caught: %r' % (errs,)

    # Missing test ref and missing exemption
    with tempfile.TemporaryDirectory() as d:
        f = dict(base_files)
        f['test/sql/core/foo.sql'] = '-- nothing here\n'
        write_tree(d, f)
        errs, _, _ = check_repo(d)
        assert any('no test reference' in e for e in errs), 'untested limit not caught: %r' % (errs,)

    # Comment-only mention in SQL, C, or shell must NOT count as test coverage
    for path, body in (
        ('test/sql/core/foo.sql', '-- foo_max\n/* FOO_MAX */\n'),
        ('test/unit/foo.c', '// foo_max\n/* FOO_MAX */\n'),
        ('test/t/foo.sh', '# foo_max\n'),
    ):
        with tempfile.TemporaryDirectory() as d:
            f = dict(base_files)
            f['test/sql/core/foo.sql'] = ''
            f[path] = body
            write_tree(d, f)
            errs, _, _ = check_repo(d)
            assert any('no test reference' in e for e in errs), 'comment-only ref in %s not caught: %r' % (path, errs)

    # Stale exemption when test already exists
    with tempfile.TemporaryDirectory() as d:
        f = dict(base_files)
        f['scripts/check/limits-test.allow'] += 'foo_max\tstale\n'
        write_tree(d, f)
        errs, _, _ = check_repo(d)
        assert any('stale exemption' in e for e in errs), 'stale exemption not caught: %r' % (errs,)

    # Unregistered _MAX_ macro
    with tempfile.TemporaryDirectory() as d:
        f = dict(base_files)
        f[core_dir + 'internal.h'] += '#define SIFT_ROGUE_MAX_CAP 99\n'
        write_tree(d, f)
        errs, _, _ = check_repo(d)
        assert any('SIFT_ROGUE_MAX_CAP' in e for e in errs), 'unregistered macro not caught: %r' % (errs,)

    # hooked=1 without sift_limit caller
    with tempfile.TemporaryDirectory() as d:
        f = dict(base_files)
        f[core_dir + 'foo.c'] = '#include "core/foo.h"\nint f(int n) { return n > FOO_MAX; }\n'
        write_tree(d, f)
        errs, _, _ = check_repo(d)
        assert any('no sift_limit() caller' in e for e in errs), 'missing sift_limit not caught: %r' % (errs,)

    # Failing synthetic tree prints only error lines and summary, no informational lines
    import contextlib, io
    with tempfile.TemporaryDirectory() as d:
        f = dict(base_files)
        f[core_dir + 'internal.h'] += '#define SIFT_ROGUE_MAX_CAP 99\n'
        write_tree(d, f)
        errs, total, hooked = check_repo(d)
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            rc = report_result(errs, total, hooked)
        assert rc == 1 and not out.getvalue(), 'expected quiet stdout on failure, got %r' % (out.getvalue(),)
        lines = err.getvalue().splitlines()
        assert any('SIFT_ROGUE_MAX_CAP' in l and l.startswith('check-limits: ') for l in lines), 'missing error: %r' % (lines,)
        assert lines[-1] == 'check-limits: failed (1 error)', 'bad summary: %r' % (lines,)
        assert not any('missing=' in l or 'discovered=' in l for l in lines), 'info leaked: %r' % (lines,)

    print('check-limits: selftest ok')


def report_result(errs, total, hooked):
    if errs:
        for e in errs:
            print('check-limits: ' + e, file=sys.stderr)
        print('check-limits: failed (%d error%s)' % (len(errs), '' if len(errs) == 1 else 's'), file=sys.stderr)
        return 1
    if MODE != '--owners':
        print('check-limits: ok, %d limits registered (%d hooked), every limit has a live caller and test coverage' % (total, hooked))
    return 0


if MODE == '--selftest':
    bounds_selftest()
    phase_coverage.selftest()
    subprocess.run([sys.executable, '-I', 'test/perf_f2/run.py', '--selftest'], check=True)
    selftest()
    sys.exit(0)

root = sys.argv[1]
errs, total, hooked = check_repo(root)
sys.exit(report_result(errs, total, hooked))
PY
