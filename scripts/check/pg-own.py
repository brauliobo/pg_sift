#!/usr/bin/env python3
"""PostgreSQL is declared in one place, rust/crates/sift-pg-sys: no other crate of the PostgreSQL extension declares a function, a variable, a type or a constant of it again.

  pg-own.py              exit 1 when a name is declared more often outside sift-pg-sys than pg-own.tsv says
  pg-own.py --lower      writes the lower counts to pg-own.tsv; it never raises one
  pg-own.py --selftest

function: an item of an `extern` block that is neither of our own C code, of a compression library (OWN) nor of the C library (LIBC). type: a #[repr(C)] type named like one of the bindings, also
behind an affix (AFFIX) or without its last `Data`; the layouts of our own structs do not count. constant: a `const` with such a name, also behind a prefix (SIFT_PG_, PG_, SIFT_, HOST_),
in a crate that depends on sift-pg-sys or sift-pg-base: the others are built without PostgreSQL and keep constants of their own.
"""
import collections
import re
import sys
import tempfile
from pathlib import Path

sys.path[:0] = [str(Path(__file__).resolve().parents[2] / "bench/steps")]
import tmpfs  # noqa: E402,F401  (tempfile on tmpfs)

ROOT = Path(__file__).resolve().parents[2]
LIST = Path(__file__).with_suffix(".tsv")
OWN = re.compile(r"_?(?:sift|bm25\w?|f1\w?|f2\w?|SIFT|BM25|Bm25|Sift|rs|pdl|scope|two|st|cm)_|(?:ZSTD|ZDICT|LZ4)_")
LIBC = set("clock_gettime dlclose dlerror dlopen dlsym flock fma futimens getauxval getpid getrusage gettid kill ldexp mallinfo2 malloc_trim pthread_atfork "
           "pthread_main_np pthread_sigmask qsort sigdelset sigfillset attribute_info".split())
NOISE = re.compile(r'//[^\n]*|/\*.*?\*/', re.S)
BLOCK = re.compile(r'\bextern "C(?:-unwind)?" \{(.*?)\n\s*\}', re.S)
LINKED = re.compile(r'(?:#\[link_name = "(\w+)"\]\s*)?(?:pub(?:\([^)]*\))? )?(?:safe |unsafe )?(?:fn|(?<!\x27)static(?: mut)?) (\w+)')
TYPE = re.compile(r"#\[repr\(C[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))? )?(?:struct|union) (\w+)")
CONST = re.compile(r"\bconst (\w+)\s*:")
PREFIX = re.compile(r"(?:SIFT_PG_|PG_|SIFT_|HOST_)(?=\w)")
AFFIX = re.compile(r"^(?:C|Pg|CPg)(?=[A-Z])|(?:Head|Prefix|View|Rs|C)$")
WHY = {
    "function": "use sift_pg_sys::pg::{0}",
    "type": "use sift_pg_sys::pg::{0}, which has its fields",
    "constant": "use the constant of sift_pg_sys::pg",
}


def names(bindings):
    """The types, by their plain spelling, and the constants that the bindings declare."""
    types, constants = set(), set()
    for text in bindings:
        types |= set(re.findall(r"^pub (?:struct|union) (\w+)", text, re.M)) | set(re.findall(r"\w+", "".join(re.findall(r"^opaque!\((.*?)\);", text, re.M | re.S))))
        constants |= set(re.findall(r"^\s*pub const (\w+)\s*:", text, re.M))
    return {plain(name): name for name in types}, constants


def plain(name):
    return name.replace("_", "").lower()


def mirrored(name, types):
    """The type of the bindings that a type of ours is named after."""
    bare = AFFIX.sub("", name)
    return types.get(plain(name)) or bare != name and (types.get(plain(bare)) or types.get(plain(bare) + "data"))


def declared(text, types, constants):
    """[(kind, name)] of the declarations of one file."""
    text = NOISE.sub(" ", text)
    found = [("function", link or name) for block in BLOCK.findall(text) for link, name in LINKED.findall(block)]
    found = [row for row in found if not OWN.match(row[1]) and row[1] not in LIBC]
    found += [("type", mirrored(name, types)) for name in TYPE.findall(text) if mirrored(name, types)]
    found += [("constant", name) for name in CONST.findall(text) if name in constants or PREFIX.sub("", name, count=1) in constants]
    return found


def count(root):
    crates = root / "rust/crates"
    known = names(path.read_text() for path in sorted((crates / "sift-pg-sys/bindings").glob("pg*.rs")))
    found = collections.Counter()
    for crate in crates.iterdir():
        if crate.name in ("sift-pg-sys", "sift-mariadb", "sift-sqlite") or not (crate / "Cargo.toml").exists():
            continue
        linked = re.search(r"^sift-pg-(?:sys|base)\b", (crate / "Cargo.toml").read_text(), re.M)
        for path in crate.glob("src/**/*.rs"):
            found.update(row for row in declared(path.read_text(), *known) if linked or row[0] != "constant")
    return found


def grown(found, allowed):
    return [f"{kind} {name}: declared {n} times outside sift-pg-sys, {allowed[kind, name]} allowed: {WHY[kind].format(name)}" for (kind, name), n in sorted(found.items()) if n > allowed[kind, name]]


def read():
    rows = (line.split("\t") for line in LIST.read_text().splitlines()[1:])
    return collections.Counter({(kind, name): int(n) for kind, name, n in rows})


def write(rows):
    LIST.write_text("kind\tname\tcount\n" + "".join(f"{kind}\t{name}\t{n}\n" for (kind, name), n in sorted(rows.items()) if n))


def selftest():
    known = {"relationdata": "RelationData", "reloptparseelt": "relopt_parse_elt"}, {"RELKIND_INDEX", "NoLock"}
    cases = {
        'unsafe extern "C" {\n    pub fn palloc(n: usize) -> *mut u8;\n    pub fn sift_x();\n}': [("function", "palloc")],
        'unsafe extern "C-unwind" {\n    #[link_name = "pfree"]\n    fn release(p: *mut u8);\n    static mut work_mem: i32;\n}': [("function", "pfree"), ("function", "work_mem")],
        'pub extern "C" fn mine() {}': [],
        'unsafe extern "C" {\n    safe fn sift_ops() -> &\'static RelationData;\n}': [],
        "#[repr(C)]\n#[derive(Debug)]\npub struct RelationData {\n    _p: [u8; 0],\n}": [("type", "RelationData")],
        "#[repr(C)]\nstruct CRelationHead {\n    rows: f64,\n}\n#[repr(C)]\nstruct PgReloptParseElt(u8);": [("type", "RelationData"), ("type", "relopt_parse_elt")],
        "#[repr(C)]\nstruct Relation {\n    _pad: [u8; 48],\n}": [],
        "pub struct Plain {\n    _pad: u8,\n}": [],
        "const NoLock: i32 = 0;\nconst SIFT_RELKIND_INDEX: u8 = 105;\nconst OTHER: u8 = 1; // const NoLock: i32": [("constant", "NoLock"), ("constant", "SIFT_RELKIND_INDEX")],
    }
    for text, want in cases.items():
        got = declared(text, *known)
        assert got == want, (text, got, want)
    with tempfile.TemporaryDirectory() as root:
        source = 'const NoLock: i32 = 0;\nunsafe extern "C" {\n    fn palloc();\n}'
        files = {"sift-pg-sys/bindings/pg18.rs": "pub const NoLock: i32 = 0;", "a/Cargo.toml": "[dependencies]\nsift-pg-base.workspace = true", "b/Cargo.toml": "[dependencies]", "a/src/x.rs": source, "b/src/x.rs": source}
        for name, text in files.items():
            path = Path(root, "rust/crates", name)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        assert count(Path(root)) == {("constant", "NoLock"): 1, ("function", "palloc"): 2}, count(Path(root))
    one = collections.Counter({("function", "palloc"): 1})
    assert grown(one, collections.Counter()) and not grown(one, one) and not grown(collections.Counter(), one)


def main():
    if "--selftest" in sys.argv:
        return selftest()
    found = count(ROOT)
    allowed = read()
    if "--lower" in sys.argv:
        return write(collections.Counter({row: min(n, found[row]) for row, n in allowed.items()}))
    wrong = grown(found, allowed)
    print("\n".join(wrong) or f"pg-own: {sum(found.values())} declarations of PostgreSQL left outside sift-pg-sys", file=sys.stderr if wrong else sys.stdout)
    sys.exit(bool(wrong))


main()
