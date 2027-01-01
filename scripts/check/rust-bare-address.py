#!/usr/bin/env python3
"""Fail when a Rust-ABI function is cast to a raw address or transmuted.

A caller that invokes a bare address uses the C calling convention and bypasses
type checking; passing a Rust-ABI function there is undefined behaviour. Pass
the function with its typed signature, or give it `extern "C"` when C calls it.

Usage: rust-bare-address.py [--selftest] [TREE]
"""
import collections
import multiprocessing
import os
import re
import sys
import tempfile
from pathlib import Path

sys.path[:0] = [str(Path(__file__).resolve().parents[2] / "bench/steps")]
import tmpfs  # noqa: E402,F401  (tempfile on tmpfs)

FN = re.compile(
    r'(?m)^([ \t]*)(?:pub(?:\([^)]*\))?[ \t]+)?(?:default[ \t]+|const[ \t]+|async[ \t]+)*'
    r'((?:unsafe[ \t]+)?(?:extern[ \t]+"[^"]+"[ \t]+)?)fn[ \t]+(\w+)'
)
BRACKET = re.compile(r'\[\s*((?:unsafe\s+)?(?:extern\s+"[^"]+"\s*)?)\]\s*(?:pub\s+)?(?:unsafe\s+)?fn\s+(\w+)')
HOST_TABLE = re.compile(r'\b(sift_pg_base::)?host_table!\s*\{')
HOST_FN = re.compile(r'\b((?:c|rs)_(?:safe|unsafe|try))\s+fn\s+(\w+)')
HOST_GROUP = re.compile(r'\bhost_group!\s*\{')
GROUP_FN = re.compile(r'\b(?:safe|raw|fallible)(?:_c)?\s+(\w+)\s*\(')
EXTERN = re.compile(r'(?:extern "[^"]+"|\bsift_pg_base::pg_extern!)\s*\{')
CAST = re.compile(r'\bas\s+(?:\*(?:mut|const)\b|usize\b)')
ERASE = re.compile(r'as\s+(?:\*(?:mut|const)\s+\(\)\s*\)?\s*as\s+)?(?:usize\b|\*(?:mut|const)\s+(?:\w+::)*c_void\b)')
TRANS = re.compile(r'\btransmute(?:::<[^;{}]*?>)?\(\s*((?:\w+::)*[a-z_]\w*)\s*(?:as\b[^,)]*)?\)')
NAME = re.compile(r'(?<![\w.:])((?:\w+::)*[a-z_]\w*)\s*$')
MACRO = re.compile(r'\b\w+!\s*(?:\w+\s*)?\{')
ENTRY = re.compile(r'#\[(?:\w+::)*pg_entry\b[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*$')
USE = re.compile(r'(?m)^[ \t]*(pub(?:\([^)]*\))?[ \t]+)?use\s+([^;]+);')
BLOCK_COMMENT = re.compile(r'/\*.*?\*/', re.S)


def close(s, i):
    depth = 1
    while depth and i < len(s):
        depth += (s[i] == '{') - (s[i] == '}')
        i += 1
    return i


def strip_comments(text):
    text = BLOCK_COMMENT.sub(lambda m: re.sub(r'[^\n]', ' ', m.group(0)), text)
    return re.sub(r'(?m)//.*$', lambda m: ' ' * len(m.group(0)), text)


def parse_uses(tree):
    """Return (direct, globs): direct maps alias -> (mod_path, orig_name); globs lists mod_paths."""
    direct, globs, stack, path = {}, [], [], ''
    for tok in re.findall(r'[{},]|[^{},]+', re.sub(r'\s+', ' ', tree)):
        if tok == '{':
            stack.append(path)
        elif tok == '}':
            path = stack.pop() if stack else ''
        elif tok != ',':
            path = (stack[-1] if stack else '') + tok.strip()
            full, _, alias = path.partition(' as ')
            full, alias = full.strip(), alias.strip()
            mod, sep, name = full.rpartition('::')
            if name == '*':
                if mod:
                    globs.append(mod)
            elif name == 'self':
                if mod:
                    direct[alias or mod.rpartition('::')[2]] = (mod.rpartition('::')[0], mod.rpartition('::')[2])
            elif sep and name:
                direct[alias or name] = (mod, name)
            elif alias and full:
                direct[alias] = ('', full)
    return direct, globs


def file_coords(root, path):
    rel = os.path.relpath(path, root).replace(os.sep, '/')
    parts = rel.split('/')
    crate = parts[2] if len(parts) > 2 and parts[:2] == ['rust', 'crates'] else ''
    sub = parts[4:] if len(parts) > 4 and parts[3] == 'src' else parts[3:]
    if sub:
        stem = sub[-1][:-3] if sub[-1].endswith('.rs') else sub[-1]
        sub = sub[:-1] + ([] if stem in ('lib', 'mod', 'main') else [stem])
    return rel, crate, tuple(sub)


def read_file(path):
    s = strip_comments(open(path, encoding='utf-8').read())
    line = lambda i: s.count('\n', 0, i) + 1
    blocks = [(m.start(), close(s, m.end())) for m in EXTERN.finditer(s)]
    made = [(m.start(), close(s, m.end())) for m in MACRO.finditer(s)]
    inside = lambda spans, i: any(a <= i < b for a, b in spans)
    kind = lambda m: (
        'c' if 'extern' in m.group(2) or inside(blocks, m.start()) or ENTRY.search(s, max(0, m.start() - 400), m.start())
        else 'macro' if inside(made, m.start())
        else 'rust'
    )
    defs = [(m.group(3), kind(m), len(m.group(1).expandtabs(4)), line(m.start(3)), m.start()) for m in FN.finditer(s)]
    macro = [(m.group(2), 'c' if 'extern' in m.group(1) else 'macro', 0, line(m.start(2)), m.start()) for m in BRACKET.finditer(s)]
    for table in HOST_TABLE.finditer(s):
        # The shared host_call! generates Rust wrappers even for extern "C" fields.
        for entry in HOST_FN.finditer(s, table.end(), close(s, table.end())):
            abi = 'c' if not table[1] and entry[1] in ('c_safe', 'c_unsafe') else 'rust'
            macro.append((entry[2], abi, 0, line(entry.start(2)), entry.start()))
    for group in HOST_GROUP.finditer(s):
        for entry in GROUP_FN.finditer(s, group.end(), close(s, group.end())):
            macro.append((entry[1], 'rust', 0, line(entry.start(1)), entry.start()))
    uses, pub_direct, pub_globs, found = {}, {}, [], []
    for m in USE.finditer(s):
        d, g = parse_uses(m.group(2))
        uses.update(d)
        if m.group(1):
            pub_direct.update(d)
            pub_globs.extend(g)
    planner = "/sift-pg-agg-plan/src/" in path
    spots = [
        (n.group(1), n.start(1), planner and bool(ERASE.match(s, m.start())))
        for m in CAST.finditer(s)
        if (n := NAME.search(s, max(0, m.start() - 200), m.start()))
    ]
    for name, at, erased in spots + [(m.group(1), m.start(1), False) for m in TRANS.finditer(s)]:
        bare = '::' not in name
        if bare:
            start = max((d[4] for d in defs if d[4] <= at and d[2] == 0), default=0)
            body, n = s[start:at], re.escape(name)
            if re.search(r'(?m)^(?:pub(?:\([^)]*\))?\s+)?(?:static|const)\s+\w+\s*:[^;]*\Z', body):
                body = ''
            if erased and re.search(rf'\b{n}\s*:\s*(?:unsafe\s+)?(?:extern\s+"[^"]+"\s+)?fn\s*\(', body):
                found.append((name, line(at), None, bare, 'local'))
                continue
            if re.search(
                rf'(?:\blet\b[^=;]*|\bfor\b[^{{;]*|\bfn\b[^{{]*|\bstatic\b\s*(?:mut\s+)?|\bconst\b\s*|[|(,]\s*(?:mut\s+|ref\s+)*|\{{[^{{}};]*)\b{n}\b\s*(?:[:=,|)\]@}}]|in\b)',
                body,
            ):
                continue
        origin = uses.get(name) if bare else (name.rpartition('::')[0], name.rpartition('::')[2])
        found.append((name, line(at), origin, bare, erased))
    return (
        path,
        [(d[0], d[1], d[2] == 0 or d[1] != 'rust', d[3]) for d in defs + macro],
        found,
        pub_direct,
        pub_globs,
        uses,
    )


def resolve_mod(cur_crate, cur_mod, raw_mod, known_crates, local_uses=None):
    parts = [p for p in raw_mod.split('::') if p]
    if not parts:
        return cur_crate, cur_mod
    head = parts[0]
    if head == 'crate':
        return cur_crate, tuple(parts[1:])
    if head == 'self':
        return cur_crate, cur_mod + tuple(parts[1:])
    if head == 'super':
        base = list(cur_mod)
        i = 0
        while i < len(parts) and parts[i] == 'super':
            if base:
                base.pop()
            i += 1
        return cur_crate, tuple(base + parts[i:])
    hyphen = head.replace('_', '-')
    if hyphen in known_crates:
        return hyphen, tuple(parts[1:])
    if local_uses and head in local_uses:
        umod, uname = local_uses[head]
        rc, rm = resolve_mod(cur_crate, cur_mod, umod, known_crates)
        return rc, rm + (uname,) + tuple(parts[1:])
    return cur_crate, cur_mod + tuple(parts)


def mod_matches(want_mod, def_mod):
    if not want_mod:
        return True
    if def_mod == want_mod:
        return True
    if len(want_mod) <= len(def_mod) and def_mod[-len(want_mod):] == want_mod:
        return True
    return want_mod[-1] in def_mod


def check_tree(root):
    root = os.path.abspath(root)
    crates_dir = os.path.join(root, 'rust', 'crates')
    files = [
        os.path.join(d, f)
        for d, _, fs in os.walk(crates_dir)
        for f in fs
        if f.endswith('.rs')
    ]
    if len(files) >= 64:
        with multiprocessing.Pool(4) as pool:
            read_all = pool.map(read_file, files, 32)
    else:
        read_all = [read_file(f) for f in files]

    known_crates = {
        entry.name for entry in os.scandir(crates_dir) if entry.is_dir()
    } if os.path.isdir(crates_dir) else set()

    # known[name] -> list of (rel, crate, mod_parts, kind, line)
    known = collections.defaultdict(list)
    pub_direct_map = collections.defaultdict(list)   # (crate, mod_parts, alias) -> [(raw_mod, orig_name)]
    pub_glob_map = collections.defaultdict(list)     # (crate, mod_parts) -> [raw_mod]
    file_meta = {}
    for path, defs, found, pdir, pglobs, uses in read_all:
        rel, crate, mod_parts = file_coords(root, path)
        file_meta[path] = (rel, crate, mod_parts, uses)
        for name, is_c, top, line in defs:
            if top:
                known[name].append((rel, crate, mod_parts, is_c, line))
        for alias, target in pdir.items():
            pub_direct_map[(crate, mod_parts, alias)].append(target)
        for gmod in pglobs:
            pub_glob_map[(crate, mod_parts)].append(gmod)

    def follow_reexports(start_crate, start_mod, start_name):
        """Follow pub use (direct and glob) transitively to find all target (crate, mod, name) tuples."""
        queue = collections.deque([(start_crate, start_mod, start_name, 0)])
        seen = {(start_crate, start_mod, start_name)}
        targets = [(start_crate, start_mod, start_name)]
        while queue:
            c, m, n, depth = queue.popleft()
            if depth >= 8:
                continue
            for raw_mod, orig_name in pub_direct_map.get((c, m, n), ()):
                nc, nm = resolve_mod(c, m, raw_mod, known_crates)
                key = (nc, nm, orig_name)
                if key not in seen:
                    seen.add(key)
                    targets.append(key)
                    queue.append((nc, nm, orig_name, depth + 1))
            for gmod in pub_glob_map.get((c, m), ()):
                nc, nm = resolve_mod(c, m, gmod, known_crates)
                key = (nc, nm, n)
                if key not in seen:
                    seen.add(key)
                    targets.append(key)
                    queue.append((nc, nm, n, depth + 1))
        return targets

    bad, unclear = [], []
    for path, _, found, _, _, _ in read_all:
        rel, cur_crate, cur_mod, local_uses = file_meta[path]
        for name, line, origin, bare, erased in found:
            if erased == 'local':
                near = []
            elif origin is None:
                all_defs = known.get(name, [])
                if not erased and not any(d[3] != 'c' for d in all_defs):
                    continue
                same_file = [d for d in all_defs if d[0] == rel]
                near = same_file or [d for d in all_defs if d[1] == cur_crate]
            else:
                raw_mod, own = origin
                t_crate, t_mod = resolve_mod(cur_crate, cur_mod, raw_mod, known_crates, local_uses)
                targets = follow_reexports(t_crate, t_mod, own)
                exact, crate_only = [], []
                for tc, tm, tn in targets:
                    defs_for = [d for d in known.get(tn, []) if d[1] == tc]
                    crate_only.extend(defs_for)
                    exact.extend(d for d in defs_for if mod_matches(tm, d[2]))
                # Prefer exact (crate, mod) matches, then re-export targets in the target crate(s).
                near = exact or crate_only
                # Deduplicate preserving order
                seen_d = set()
                near = [d for d in near if not (d in seen_d or seen_d.add(d))]
                if not near and bare:
                    all_defs = known.get(own, [])
                    near = [d for d in all_defs if d[1] == cur_crate]

            if erased == 'local' or (erased and near):
                bad.append(f'{rel}:{line}: {name} loses its callback signature. Pass the typed function directly.')
                continue
            if not near or all(d[3] == 'c' for d in near):
                continue
            where = ', '.join(sorted({f'{d[0]}:{d[4]}' for d in near if d[3] != 'c'}))
            if not where:
                continue
            msg = f'{rel}:{line}: {name} is a Rust function ({where[:200]})'
            (bad if all(d[3] == 'rust' for d in near) else unclear).append(msg)

    return sorted(bad), sorted(unclear), len(files)


def selftest():
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)

        def write(rel, content):
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content, encoding='utf-8')

        # Crate A: defines Rust fn `score_outputs`, re-exports C fn `score_outputs` from crate B via hooks,
        # casts crate::hooks::score_outputs (must NOT flag), casts local Rust fn `bad_cb` (MUST flag),
        # casts extern "C" fn `ok_cb` (must NOT flag), casts local variable `bad_cb` (must NOT flag),
        # casts crate B's Rust fn `other_rust` (MUST flag).
        write('rust/crates/crate-b/src/exports.rs', (
            'pub unsafe extern "C" fn score_outputs() {}\n'
            'pub unsafe fn other_rust() {}\n'
        ))
        write('rust/crates/crate-b/src/lib.rs', 'pub mod exports;\n')
        write('rust/crates/crate-a/src/hooks/bm25.rs', (
            'pub use crate_b::exports::score_outputs;\n'
        ))
        write('rust/crates/crate-a/src/hooks/mod.rs', 'pub use bm25::*;\n')
        write('rust/crates/crate-a/src/use_it.rs', (
            'pub fn score_outputs() -> usize {\n'
            '    crate::hooks::score_outputs as usize\n'
            '}\n'
            'fn bad_cb() {}\n'
            'extern "C" fn ok_cb() {}\n'
            '#[pg_entry]\n'
            'pub fn entry_cb() {}\n'
            'pub fn callers(bad_cb: *const u8) -> (usize, usize, usize, usize, usize) {\n'
            '    let _local = bad_cb as usize;\n'
            '    (ok_cb as usize, entry_cb as usize, crate_b::exports::other_rust as usize, 0, 0)\n'
            '}\n'
            'pub fn real_bug() -> *const u8 {\n'
            '    bad_cb as *const u8\n'
            '}\n'
        ))

        write('rust/crates/crate-a/src/host/mod.rs', 'pub use scan::*;\n')
        write('rust/crates/crate-a/src/host/scan.rs', (
            'sift_pg_base::host_table! { ScanHost;\n'
            'c_unsafe fn begin_scan(index: *mut HostRel);\n'
            'rs_safe fn scan_count() -> usize;\n'
            '}\n'
            'host_group! { scan: ScanHost { raw_c scan_close(p: *mut State); } }\n'
            'host_table! { scan ScanHost; c_unsafe fn local_entry(p: *mut State);\n'
            '}\n'
        ))
        write('rust/crates/crate-a/src/ops.rs', (
            'use crate::host::{begin_scan, scan_count as count, scan_close, local_entry};\n'
            'static OPS: Ops = Ops { begin: begin_scan as *const _, count: count as *const _,\n'
            '    close: scan_close as *const _, local: local_entry as *const _ };\n'
        ))
        write('rust/crates/sift-pg-agg-plan/src/lib.rs', (
            'extern "C" fn visit() {}\n'
            'fn plan(data: *mut u8, cb: unsafe extern "C" fn()) {\n'
            '    let _ = visit as usize;\n'
            '    let _ = visit as *const () as *mut core::ffi::c_void;\n'
            '    let _ = cb as *const c_void;\n'
            '    let _ = data as *mut c_void;\n'
            '    let typed: extern "C" fn() = visit;\n'
            '    typed();\n}\n'
        ))
        bad, unclear, _ = check_tree(root)
        for line in (3, 4, 5):
            assert any(f'lib.rs:{line}:' in b for b in bad), bad
        assert not unclear, f'unexpected unclear: {unclear}'
        assert any('ops.rs:2: begin_scan' in b for b in bad), bad
        assert any('ops.rs:2: count' in b for b in bad), bad
        assert any('ops.rs:3: scan_close' in b for b in bad), bad
        assert len(bad) == 8, f'expected 8 findings, got {bad}'
        assert any('use_it.rs:10: crate_b::exports::other_rust' in b for b in bad), bad
        assert any('use_it.rs:13: bad_cb' in b for b in bad), bad
        assert not any('score_outputs' in b for b in bad), bad
        assert not any('ok_cb' in b for b in bad), bad
        assert not any('entry_cb' in b for b in bad), bad
    print('rust-bare-address selftest: ok')
    return 0


def main():
    args = sys.argv[1:]
    if '--selftest' in args:
        return selftest()
    root = args[0] if args else str(Path(__file__).resolve().parents[2])
    bad, unclear, nfiles = check_tree(root)
    for row in unclear:
        print('unclear', row)
    for row in bad:
        print(row)
    print(f'rust-bare-address: {len(bad)} wrong, {len(unclear)} unclear, {nfiles} files')
    return 1 if bad else 0


if __name__ == '__main__':
    sys.exit(main())
