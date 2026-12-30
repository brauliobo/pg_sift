#!/usr/bin/env bash
# A file that uses a PostgreSQL symbol includes the header that declares it, itself: a header that another one pulled in is not a promise of the server, and PostgreSQL 19 dropped one
# (utils/timestamp.h: GetCurrentTimestamp in col/f1/maint/net.c was an implicit declaration, an error of the hosted PostgreSQL 19 and package jobs, 2026-11-03). The table is scripts/check/pg-includes.tsv:
# a regular expression of the symbols, TAB, the headers that declare them (any of the list satisfies the rule), one row per family; a symbol a compile against a newer server found missing is a row.
# A header another one pulled in can also differ by flavour (the files compiled only with SIFT_TESTING or SIFT_VULKAN are empty in the release one): where the server's headers are installed,
# each .c file is also compiled without code generation (-fsyntax-only, 4 at a time, warnings treated as errors as in the Makefile) in the release
# flavour and, when it names the macro or includes a file of src/ that does, with -DSIFT_TESTING and with -DSIFT_VULKAN. The Vulkan declarations are in the tree: it needs no SDK header.
# A cached pass holds while the toolchain, the content of every file the compiler read (-MD) and which search candidates of the names they include exist are the same.
# SIFT_LINT_NOCACHE=1 runs every compile. By default, use pg_config on PATH and one of each major built by scripts/build/pg-assert.sh
# ($SIFT_PG_CACHE, default ~/.cache/sift/pg; SIFT_PG_CONFIGS: the pg_config paths instead).
#   scripts/check/pg-includes.sh              check the symbols and compile against each installed major (17, 18 and 19 are required in CI)
#   scripts/check/pg-includes.sh --pg-major N compile against the specified major, which must be installed
#   scripts/check/pg-includes.sh --selftest
set -euo pipefail
here=$(cd "$(dirname "$0")/../.." && pwd)
exec python3 -I - "$here" "$@" <<'PY'
import argparse, glob, gzip, hashlib, json, os, re, shutil, subprocess, sys, tempfile
from concurrent.futures import ThreadPoolExecutor
from functools import lru_cache
from pathlib import Path

root = Path(sys.argv[1])
checker = root / 'scripts/check/pg-includes.sh'
parser = argparse.ArgumentParser()
mode = parser.add_mutually_exclusive_group()
mode.add_argument('--selftest', action='store_true')
mode.add_argument('--pg-major', choices=('17', '18', '19'))
args = parser.parse_args(sys.argv[2:])


def rows(path):
    out = []
    for n, l in enumerate(open(path), 1):
        if l.strip() and not l.startswith('#'):
            sym, _, hdrs = l.rstrip('\n').partition('\t')
            if not hdrs:
                sys.exit(f'{path}:{n}: a row is SYMBOLS TAB HEADERS')
            out.append((re.compile(r'\b(?:' + sym + r')\b'), hdrs.split()))
    return out


def bad(files, table):
    hits = []
    for f, text in files:
        code = re.sub(r'/\*.*?\*/|//[^\n]*', '', text, flags=re.S)
        have = set(re.findall(r'#\s*include\s+[<"]([^>"]+)[>"]', text))
        for rx, hdrs in table:
            m = rx.search(code)
            if m and not have & set(hdrs):
                hits.append((f, m.group(0), hdrs[0]))
    return hits


FLAVOURS = (('release', None), ('testing', 'SIFT_TESTING'), ('vulkan', 'SIFT_VULKAN'))
PG_MAJORS = ('17', '18', '19')


def users(files, macro):
    """The .c files that see the macro: those that name it and those that include a header that sees it."""
    by = {}
    for f, text in files:
        for i in re.findall(r'#\s*include\s+"([^"]+)"', text):
            for pfx in ('include/', 'postgres/include/', 'src/', ''):
                by.setdefault(pfx + i, []).append(f)
    todo = [f for f, text in files if re.search(r'\b%s\b' % macro, text)]
    seen = set(todo)
    while todo:
        for u in by.get(todo.pop(), []):
            if u not in seen:
                seen.add(u)
                todo.append(u)
    return sorted(f for f in seen if f.endswith('.c'))


def jobs(files):
    """(file, flavour, defines) of every compile: the release flavour of all files, the others of the files that see their macro."""
    return [(f, name, [] if macro is None else ['-D' + macro])
            for name, macro in FLAVOURS for f in (users(files, macro) if macro else [f for f, _ in files if f.endswith('.c')])]


def server_flags(pg_config):
    """The compiler flags of the server's headers, or None where they are not installed."""
    pg = lambda *a: subprocess.run([pg_config, *a], capture_output=True, text=True, check=True).stdout.split()
    inc = pg('--includedir-server')[0]
    return [*pg('--cppflags'), '-I' + inc] if os.path.exists(os.path.join(inc, 'postgres.h')) else None


def major(pg_config):
    return subprocess.run([pg_config, '--version'], capture_output=True, text=True, check=True).stdout.split()[1].split('.')[0]


def servers():
    """(major, pg_config, flags) of the server on PATH, then of one server of each other major with headers installed."""
    cache = os.environ.get('SIFT_PG_CACHE') or os.path.join(os.environ.get('XDG_CACHE_HOME') or os.path.expanduser('~/.cache'), 'sift', 'pg')
    found = os.environ['SIFT_PG_CONFIGS'].split() if 'SIFT_PG_CONFIGS' in os.environ else sorted(glob.glob(os.path.join(cache, '*', 'bin', 'pg_config')))
    out = {}
    for pg_config in [p for p in [shutil.which('pg_config')] if p] + found:
        try:
            m = major(pg_config)
        except FileNotFoundError:
            message = f'check-pg-includes: pg_config missing: {pg_config}'
            if os.environ.get('CI'):
                sys.exit(message)
            print(f'{message} (skipped)', file=sys.stderr)
            continue
        if m not in out and (flags := server_flags(pg_config)) is not None:
            out[m] = (m, pg_config, flags)
    return list(out.values())


def digest(data):
    return hashlib.sha256(data).hexdigest()


SPACE = r'[ \t\f\v]*'
NAME = r'(<[^>\n]*>|"[^"\n]*")'
LEX = re.compile(rf"""(?m:^){SPACE}#{SPACE}include(?:_next)?{SPACE}{NAME}|__has_include(?:_next)?{SPACE}\({SPACE}{NAME}{SPACE}\)"""
                 rf"""|((?:defined{SPACE}\(?|(?m:^){SPACE}#{SPACE}ifn?def){SPACE}__has_include\b|/\*.*?(?:\*/|\Z)|//[^\n]*)"""
                 r"""|("(?:\\[^\n]|[^"\\\n])*"?|'(?:\\[^\n]|[^'\\\n])*'?)|\.?\d(?:'?\w|[eEpP][+-]|\.)*|\w+|[^\w"'/.\n]+|.""", re.S)
UNREAD = re.compile(r'\\[ \t\f\v\r]+\n|\r|\?\?[=/\'()!<>-]')
UNSAFE = re.compile(r'#\s*(?:include|import|embed|\\)|%:|__has_(?:include|embed)|\\[uU]|\b(?:u8|[uUL])?R"')


def includes(text):
    """The names that the include directives and __has_include of TEXT search, or None where TEXT may search a name
    that this cannot read: a computed or unusual include, or a spelling the lexer may misread. Only costs a recompile."""
    if UNREAD.search(text):
        return None
    names, code = [], []
    for m in LEX.finditer(text.replace('\\\n', '')):
        names += [n[1:-1] for n in m.group(1, 2) if n]
        code.append(m[4][0] * 2 if m[4] else ' ' if m.lastindex else m[0])
    return None if UNSAFE.search(''.join(code)) else sorted(set(names))


def normalized(trace, path, name):
    """The trace with PATH as a whole path (followed by /, a quote, a space or the end of a line) spelled NAME."""
    return re.sub(re.escape(str(path)) + r'(?=[/\'"\s]|$)', name, trace, flags=re.M)


def toolchain(root, cmd, gen, pg_config):
    """The stamp of what every compile shares (checker, compiler, its macros and ordered search path, server) and the search path."""
    probe = subprocess.run([*cmd, '-v', '-dM', '-E', '-x', 'c', '-'], cwd=root, input=b'',
                           capture_output=True, check=True, env={**os.environ, 'LC_ALL': 'C'})
    trace = probe.stderr.decode(errors='surrogateescape')
    search = trace.split('#include "..." search starts here:\n')[1].split('End of search list.')[0]
    dirs = [root / p.strip().removesuffix(' (framework directory)') for p in search.splitlines() if p.startswith(' ')]
    assert dirs, 'compiler did not report include search paths'
    parts = [checker.read_bytes(), Path(shutil.which(cmd[0])).read_bytes(), subprocess.check_output([pg_config, '--version']), probe.stdout]
    trace = normalized(normalized(trace, gen, '<generated>'), root, '<checkout>')
    return digest(''.join([*map(digest, parts), trace]).encode(errors='surrogateescape')), dirs


def dependencies(output, root, gen):
    """The files the compiler read (-MD), those of the checkout relative to it, without the generated headers."""
    # -MT supplies a fixed target. GCC and Clang quote spaces and #, double $, and wrap long lines.
    words = re.findall(r'(?:\\[ \t#]|[^ \t\n])+', output.removeprefix('deps:').replace('\\\n', ' '))
    paths = [Path(os.path.normpath(root / re.sub(r'\\([ \t#])', r'\1', w).replace('$$', '$'))) for w in words]
    return [str(p.relative_to(root)) if p.is_relative_to(root) else str(p) for p in paths if not p.is_relative_to(gen)]


def cache_path(pg_major):
    if os.environ.get('SIFT_LINT_NOCACHE'):
        return None
    base = Path(os.environ.get('SIFT_LINT_CACHE') or Path(os.environ.get('XDG_CACHE_HOME') or Path.home() / '.cache') / 'pg_sift/lint')
    base.mkdir(parents=True, exist_ok=True)
    return base / f'pg-includes-{pg_major}.json.gz'


def load_cache(cache, stamp):
    if not (cache and cache.exists()):
        return {}
    saved = json.loads(gzip.decompress(cache.read_bytes()))
    if saved.get('toolchain') != stamp:
        return {}
    if saved.get('v') == 2:
        flist = saved.get('files', ())
        return {k: ([flist[i] for i in v[0]], v[1]) for k, v in saved.get('passed', {}).items()}
    return saved.get('passed', {})


def save_cache(cache, stamp, passed):
    uniq, files_list, packed = {}, [], {}
    for label, (paths, k) in passed.items():
        idxs = []
        for p in paths:
            idx = uniq.get(p)
            if idx is None:
                idx = len(files_list)
                uniq[p] = idx
                files_list.append(p)
            idxs.append(idx)
        packed[label] = (idxs, k)
    tmp = cache.with_suffix(f'.{os.getpid()}')
    payload = {'v': 2, 'toolchain': stamp, 'files': files_list, 'passed': packed}
    tmp.write_bytes(gzip.compress(json.dumps(payload, separators=(',', ':')).encode(), compresslevel=1))
    tmp.replace(cache)


def makefile_file_cflags(root):
    mk = root / 'Makefile'
    if not mk.is_file():
        return {}
    out = {}
    for m in re.finditer(r'^\$\(SIFT_OBJ\)\$\(PG\)/([^\s%]+)\.o:\s*override\s+CFLAGS\s*\+=\s*(.+)$', mk.read_text(), re.M):
        out.setdefault(f'postgres/{m.group(1)}.c', []).extend(m.group(2).split())
    return out


def compile_failures(root, jobs, server, cache, file_info=None):
    _, pg_config, flags = server
    file_cflags = makefile_file_cflags(root)
    with tempfile.TemporaryDirectory() as temp:
        gen = Path(temp)
        (gen / 'core').mkdir()
        for name in ('build_id', 'code_id'):
            (gen / f'core/{name}.h').write_text(f'#define SIFT_{name.upper()} "check"\n')
        inc_flags = [f'-I{d}' for d in ('include', 'postgres/include', 'shaders', 'src') if (root / d).is_dir()]
        cmd = [os.environ.get('CC', 'cc'), '-fsyntax-only', '-Werror',
               '-D_GNU_SOURCE', *inc_flags, '-I.', '-I' + temp, *flags]
        stamp, dirs = toolchain(root, cmd, gen, pg_config) if cache else (None, [])
        shared = {} if file_info is None else file_info
        isfile_cache = {}
        key_cache = {}

        def isfile(d, n):
            k = (d, n)
            v = isfile_cache.get(k)
            if v is None:
                v = '1' if os.path.isfile(d / n) else '0'
                isfile_cache[k] = v
            return v

        @lru_cache(None)
        def dependency(path):
            """Its content and which search candidates of its included names exist (a new one can shadow a dependency);
            None where its included names are unknown (see includes): such a compile is never remembered."""
            file = root / path
            if path in shared:
                info = shared[path]
            else:
                try:
                    data = file.read_bytes()
                except (FileNotFoundError, IsADirectoryError, NotADirectoryError):
                    info = ('', ())
                else:
                    names = includes(data.decode(errors='surrogateescape'))
                    info = None if names is None else (digest(data), tuple(names))
                shared[path] = info
            if info is None:
                return None
            h, names = info
            if not h:
                return ''
            return h + ''.join(isfile(d, n) for n in names for d in (file.parent, *dirs))

        def key(paths):
            tp = tuple(paths)
            if tp in key_cache:
                return key_cache[tp]
            parts = list(map(dependency, paths))
            v = None if None in parts else digest('\0'.join(parts).encode())
            key_cache[tp] = v
            return v

        passed = load_cache(cache, stamp)
        todo = []
        for job in jobs:
            label = ' '.join(job[:2])
            if label not in passed or key(passed[label][0]) != passed[label][1]:
                todo.append((label, job))

        def run(item):
            n, (label, (f, name, defs)) = item
            depfile = gen / f'{n}.d'
            depflags = ['-MD', '-MF', depfile, '-MT', 'deps'] if cache else []
            r = subprocess.run([*cmd, *depflags, *defs, *file_cflags.get(f, ()), f], cwd=root, capture_output=True, text=True, errors='surrogateescape')
            if r.returncode:
                return label, (f, name, next((l for l in r.stderr.splitlines() if 'error' in l), r.stderr.strip())), []
            return label, None, dependencies(depfile.read_text(errors='surrogateescape'), root, gen) if cache else []

        failed = []
        workers = int(os.environ.get('SIFT_PG_INCLUDES_JOBS') or os.environ.get('LINT_JOBS') or 4)
        with ThreadPoolExecutor(max(1, workers)) as pool:
            for label, error, paths in pool.map(run, enumerate(todo)):
                if error:
                    failed.append(error)
                    passed.pop(label, None)
                elif cache:
                    assert Path(label.rsplit(' ', 1)[0]).as_posix() in paths, f'no compiler dependencies for {label}'
                    if remembered := key(paths):
                        passed[label] = (paths, remembered)
                    else:
                        passed.pop(label, None)

        if cache and todo:
            save_cache(cache, stamp, passed)
        return failed, len(todo)


if args.selftest:
    with tempfile.NamedTemporaryFile('w', suffix='.tsv') as t:
        t.write('GetCurrentTimestamp|TimestampTz\tutils/timestamp.h datatype/timestamp.h\n')
        t.flush()
        table = rows(t.name)
    use = '#include "postgres.h"\nvoid f(void) { TimestampTz t = GetCurrentTimestamp(); }\n'
    assert bad([('a.c', use)], table) == [('a.c', 'TimestampTz', 'utils/timestamp.h')], bad([('a.c', use)], table)
    assert not bad([('a.c', '#include "utils/timestamp.h"\n' + use)], table)
    assert not bad([('a.c', '#include "datatype/timestamp.h"\n' + use)], table)
    assert not bad([('a.c', '/* GetCurrentTimestamp */ int x; // TimestampTz\n')], table)
    server = next(iter(servers()), None)
    if server:
        with tempfile.TemporaryDirectory() as d:
            os.mkdir(os.path.join(d, 'src'))
            for name, text in (('a.c', '#include "postgres.h"\nint a(void) { return 1; }\n'),
                               ('b.c', '#include "postgres.h"\n#ifdef SIFT_TESTING\nint b(void) { return no_such_function(); }\n#endif\n')):
                open(os.path.join(d, 'src', name), 'w').write(text)
            files = [(f, open(os.path.join(d, f)).read()) for f in ('src/a.c', 'src/b.c')]
            got = [(f, n) for f, n, _ in compile_failures(Path(d), jobs(files), server, None)[0]]
            assert got == [('src/b.c', 'testing')], got
            open(os.path.join(d, 'src', 'h.h'), 'w').write('#include <defs.inc>\n')
            open(os.path.join(d, 'src', 'a.c'), 'w').write('#include "postgres.h"\n#include "h.h"\nint a(void) { return h(); }\n')
            names = ('src/a.c', 'src/b.c', 'src/h.h', 'src/defs.inc')
            open(os.path.join(d, 'src', 'defs.inc'), 'w').write('int h(void);\n')
            files = [(f, open(os.path.join(d, f)).read()) for f in names]
            cache = Path(d) / 'cache/cache.json.gz'
            cache.parent.mkdir()
            todo = [j for j in jobs(files) if j[1] != 'testing' or j[0] == 'src/a.c']
            assert compile_failures(Path(d), todo, server, cache) == ([], len(todo))
            assert compile_failures(Path(d), todo, server, cache) == ([], 0), 'a pass is not remembered'
            open(os.path.join(d, 'src', 'defs.inc'), 'w').write('int h(void);\nint h2(void);\n')
            assert compile_failures(Path(d), todo, server, cache) == ([], 1), 'only the transitive includer should recompile'
            open(os.path.join(d, 'src', 'defs.inc'), 'w').write('int h(void);\n#warning edited transitive include\n')
            failed, compiled = compile_failures(Path(d), todo, server, cache)
            assert compiled == 1 and [f for f, _, _ in failed] == ['src/a.c'], 'the edited angle-bracket include must fail'
            open(os.path.join(d, 'src', 'postgres.h'), 'w').write('#error shadowed server header\n')
            failed, compiled = compile_failures(Path(d), todo, server, cache)
            assert compiled == len(todo) and len(failed) == len(todo), 'the new header must invalidate shadowed includes'
        with tempfile.TemporaryDirectory() as d:
            # checkouts that share a cache, with CPATH, scratch and an absolute symlink inside each
            env, temp = dict(os.environ), tempfile.tempdir

            def tree(name, text):
                c = Path(d) / name
                for sub in ('src', 'hdr', 'inc'):
                    (c / sub).mkdir(parents=True)
                (c / 'src/a.c').write_text(text)
                if 'linked.h' in text:
                    (c / 'src/target.h').write_text('')
                    (c / 'src/linked.h').symlink_to(c / 'src/target.h')
                (c / 'hdr/h.h').write_text('')
                return c

            def probe(checkout, cache, expected, why, scratch=None, cpath=None):
                os.environ['CPATH'], tempfile.tempdir = str(cpath or checkout / 'hdr'), str(scratch or d)
                failed, compiled = compile_failures(checkout, [('src/a.c', 'release', [])], server, Path(d) / f'{cache}.json.gz')
                assert (compiled, len(failed)) == expected, (why, compiled, failed)

            for text, why, change in (('#include <h.h>\n', 'an edit of a CPATH header', lambda c: (c / 'hdr/h.h').write_text('#error edited\n')),
                                      ('#include "linked.h"\n', 'a removed absolute symlink target', lambda c: (c / 'src/target.h').unlink())):
                a, b = tree(why + ' a', text), tree(why + ' b', text)
                probe(a, why, (1, 0), why)
                probe(b, why, (0, 0), why + ': another checkout with the same content must hit')
                change(b)
                probe(b, why, (1, 1), why + ' of the other checkout')
            a, b = tree('pa/wt', '#include <h.h>\n'), tree('pb/wt', '#include <h.h>\n')
            for c, text in ((a, ''), (b, '#error broken\n')):
                (c.parent / 'wt-hdr').mkdir()
                (c.parent / 'wt-hdr/h.h').write_text(text)
            probe(a, 'prefix', (1, 0), 'seed', cpath=a.parent / 'wt-hdr')
            probe(b, 'prefix', (1, 1), 'a sibling directory named after the checkout is not inside it', cpath=b.parent / 'wt-hdr')
            a = tree('computed', '#define H "h.h"\n#include H\n')
            probe(a, 'computed', (1, 0), 'seed')
            probe(a, 'computed', (1, 0), 'a compile with a computed include is never remembered')
            (a / 'src/h.h').write_text('#error shadow\n')
            probe(a, 'computed', (1, 1), 'a header that shadows a computed include')
            has_embed = subprocess.run([os.environ.get('CC', 'cc'), '-fsyntax-only', '-x', 'c', '-'], input='#ifndef __has_embed\n#error\n#endif\n',
                                       text=True, capture_output=True).returncode == 0
            for text in ('#include \\ \nH\n', '#import H\n', '#import "h.h"\n', "int o = '/*';\n#include H\nint c = '*/';\n"):
                assert includes(text) is None, text
            for n, (text, name) in enumerate(form for form in (
                    ('#include /* c */ H\n', 'h.h'), ('#/**/include H\n', 'h.h'), ('#include \\\nH\n', 'h.h'),
                    ('#include \\\r\nH\r\n', 'h.h'), ('%:include H\n', 'h.h'), ('%:include "h.h"\n', 'h.h'),
                    ('char *o = "/*";\n#include H\nchar *c = "*/";\n', 'h.h'),
                    ('#include "dir//h.h"\n', 'dir/h.h'),
                    ('#include "x/*y*/h.h"\n', 'x/*y*/h.h'), ('#if __has_include(H)\n#error found\n#endif\n', 'new.h'),
                    ('#define HAS __has_include\n#if HAS(H)\n#error found\n#endif\n', 'new.h'),
                    ('#if __has_embed(H)\n#error found\n#endif\n', 'new.h'), ('#if __has_embed("new.h")\n#error found\n#endif\n', 'new.h')) if has_embed or '__has_embed' not in form[0]):
                a = tree(f'form{n}', f'#define H "{name}"\n' + text)
                if name != 'new.h':
                    (a / 'hdr' / name).parent.mkdir(parents=True, exist_ok=True)
                    (a / 'hdr' / name).write_text('')
                probe(a, f'form{n}', (1, 0), 'seed')
                (a / 'src' / name).parent.mkdir(parents=True, exist_ok=True)
                (a / 'src' / name).write_text('#error shadow\n')
                probe(a, f'form{n}', (1, 1), f'a header that the include in {text!r} finds')
            a = tree('plain', '#include <h.h> /* x */\n#ifdef __has_include\n#if __has_include("h.h") // y\n#endif\n#endif\n'
                              '/* #include H, __has_include(H), %:include */\nchar *s = "%: #include H";\n')
            probe(a, 'plain', (1, 0), 'seed')
            probe(a, 'plain', (0, 0), 'plain includes, comments and strings must be remembered')
            a = tree('scratch', '#include <h.h>\n')
            probe(a, 'scratch', (1, 0), 'seed', a / 'src')
            probe(a, 'scratch', (0, 0), 'a scratch directory under src/ must not change the key', a / 'src')
            a = tree('names', '#include <h.h>\n#if __has_include("../inc/new.h")\n#include "../inc/new.h"\n#endif\n')
            probe(a, 'names', (1, 0), 'seed')
            (a / 'src/other.h').write_text('#error unrelated\n')
            probe(a, 'names', (0, 0), 'a header that no compile names must not change the key')
            for why, change, undo in (
                    ('a quoted ../ header that appears', lambda: (a / 'inc/new.h').write_text('#error added\n'), (a / 'inc/new.h').unlink),
                    ('a header that shadows a later search directory', lambda: (a / 'src/h.h').write_text('#error shadow\n'), (a / 'src/h.h').unlink),
                    ('a renamed header', lambda: (a / 'hdr/h.h').rename(a / 'hdr/g.h'), lambda: (a / 'hdr/g.h').rename(a / 'hdr/h.h'))):
                change()
                probe(a, 'names', (1, 1), why)
                undo()
                probe(a, 'names', (1, 0), why + ', undone')
            os.environ.clear()
            os.environ.update(env)
            tempfile.tempdir = temp
    print('check-pg-includes selftest: ok')
    sys.exit(0)

table = rows(os.path.join(root, 'scripts', 'check', 'pg-includes.tsv'))
names = subprocess.run(['git', '-C', root, 'ls-files', '-z', 'include/', 'postgres/'], capture_output=True, text=True, check=True).stdout.rstrip('\0').split('\0')
files = [(f, open(os.path.join(root, f), errors='replace').read()) for f in names]
sources = [(f, t) for f, t in files if f.endswith(('.c', '.h'))]
hits = bad(sources, table)
for f, sym, h in hits:
    print(f'{f}: uses {sym} and does not include "{h}"')
print(f'check-pg-includes: {len(hits)} file(s) without the header of a symbol they use, {len(sources)} files, {len(table)} rows')
required = (args.pg_major,) if args.pg_major else PG_MAJORS
found = [server for server in servers() if not args.pg_major or server[0] == args.pg_major]
checked = {server[0] for server in found}
missing = ', '.join(major for major in required if major not in checked)
if missing and (args.pg_major or os.environ.get('CI')):
    sys.exit(f'check-pg-includes: missing server headers for PostgreSQL {missing}')
todo = jobs(files)
file_info = {}
for server in found:
    failed, compiled = compile_failures(root, todo, server, cache_path(server[0]), file_info)
    for f, name, err in failed:
        print(f'{f}: does not compile in the {name} flavour on PostgreSQL {server[0]}: {err}')
    print(f'check-pg-includes: PostgreSQL {server[0]}: {len(todo)} compiles (release, SIFT_TESTING, SIFT_VULKAN) of which {compiled} not remembered, {len(failed)} failure(s)')
    hits += failed
if missing:
    print(f'check-pg-includes: skipped PostgreSQL {missing} (server headers missing)')
else:
    print(f'check-pg-includes: checked PostgreSQL {", ".join(required)}')
sys.exit(1 if hits else 0)
PY
