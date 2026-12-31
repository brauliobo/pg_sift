"""The bare address rule of rust-hygiene.

A function that is cast to an address or transmuted is called with the C convention by whoever holds the address, and no compiler
compares the two sides. A Rust function there is undefined behaviour: one that returned a `Result` gave its caller null, and an error
was lost. Call the function directly, with its types. The baseline lists what is left, per file and function, and only gets shorter.
"""

import re
import sys
from collections import Counter, defaultdict
from multiprocessing import Pool
from pathlib import Path
from tempfile import TemporaryDirectory

BASELINE = "scripts/check/rust-bare-address.baseline"
HEADER = "# file, Rust function whose bare address it takes, how often (only lower)\n"
FN = re.compile(r'(?m)^([ \t]*)(?:pub(?:\([^)]*\))?[ \t]+)?(?:default[ \t]+|const[ \t]+|async[ \t]+)*((?:unsafe[ \t]+)?(?:extern[ \t]+"[^"]+"[ \t]+)?)fn[ \t]+(\w+)')
MACRO_FN = re.compile(r'\[\s*((?:unsafe\s+)?(?:extern\s+"[^"]+"\s*)?)\]\s*(?:pub\s+)?(?:unsafe\s+)?fn\s+(\w+)')
EXTERN = re.compile(r'extern "[^"]+"\s*\{')
CAST = re.compile(r'\bas\s+(?:\*(?:mut|const)\b|usize\b)')
TRANS = re.compile(r'\btransmute(?:::<[^;{}]*?>)?\(\s*((?:\w+::)*[a-z_]\w*)\s*(?:as\b[^,)]*)?\)')
NAME = re.compile(r'(?<![\w.:])((?:\w+::)*[a-z_]\w*)\s*$')
MACRO = re.compile(r'\b\w+!\s*(?:\w+\s*)?\{')
ENTRY = re.compile(r'#\[(?:\w+::)*pg_entry\b[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*$')
USE = re.compile(r'(?m)^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?use\s+([^;]+);')

def close(s, i):
    depth = 1
    while depth and i < len(s):
        depth += (s[i] == '{') - (s[i] == '}'); i += 1
    return i

def imports(tree):
    """name -> path of its module, for the names a `use` lists"""
    out, stack, path = {}, [], ''
    for tok in re.findall(r'[{},]|[^{},]+', re.sub(r'\s+', ' ', tree)):
        if tok == '{': stack.append(path)
        elif tok == '}': path = stack.pop() if stack else ''
        elif tok != ',':
            path = (stack[-1] if stack else '') + tok.strip()
            full, _, alias = path.partition(' as ')
            mod, _, name = full.rpartition('::')
            if name: out[alias or name] = (mod, name)
    return out

def read(path):
    s = re.sub(r'(?m)//.*$', lambda m: ' ' * len(m[0]), Path(path).read_text(encoding='utf-8'))
    line = lambda i: s.count('\n', 0, i) + 1
    blocks = [(m.start(), close(s, m.end())) for m in EXTERN.finditer(s)]
    made = [(m.start(), close(s, m.end())) for m in MACRO.finditer(s)]
    inside = lambda spans, i: any(a <= i < b for a, b in spans)
    kind = lambda m: 'c' if 'extern' in m[2] or inside(blocks, m.start()) or ENTRY.search(s, max(0, m.start() - 400), m.start()) else 'macro' if inside(made, m.start()) else 'rust'
    defs = [(m[3], kind(m), len(m[1].expandtabs(4)), line(m.start(3)), m.start()) for m in FN.finditer(s)]
    macro = [(m[2], 'c' if 'extern' in m[1] else 'macro', 0, line(m.start(2)), m.start()) for m in MACRO_FN.finditer(s)]
    uses, found = {}, []
    for m in USE.finditer(s): uses.update(imports(m[1]))
    spots = [(n[1], m.start() - len(n[0]) + n[0].index(n[1])) for m in CAST.finditer(s) if (n := NAME.search(s, max(0, m.start() - 200), m.start()))]
    for name, at in spots + [(m[1], m.start(1)) for m in TRANS.finditer(s)]:
        bare = '::' not in name
        if bare:
            start = max((d[4] for d in defs if d[4] <= at and d[2] == 0), default=0)
            body, n = s[start:at], re.escape(name)
            if re.search(rf'(?:\blet\b[^=;]*|\bfor\b[^{{;]*|\bfn\b[^{{]*|\bstatic\b\s*(?:mut\s+)?|\bconst\b\s*|[|(,]\s*(?:mut\s+|ref\s+)*|\{{[^{{}};]*)\b{n}\b\s*(?:[:=,|)\]@}}]|in\b)', body): continue
        found.append((name, line(at), uses.get(name) if bare else (name.rpartition('::')[0], name.rpartition('::')[2])))
    return path, [(d[0], d[1], d[2] == 0 or d[1] != 'rust', d[3]) for d in defs + macro], found

def matches(module, path):
    parts = [p for p in module.split('::') if p not in ('crate', 'super', 'self')]
    return not parts or parts[-1] in re.split(r'[/.]', path) or parts[-1].replace('_', '-') in path.split('/')


def bare_addresses(tree, paths):
    """(path, line, function, where it is defined) of each Rust function whose bare address is taken."""
    with Pool(4) as pool:
        files = pool.map(read, [str(tree / p) for p in paths], 32)
    root = f"{tree}/"
    crate = lambda path: path.removeprefix(root).removeprefix("rust/crates/").split("/")[0]
    known = defaultdict(list)
    for path, defs, _ in files:
        for name, kind, visible, line in defs:
            if visible:
                known[name].append((path, kind, line))
    out = []
    for path, _, found in files:
        for name, line, origin in found:
            module, own = origin or (None, name)
            defs = known.get(own, [])
            if module is None:
                near = [d for d in defs if d[0] == path] or [d for d in defs if crate(d[0]) == crate(path)]
            else:
                near = [d for d in defs if matches(module, d[0])]
            if near and all(kind == "rust" for _, kind, _ in near):
                out.append((path.removeprefix(root), line, own, f"{near[0][0].removeprefix(root)}:{near[0][2]}"))
    return sorted(out)


def check_bare_addresses(tree, paths, update):
    path = tree / BASELINE
    rows = path.read_text(encoding="utf-8").splitlines() if path.exists() else []
    limits = {(file, name): int(n) for file, name, n in (row.split("\t") for row in rows if not row.startswith("#"))}
    found = bare_addresses(tree, paths)
    counts, ok = Counter((file, name) for file, _, name, _ in found), True
    for file, line, name, where in found:
        if counts[file, name] > limits.get((file, name), 0):
            print(f"{file}:{line}: bare address of {name}, a Rust function ({where}): the caller uses the C convention. "
                  "Call it directly with its types", file=sys.stderr)
            ok = False
    if ok and counts != limits:
        if update:
            path.write_text("".join([HEADER, *(f"{file}\t{name}\t{n}\n" for (file, name), n in sorted(counts.items()))]), encoding="utf-8")
        else:
            print("Fewer bare addresses of Rust functions: lower the baseline with --update-baseline.", file=sys.stderr)
            ok = False
    return ok


SELFTEST = """use crate::exports::{as_entry, as_c, as_result};
fn call(f: *mut Node) -> *mut Node { f }
fn direct(as_local: *mut Node) -> *const () { as_local as *const () }
fn good() { call(as_c as *mut Node); call(as_entry as *mut Node); call(crate::hooks::good as *mut Node); as_result(); }
"""


def selftest_bare_addresses():
    with TemporaryDirectory() as tmp:
        selftest_in(Path(tmp))


def selftest_in(tree):
    crate = tree / "rust/crates/bare/src"
    crate.mkdir(parents=True)
    paths = ["rust/crates/bare/src/exports.rs", "rust/crates/bare/src/user.rs"]
    (tree / paths[0]).write_text("pub fn as_result() -> Result<*mut Node, Error> { Ok(null_mut()) }\npub fn as_local() {}\n"
                                 "pub unsafe extern \"C\" fn as_c() {}\n#[pg_entry]\npub fn as_entry() -> Result<(), Error> { Ok(()) }\n")
    lines = lambda text: [line for _, line, _, _ in ((tree / paths[1]).write_text(text), bare_addresses(tree, paths))[1]]
    assert lines(SELFTEST) == [], "selftest: a C function, an entry and a local variable are no findings"
    assert lines(SELFTEST + "fn bad() { let f = if x { as_result as *mut Node } else { as_c as *mut Node }; }\n") == [5], "selftest: cast of a Rust function"
    assert lines(SELFTEST + "fn bad() { let f: Callback = transmute(as_result); }\n") == [5], "selftest: transmuted Rust function"
