#!/usr/bin/env python3
"""PostgreSQL is declared in one place, rust/crates/sift-pg-sys: no other crate of the PostgreSQL extension declares a function, a variable, a type or a constant of it again.

  pg-own.py              exit 1 when a name is declared more often outside sift-pg-sys than pg-own.tsv says
  pg-own.py --lower      writes the lower counts to pg-own.tsv; it never raises one
  pg-own.py --selftest

function: an item of an `extern` block that is neither of our own C code, of a compression library (OWN) nor of the C library (LIBC). type: a #[repr(C)] type named like one of the bindings, also
behind an affix (AFFIX) or without its last `Data`; the layouts of our own structs do not count. constant: a `const` with such a name, also behind a prefix (SIFT_PG_, PG_, SIFT_, HOST_),
in a crate that depends on sift-pg-sys or sift-pg-base: the others are built without PostgreSQL and keep constants of their own.

A function that is still declared by hand must take as many arguments as the bindings of each major say, and its arguments and its result must have the same width and register class.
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
WIDTH = {"c_void": 0, "bool": 1, "u8": 1, "i8": 1, "c_char": 1, "u16": 2, "i16": 2, "c_short": 2, "u32": 4, "i32": 4, "c_int": 4, "c_uint": 4, "u64": 8, "i64": 8, "usize": 8, "isize": 8,
         "c_long": 8, "c_ulong": 8, "Datum": 8, "f32": "float", "f64": "double"}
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


def parts(text):
    """The parts between the commas that no bracket encloses."""
    out, depth = [""], 0
    for char in text.replace("->", "\0"):
        depth += (char in "([<") - (char in ")]>")
        out[-1] += char if char != "," or depth else ""
        if char == "," and not depth:
            out.append("")
    return [part.strip() for part in out if part.strip()]


def signatures(text):
    """{name: [type of each argument, type of the result]} of the functions declared in a text; without a result the last is "()"."""
    found = {}
    for match in re.finditer(r"\bfn (\w+)\(", text):
        end = depth = 1
        while depth and match.end() + end - 1 < len(text):
            depth += {"(": 1, ")": -1}.get(text[match.end() + end - 1], 0)
            end += 1
        arguments = parts(text[match.end():match.end() + end - 2])
        result = re.match(r"\s*->\s*([^;{]+)", text[match.end() + end - 1:])
        found[match[1]] = [argument.partition(":")[2].strip() or argument for argument in arguments] + [result[1].strip() if result else "()"]
    return found


def width(kind, aliases):
    """The bytes of a number or pointer, "float" or "double" for one that has a register of its own, None for a type this does not know."""
    for _ in range(9):
        if kind.startswith(("*", "&", "Option<", "::core::option::Option<", "unsafe extern", "extern")):
            return 8
        kind = kind.rsplit("::", 1)[-1]
        if kind in WIDTH or kind not in aliases:
            return WIDTH.get(kind)
        kind = aliases[kind].strip()
    return None


def misdeclared(text, majors):
    """The functions of one file whose arguments or result the bindings of a major declare with another width."""
    wrong = {}
    for block in BLOCK.findall(NOISE.sub(" ", text)):
        links = {name: link or name for link, name in LINKED.findall(block)}
        for name, ours in signatures(block).items():
            for major, (declared_there, aliases) in majors.items():
                theirs = declared_there.get(links.get(name))
                if not theirs or "..." in theirs:
                    continue
                pairs = [(a, b) for a, b in zip(ours, theirs) if None not in (x := width(a, aliases), y := width(b, aliases)) and x != y]
                if len(ours) != len(theirs) or pairs:
                    wrong[links[name]] = f"PostgreSQL {major} has {theirs}, not {ours}"
    return wrong


def mismatches(root):
    majors = {}
    for path in sorted((root / "rust/crates/sift-pg-sys/bindings").glob("pg*.rs")):
        text = path.read_text()
        majors[path.stem[2:]] = signatures(text), dict(re.findall(r"^pub type (\w+) = ([^;]+);", text, re.M) + re.findall(r"^pub struct (\w+)\(pub ([^)]+)\);", text, re.M))
    found = []
    for path in sorted((root / "rust/crates").glob("*/src/**/*.rs")):
        if "sift-pg-sys" not in path.parts and 'extern "C' in (text := path.read_text()):
            found += [f"{path.relative_to(root)}: {name}: {why}: use sift_pg_sys::pg::{name}, whose signature comes from the headers" for name, why in misdeclared(text, majors).items()]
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
    majors = {"18": (signatures("pub fn check(a: Oid, mode: AclMode, f: ::core::option::Option<unsafe extern \"C-unwind\" fn(a: Oid) -> bool>) -> Kind;\npub fn cost(rows: f64);"),
                     {"Oid": "::core::ffi::c_uint", "AclMode": "uint64", "uint64": "u64", "Kind": "::core::ffi::c_uint"})}
    for source, bad in {
        "fn check(a: u32, mode: u64, f: unsafe extern \"C\" fn(u32, u8) -> bool) -> i32;": [],
        "fn check(a: u32, mode: u32, f: *mut c_void) -> i32;": ["check"],
        "fn check(a: u32, mode: u64) -> i32;": ["check"],
        '#[link_name = "cost"]\n    fn price(rows: u64);': ["cost"],
        "fn check(a: Unknown, mode: usize, f: *const u8) -> c_int;\n    fn sift_x(a: u8);": [],
    }.items():
        got = misdeclared('unsafe extern "C" {\n    ' + source + "\n}", majors)
        assert list(got) == bad, (source, got)
    one = collections.Counter({("function", "palloc"): 1})
    assert grown(one, collections.Counter()) and not grown(one, one) and not grown(collections.Counter(), one)


def main():
    if "--selftest" in sys.argv:
        return selftest()
    found = count(ROOT)
    allowed = read()
    if "--lower" in sys.argv:
        return write(collections.Counter({row: min(n, found[row]) for row, n in allowed.items()}))
    wrong = grown(found, allowed) + mismatches(ROOT)
    print("\n".join(wrong) or f"pg-own: {sum(found.values())} declarations of PostgreSQL left outside sift-pg-sys", file=sys.stderr if wrong else sys.stdout)
    sys.exit(bool(wrong))


main()
