#!/usr/bin/env python3
"""Refuse panicking RefCell accesses reachable from PostgreSQL cleanup callbacks.

A backend that ends on FATAL runs its reset, transaction and exit callbacks on top of the
frames that were active, so a borrow taken there can meet one that is still alive.
"""
import argparse
from collections import Counter, defaultdict
from pathlib import Path
import re
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from lint_file_cache import apply_nice, map_files
from rust_ffi_safety_lib import FN_HEADER_RE, _fn_body_span, find_balanced, line_index, strip_cfg_test, strip_rs

BASELINE = 'scripts/check/rust-exit-borrow.baseline'
MESSAGE = ('a cleanup callback can run while this cell is borrowed: keep the state in a Cell and take/replace it, '
           'or use try_borrow_mut and give the busy case a defined result')
REGISTRAR = re.compile(
    r'\b(?:on_reset|mcxt_reg_cb|on_dsm_detach|before_shmem_exit|on_proc_exit|on_shmem_exit|'
    r'sift_(?:sub)?xact_callback|sift_shm_register_before_exit|Register(?:Sub)?XactCallback|'
    r'RegisterResourceReleaseCallback)\s*\(')
ASSIGNED = re.compile(r'\bfunc\s*[:=]\s*(?:Some\s*\()?([^;,}]*)|\bMemoryContextCallback\s+\w+\s*=\s*\{([^}]*)\}')
# Wrappers and C callback tables pass callbacks on as plain values; the cleanup ones are recognised by name.
CLEANUP = re.compile(r'\w+_(?:reset|release|exit|gone|drop|forget\w*|xact|subxact|xact_end|subxact_\w+)(?:_cb)?(?:_rs)?')
EXPORTED = re.compile(r'export_name\s*=\s*"(\w+)"[^{;]*?\bfn\s+(\w+)')
# Neither imports, generic definitions nor the entries of a table of entry points hand over a callback.
NOT_PASSED = re.compile(r'\b(?:pub(?:\([^)]*\))?\s+)?use\s[^;]*;|\bfn\s+\w+|\b[\w:]+\s+as\s+\*const\s+\(\)\s*(?=,)')
VALUE = re.compile(r'(?<![.\w])([a-z_]\w*)\b(?!\s*(?:\(|::|\.|->))')
HANDS_OVER = re.compile(r'on_reset|mcxt_reg_cb|_shmem_exit|on_proc_exit|on_dsm_detach|xact_callback|XactCallback|'
                        r'ReleaseCallback|register_before_exit|\bfunc\b|MemoryContextCallback')
SUFFIXED = re.compile(r'_(?:reset|release|exit|gone|drop|forget|xact|subxact)')
ACCESS = re.compile(r'\b(\w+)\s*\.\s*((?:with_)?borrow(?:_mut)?|take|replace|set)\s*\(')
LOCAL = re.compile(r'\b(\w+)\s*\.\s*(?:try_)?with\s*\(\s*(?:move\s*)?\|(\w+)\|')
CALL = re.compile(r'(?<![.\w])([a-z_]\w*)\s*(?:::\s*<[^;{}]*?>)?\s*\(')
C_NOISE = re.compile(r'/\*.*?\*/|//[^\n]*|"(?:\\.|[^"\\\n])*"|\'(?:\\.|[^\'\\\n])*\'', re.S)
# A numbered dispatcher serves many callers; a callback reaches only the arm whose number it passes.
NUMBERED_CALL = re.compile(r'\b(\w*_cb(?:_call|_try)?)\s*\(\s*(\d+)\s*,')
ARM = re.compile(r'^\s*(\d+)\s*=>', re.M)
C_PREPROCESSOR = re.compile(r'^[ \t]*#(?:.*\\\n)*.*$', re.M)


def registered(text):
    args = [text[m.end():find_balanced(text, m.end() - 1, '(', ')')] for m in REGISTRAR.finditer(text)]
    args += [m[1] or m[2] or '' for m in ASSIGNED.finditer(text)]
    return {name for arg in args for name in VALUE.findall(arg)}


def callbacks(text):
    names = registered(text) if HANDS_OVER.search(text) else set()
    if SUFFIXED.search(text):
        names |= {name for name in VALUE.findall(text) if CLEANUP.fullmatch(name)}
    return names


def arm_name(dispatcher, number):
    return f'{re.sub("^sift_rs_|_(?:call|try)$", "", dispatcher)}#{number}'


def c_bodies(text):
    bodies = {}
    for m in re.finditer(r'\b([a-z_]\w*)\s*\(', text):
        after = find_balanced(text, m.end() - 1, '(', ')') + 1
        brace = re.compile(r'\s*\{').match(text, after)
        if brace and m[1] not in ('if', 'for', 'while', 'switch'):
            body = text[brace.end():find_balanced(text, brace.end() - 1, '{', '}')]
            body = NUMBERED_CALL.sub(lambda call: f' {arm_name(call[1], call[2])} (', body)
            bodies[m[1]] = set(re.findall(r'\b[a-z_]\w*(?:#\d+)?', body))
    return bodies


def scan_c(raw):
    text = C_NOISE.sub(' ', raw.decode(errors='replace'))
    text = C_PREPROCESSOR.sub('', text)
    return callbacks(text), c_bodies(text)


def scan_rust(raw):
    source = raw.decode()
    exported = {name: export for export, name in EXPORTED.findall(source)}
    text = strip_cfg_test(strip_rs(source))
    line = None
    cells = set(re.findall(r'\b(\w+)\s*:\s*(?:\w+::)*RefCell\s*<', text))
    functions = []
    for m in FN_HEADER_RE.finditer(text):
        start, end = _fn_body_span(text, m)
        if start < 0:
            continue
        body = text[start:end]
        def part(names, begin, stop):
            nonlocal line
            accesses = []
            for access in ACCESS.finditer(body, begin, stop):
                line = line or line_index(text)
                obj, op = access.groups()
                cell = {v: k for k, v in LOCAL.findall(body[:access.start()])}.get(obj, obj)
                if op not in ('take', 'replace', 'set') or cell in cells:
                    accesses.append((line(start + access.start()), cell, op))
            functions.append((m[1], names, m.start(), set(CALL.findall(body[begin:stop])), accesses))

        part({m[1], exported.get(m[1], m[1])}, 0, len(body))
        if re.search(r'_cb(?:_try)?$', m[1]) and 'match id' in body:
            arms = [*ARM.finditer(body)]
            for arm, after in zip(arms, [*arms[1:], None]):
                part({arm_name(m[1], arm[1])}, arm.end(), after.start() if after else len(body))
    return callbacks(NOT_PASSED.sub('', text)), functions


def scan(path, raw):
    return scan_rust(raw) if path.endswith('.rs') else scan_c(raw)


def c_roots(units):
    bodies = {}
    todo = []
    for names, functions in units:
        bodies.update(functions)
        todo += names
    seen = set()
    while todo:
        name = todo.pop()
        if name not in seen:
            seen.add(name)
            todo += bodies.get(name, ())
    return {name for name in seen if name.startswith('sift_') or CLEANUP.fullmatch(name) or '#' in name}


def crate(path):
    return path.split('/')[2]


def reachable(rust, roots):
    by_name = defaultdict(list)
    body = {}
    for path, (_, functions) in rust:
        for name, names, at, calls, accesses in functions:
            for alias in names:
                by_name[alias].append((path, at, alias))
                body[path, at, alias] = name, calls, accesses
    todo = [((path, at, alias), alias) for alias in sorted(roots) for path, at, _ in by_name.get(alias, ())]
    seen = {}
    while todo:
        key, root = todo.pop()
        if key in seen:
            continue
        seen[key] = root
        for name in sorted(body[key][1]):
            choices = by_name.get(name, ())
            near = [k for k in choices if k[0] == key[0]] or [k for k in choices if crate(k[0]) == crate(key[0])]
            targets = near or (choices if name.startswith('sift_') else [])
            if len(targets) == 1:
                todo.append((targets[0], root))
    rows = {}
    for (path, at, alias), root in sorted(seen.items()):
        name, _, accesses = body[path, at, alias]
        for line, cell, op in accesses:
            rows.setdefault((path, line, cell, op, name), root)
    return sorted((*row, root) for row, root in rows.items())


def analyze(results):
    rust = [(path, value) for path, value in results if path.endswith('.rs')]
    roots = c_roots(value for path, value in results if not path.endswith('.rs'))
    for _, (names, _) in rust:
        roots |= names
    return reachable(rust, roots)


def collect(root):
    paths = [*(root / 'rust/crates').glob('sift-pg-*/src/**/*.rs'), *(root / 'postgres').rglob('*.[ch]')]
    files = [(p.relative_to(root).as_posix(), p) for p in sorted(paths)]
    results = map_files('exit-borrow', [Path(__file__), HERE / 'rust_ffi_safety_lib.py'], files, scan)
    return analyze(list(zip((p for p, _ in files), results)))


def key(row):
    path, _, cell, op, name, _ = row
    return f'{path}\t{name}\t{cell}\t{op}'


def read_baseline(root, base):
    path = root / BASELINE
    if not path.exists() and base:
        with tempfile.TemporaryDirectory() as tree:
            archive = subprocess.run(['git', '-C', str(root), 'archive', base, 'rust/crates', 'postgres'],
                                     check=True, capture_output=True).stdout
            subprocess.run(['tar', '-xf', '-', '-C', tree], check=True, input=archive)
            return Counter(map(key, collect(Path(tree))))
    lines = path.read_text().splitlines() if path.exists() else []
    return Counter({entry: int(count) for entry, count in (line.rsplit('\t', 1) for line in lines)})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, default=HERE.parents[1])
    parser.add_argument('--audit', action='store_true', help='list every access reachable from a callback')
    parser.add_argument('--update-baseline', action='store_true')
    parser.add_argument('--base', help='revision to compare with while the tree has no baseline file')
    parser.add_argument('--selftest', action='store_true')
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    apply_nice()
    rows = collect(args.root)
    if args.audit:
        for row in rows:
            print(*row, sep='\t')
        return 0
    found = Counter(map(key, rows))
    if args.update_baseline:
        (args.root / BASELINE).write_text(''.join(f'{entry}\t{count}\n' for entry, count in sorted(found.items())))
        return 0
    new = found - read_baseline(args.root, args.base)
    for path, line, cell, op, name, root in rows:
        if key((path, line, cell, op, name, root)) in new:
            print(f'{path}:{line}: {cell}.{op}() in {name}, reached from callback {root}: {MESSAGE}')
    print(f'rust-exit-borrow: {sum(new.values())} new, {sum(found.values())} total')
    return int(bool(new))


def selftest():
    rust = '''
thread_local! { static STATE: RefCell<u32> = RefCell::new(0); }
fn arm(cx: Cx) { cx.on_reset(gone, null()); sift_xact_callback(Some(at_end), null()); }
fn gone() { clear(); }
fn clear() { STATE.with(|c| *c.borrow_mut() = 0); }
fn at_end() { STATE.with_borrow(|v| v); }
fn sift_from_c() { STATE.take(); }
fn track_xact() { STATE.with(|c| c.borrow_mut()); }
fn safe_cb() { STATE.with(|c| c.try_borrow_mut().is_ok()); }
fn arm_safe(cx: Cx) { cx.on_reset(safe_cb, null()); }
use other::{pin_track_xact};
fn pin_track_xact() { STATE.with(|c| c.borrow_mut()); }
fn adopt(cx: Cx) { wrapper(cx, cached_gone); }
fn cached_gone() { STATE.set(1); }
#[unsafe(export_name = "sift_rs_release_cb")]
fn renamed_release() { STATE.replace(2); }
fn with_gone<R>(f: impl FnOnce() -> R) -> R { STATE.with(|c| c.borrow_mut()); f() }
static TABLE: [*const (); 1] = [table_forget as *const (),];
fn table_forget() { STATE.with(|c| c.borrow_mut()); }
fn sift_rs_x_cb_try(id: u32) {
    match id {
        1 => { STATE.with(|c| c.borrow()); }
        2 => { STATE.with(|c| c.borrow_mut()); }
        _ => {}
    }
}
'''
    c = '''
static void hook(XactEvent e, void *a) { helper(); }
#define HOST ((void (*)(void)) table[1])
static void helper(void) { sift_from_c(); sift_rs_release_cb(); /* track_xact() */ }
static void x_cb_call(uint32 id) { sift_rs_x_cb_try(id); }
static void gone(void *a) { x_cb_call(1, a); }
static void arm(void) { sift_xact_callback(hook, NULL); cb.func = gone; }
'''
    rows = analyze([('rust/crates/sift-pg-x/src/a.rs', scan('a.rs', rust.encode())),
                    ('postgres/a.c', scan('a.c', c.encode()))])
    assert sorted((name, op) for _, _, _, op, name, _ in rows) == [
        ('at_end', 'with_borrow'), ('cached_gone', 'set'), ('clear', 'borrow_mut'),
        ('renamed_release', 'replace'), ('sift_from_c', 'take'), ('sift_rs_x_cb_try', 'borrow')], sorted(rows)
    print('rust-exit-borrow: selftest ok')
    return 0


if __name__ == '__main__':
    sys.exit(main())
