#!/usr/bin/env python3
"""The PostgreSQL declarations of rust/crates/sift-pg-sys/bindings, generated from the server headers.

    pg-bindings.py INCLUDEDIR...           writes pgNN.rs and pgNN_check.h for the major of each directory (pg_config --includedir-server of its first release)
    pg-bindings.py --check INCLUDEDIR...   exit 1 when a checked-in file differs from what the headers give

The output is checked in for each major version: a package build needs neither bindgen, libclang nor a network, and a change of a header shows up as a diff to review.
allow.txt names what is generated: functions, variables, types, constants (macros and enumerators), one for each line. headers.h names the headers.
safe.txt names the functions that are declared `safe`, and those that were looked at and are not.
guarded.txt names the functions that sift-pg-base calls through a guard, as safe functions that return a Result.
A type is written with its fields when allow.txt names it or such a type holds it by value; one that is only pointed to is opaque and nothing of it is checked.
Nothing of the C library is generated: its declarations differ between libraries. The three integer types of it that PostgreSQL uses by value are written by hand and their size is checked.
The headers are those of the first release of a major (17.0, 18.0, 19.0): a minor release adds fields and names but moves none, so what is written here holds in all of them.
Before 19 the functions of the system caches and LockBuffer take an int; here they take the SysCacheIdentifier and BufferLockMode of 19, which have the same representation.
pgNN_check.h is compiled into the library (postgres/shim.c): the build fails when a size, an offset, an enumerator or a constant differs in the headers it is built against.
Every function and callback is "C-unwind": an error of the server leaves by a jump, and the entries of the library have that type.
The headers are read for x86_64 and for aarch64: a layout that differs is written for each, any other difference stops the run.
Needs bindgen, clang and rustfmt: the Rust files are written in the layout of rustfmt.toml, which scripts/check/rust-format.sh checks.
"""
import argparse
import os
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DIR = ROOT / "rust/crates/sift-pg-sys/bindings"
ARCHES = {"x86_64": "defined(__x86_64__)", "aarch64": "defined(__aarch64__)"}
KEYWORDS = "abstract|as|async|await|become|box|crate|do|dyn|final|fn|gen|impl|in|let|loop|macro|match|mod|move|mut|override|priv|proc|pub|ref|self|str|super|trait|try|type|unsafe|unsized|use|virtual|where|yield"
OID_NAMES = re.compile(r"(?:InvalidOid|FirstNormalObjectId|F_\w+|\w+OID|\w*(?:RelationId|IndexId|Operator|_OID|_FAM|_OPS_OID|COLLATION_OID))$")
CONST_TYPES = {
    "c_int": "i32", "c_uint": "u32", "c_long": "i64", "c_ulong": "u64", "c_llong": "i64", "c_ulonglong": "u64",
    "c_short": "i16", "c_ushort": "u16", "c_schar": "i8", "c_uchar": "u8", "bool": "bool", "f64": "f64",
}
C_GENERIC = (
    "int:\"c_int\",unsigned:\"c_uint\",long:\"c_long\",unsigned long:\"c_ulong\",long long:\"c_llong\",unsigned long long:\"c_ulonglong\","
    "short:\"c_short\",unsigned short:\"c_ushort\",signed char:\"c_schar\",unsigned char:\"c_uchar\",_Bool:\"bool\",double:\"f64\""
)

# Lists whose cells are not nodes. The headers do not say it; a testing library compares the tag of every list with this.
CELLS = {
    "ints": "GroupingFunc.refs GroupingFunc.cols SubPlan.paramIds SubPlan.setParam SubPlan.parParam RangeTblEntry.joinleftcols RangeTblEntry.joinrightcols RangeTblEntry.coltypmods "
            "RangeTblFunction.funccoltypmods SetOperationStmt.colTypmods CommonTableExpr.ctecoltypmods TableFunc.coltypmods PlannedStmt.resultRelations ModifyTable.resultRelations "
            "ModifyTablePath.resultRelations IndexClause.indexcols GroupingSetData.set PlannerInfo.cte_plan_ids",
    "oids": "Aggref.aggargtypes RowCompareExpr.opnos RowCompareExpr.opfamilies RowCompareExpr.inputcollids RangeTblEntry.coltypes RangeTblEntry.colcollations RangeTblFunction.funccoltypes "
            "RangeTblFunction.funccolcollations SetOperationStmt.colTypes SetOperationStmt.colCollations CommonTableExpr.ctecoltypes CommonTableExpr.ctecolcollations TableFunc.coltypes "
            "TableFunc.colcollations PlannedStmt.relationOids PlannerGlobal.relationOids EquivalenceClass.ec_opfamilies RestrictInfo.mergeopfamilies HashJoin.hashoperators HashJoin.hashcollations",
    "cells": "GroupingSet.content CustomPath.custom_private CustomScan.custom_private",
}
CELL_KIND = {field: kind for kind, fields in CELLS.items() for field in fields.split()}
# The structs that begin other nodes, and the members under which a node can hold them.
FAMILIES = {
    "Expr": "xpr", "Plan": "plan scan.plan join.plan sort.plan", "Scan": "scan", "Join": "join",
    "Path": "path jpath.path spath.path", "JoinPath": "jpath",
    "PlanState": "ps ss.ps js.ps", "ScanState": "ss", "JoinState": "js",
}


def run(args, **kw):
    done = subprocess.run([str(a) for a in args], capture_output=True, text=True, **kw)
    if done.returncode:
        sys.exit(f"pg-bindings: {args[0]} failed\n{done.stderr[-4000:]}")
    return done.stdout


class Headers:
    def __init__(self, include, work):
        self.flags = ["-isystem", str(include), "-D_GNU_SOURCE", "-ferror-limit=0", "-w"]
        self.header = DIR / "headers.h"
        self.work = Path(work)
        config = (Path(include) / "pg_config.h").read_text()
        self.major, minor = divmod(int(re.search(r"#define PG_VERSION_NUM (\d+)", config)[1]), 10000)
        if minor:
            sys.exit(f"pg-bindings: {include} is release {self.major}.{minor}: generate from {self.major}.0, which has only what every minor release has")
        self.include = Path(include).resolve()
        text = "".join(path.read_text(errors="replace") for path in sorted(Path(include).rglob("*.h")))
        before, after = r"^pg_noreturn extern void (\w+)\(", r"^extern void (\w+)\([^;]*\)\s*pg_attribute_noreturn\(\)"
        self.noreturn = set(re.findall(before, text, re.M)) | set(re.findall(after, text, re.M))
        self.macros = dict(re.findall(r"^#define (\w+) (.+)$", run(["clang", "-dM", "-E", self.header, *self.flags]), re.M))

    def libc(self, target):
        """The headers read for the target that are not of PostgreSQL."""
        read = run(["clang", target, "-M", self.header, *self.flags]).replace("\\\n", " ").split()[2:]
        return [path for path in read if not Path(path).resolve().is_relative_to(self.include)]

    def accepted(self, statements):
        """The keys of {key: C declaration} that compile."""
        keys = list(statements)
        source = self.work / f"probe{self.major}.c"
        source.write_text(f'#include "{self.header}"\n#line 1 "probe"\n' + "".join(statements[k] + "\n" for k in keys))
        done = subprocess.run(["clang", "-fsyntax-only", source, *self.flags], capture_output=True, text=True)
        bad = {int(n) for n in re.findall(r"^probe:(\d+):\d+: error", done.stderr, re.M)}
        return [k for i, k in enumerate(keys, 1) if i not in bad]

    def values(self, names):
        """{name: (type, value)} of the names that are arithmetic constants."""
        names = self.accepted({n: f"static const double v_{n} = {n};" for n in names})
        source = self.work / f"values{self.major}.c"
        shown = f'_Generic((n), {C_GENERIC}, default: "?"), _Generic((n), double: (n), default: (long long) (n))'
        rows = "".join(f'V("{n}", {n});\n' for n in names)
        source.write_text(
            f'#include "{self.header}"\n#undef printf\n#include <stdio.h>\n'
            f'#define V(s, n) printf(_Generic((n), double: "%s %s %.17g\\n", default: "%s %s %lld\\n"), s, {shown})\n'
            f"int main(void) {{\n{rows}return 0; }}\n"
        )
        binary = self.work / f"values{self.major}"
        run(["clang", source, "-o", binary, *self.flags])
        return {n: (t, v) for n, t, v in (line.split() for line in run([binary]).splitlines()) if t != "?"}


def allowed():
    lines = [line.split("#")[0].strip() for line in (DIR / "allow.txt").read_text().splitlines()]
    return {line for line in lines if line}


PLAIN = {"TransactionId", "TimestampTz", "Oid", "AttrNumber", "bool", "f64", "::core::ffi::c_int"}


def plain_functions(file, text, major):
    """The arguments and the result of each function that the file lists; every argument must be a plain value."""
    found = {}
    for line in (DIR / file).read_text().splitlines():
        name, _, reason = line.removeprefix("-").partition(" ")
        if not name or name == "#":
            continue
        m = re.search(rf"pub fn {name}\(([^)]*)\)([^;]*);", text)
        if not m or line.startswith("-") != bool(reason):
            sys.exit(f"pg-bindings: {file}: {line}: PostgreSQL {major} has no such declaration, or only a refused name has a reason, and it needs one")
        args = " ".join(m[1].split()).rstrip(",")
        if not reason and ("!" in m[2] or set(re.findall(r": ([^,]+)", args)) - PLAIN):
            sys.exit(f"pg-bindings: {file}: {name}: PostgreSQL {major}: it takes more than plain values, or never returns")
        if not reason:
            found[name] = args, m[2]
    return found


def declare_safe(text, major):
    """The declarations with the functions of safe.txt declared `safe`."""
    for name in plain_functions("safe.txt", text, major):
        text = text.replace(f"pub fn {name}(", f"pub safe fn {name}(")
    return text


def guarded(text, major):
    """What sift-pg-base makes the functions of guarded.txt from."""
    functions = plain_functions("guarded.txt", text, major)
    for name, (_, result) in functions.items():
        if result.removeprefix(" -> ") not in PLAIN | {"RegProcedure"}:
            sys.exit(f"pg-bindings: guarded.txt: {name}: PostgreSQL {major}: it does not return a plain value")
    ours = lambda types: re.sub(r"(?<![\w:])(Oid|TransactionId|TimestampTz|AttrNumber|RegProcedure)\b", r"$crate::pg::\1", types)
    return call_with("guarded_functions", "\n".join(f"fn {n}({ours(a)}){ours(r)};" for n, (a, r) in functions.items()))


def call_with(name, body):
    return f"#[macro_export]\nmacro_rules! {name} {{ ($go:ident) => {{ $go! {{\n{body}\n}} }}; }}"


def bindgen(headers, allow, target):
    regex = "|".join(sorted(allow))
    target = f"--target={target}-linux-gnu"
    return run([
        "bindgen", headers.header, "--allowlist-function", regex, "--allowlist-var", regex, "--allowlist-type", regex,
        "--default-enum-style", "newtype", "--enable-function-attribute-detection", "--no-doc-comments", "--use-core",
        *(arg for path in headers.libc(target) for arg in ("--blocklist-file", re.escape(path))), "--blocklist-type", ".*va_list.*", "--merge-extern-blocks", "--blocklist-function", ".*_va|.*VA|.*valist|v.*printf",
        "--rust-target", "1.90", "--rust-edition", "2024", "--disable-header-comment", "--rustfmt-configuration-file", "/dev/null", "--", target, *headers.flags,
    ])


PREAMBLE = """use super::Datum;
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
pub type slock_t = u8;
#[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
pub type slock_t = i32;
pub type pid_t = i32;
pub type off_t = i64;
pub type sig_atomic_t = i32;
pub type locale_t = *mut ::core::ffi::c_void;
#[repr(C)]
pub struct sigjmp_buf {
    _size_of_the_platform: [u8; 0],
}
macro_rules! layout {
    ($ty:ident, $size:expr, $align:expr, [$($field:ident $at:expr),*]) => {
        const _: () = assert!(size_of::<$ty>() == $size && align_of::<$ty>() == $align $(&& core::mem::offset_of!($ty, $field) == $at)*);
    };
}
macro_rules! opaque {
    ($($ty:ident),*) => { $(#[repr(C)] pub struct $ty { _private: [u8; 0] })* };
}
macro_rules! nodes {
    ($($node:ident $tag:ident),*) => { $(unsafe impl super::TaggedNode for $node { const TAG: NodeTag = NodeTag::$tag; })* };
}"""

PREAMBLE_TYPES = re.compile(r"^pub type (?:Datum|slock_t|sigjmp_buf) = .*;\n", re.M)

LAYOUT = re.compile(r"#\[allow\(clippy::unnecessary_operation, clippy::identity_op\)\]\nconst _: \(\) = \{\n(.*?)\n\};\n", re.S)
FACT = re.compile(r'\[\s*"(Size|Alignment|Offset)[^:"]*?(?: of field: | of )(\w+)(?:::(\w+))?",?\s*\]\s*\[.*?-\s*(\d+)usize,?\s*\]', re.S)


def layouts(text):
    """The bindings without bindgen's layout tests, and [(type, size, align, [(field, offset)])]."""
    found = []
    for block in LAYOUT.finditer(text):
        size = align = None
        fields = []
        for kind, name, field, value in FACT.findall(block[1]):
            if kind == "Size":
                owner, size = name, value
            elif kind == "Alignment":
                align = value
            else:
                fields.append((field, value))
        found.append((owner, size, align, fields))
    return LAYOUT.sub("", text), found


ITEM = re.compile(r"(?:^#.*\n)*^(?!where)\w.*\n(?:^(?:where|[ {})>\]]).*\n|^\n)*", re.M)
NAME = re.compile(r"\b(?:pub (?:struct|union|type) |for |impl(?:<[^>]*>)? )(\w+)")
TARGET = re.compile(r"\*(?:mut|const) (\w+)")
WRITTEN = {"Datum", "slock_t", "sigjmp_buf", "pid_t", "off_t", "sig_atomic_t", "locale_t", "T", "Self", "c_void", "c_char", "c_uchar", "c_short", "c_ushort", "c_int", "c_uint", "c_long", "c_ulong", "bool", "u8", "u16", "u32", "u64", "i8", "i16", "i32", "i64", "f32", "f64", "usize", "isize"}


def cut(text, allow):
    """The bindings without the types no wanted declaration holds, and the names of the types that are complete."""
    items = ITEM.findall(re.sub(r"^ *#\[doc = .*\n", "", text, flags=re.M))
    linked = "".join(item for item in items if item.startswith("unsafe extern"))
    items = [item for item in items if not item.startswith("unsafe extern") and NAME.search(item)]
    named = {}
    for item in items:
        named.setdefault(NAME.search(item)[1], []).append(item)
    complete, pointed, todo = set(), set(), [n for n in named if n in allow]
    held = lambda body: (set(re.findall(r"\b\w+\b", TARGET.sub("", re.sub(r"\b\w+ ?:(?!:)", "", body)))), set(TARGET.findall(body)))
    values, pointers = held(linked)
    todo += values & named.keys()
    pointed |= pointers
    while todo or (todo := [n for n in pointed - complete if n in named and "pub type " in named[n][0]]):
        name = todo.pop()
        if name in complete:
            continue
        complete.add(name)
        body = named[name][0]
        values, pointers = held(body[NAME.search(body).end():])
        todo += values & named.keys()
        pointed |= pointers
    kept = [enumerators(item, allow, complete) for item in items if NAME.search(item)[1] in complete]
    return "".join(kept) + linked, sorted(pointed - complete - WRITTEN), complete


def enumerators(item, allow, complete):
    if not re.match(r"impl \w+ \{\n    pub const", item):
        return item
    wanted = lambda name: name in allow or name.startswith("T_") and name[2:] in complete
    return re.sub(r"    pub const (\w+): \w+ = \w+\([^;]*;\n", lambda m: m[0] if wanted(m[1]) else "", item)


def const_line(name, kind, value, spelling):
    macro_type = CONST_TYPES[kind]
    if spelling.startswith("'"):
        macro_type = "::core::ffi::c_char"
    if OID_NAMES.match(name):
        macro_type = "Oid"
    if macro_type == "f64" and "." not in value and "e" not in value:
        value += ".0"
    if macro_type == "u64" and value.startswith("-"):
        value = str(int(value) + 2**64)
    if macro_type == "bool":
        value = "true" if value == "1" else "false"
    return f"pub const {name}: {macro_type} = {value};"


def c_names(headers, names):
    spelled = {}
    for form in ("{}", "struct {}", "union {}"):
        rest = [n for n in names if n not in spelled]
        spelled.update({n: form.format(n) for n in headers.accepted({n: f"static char s_{n}[sizeof({form.format(n)})];" for n in rest})})
    return spelled


def generate(include, work):
    headers = Headers(include, work)
    allow = allowed()
    with ThreadPoolExecutor() as pool:
        (text, types), (other_text, other_types) = pool.map(lambda arch: layouts(bindgen(headers, allow, arch)), ARCHES)
    text, other_text = (PREAMBLE_TYPES.sub("", t) for t in (text, other_text))
    (text, opaque, complete), other = cut(text, allow), cut(other_text, allow)
    if (text, opaque, complete) != other:
        sys.exit(f"pg-bindings: PostgreSQL {headers.major}: the declarations of {' and '.join(ARCHES)} differ")
    text = re.sub(r"^pub const \w+: (?:u8|u32|i32|f64|u64|i64|&\w* ?\[u8; \d+\]|&::core::ffi::CStr) =[^;]*;\n", "", text, flags=re.M)
    text = re.sub(r"(pub fn (\w+)\([^;]*?\));", lambda m: f"{m[1]} -> !;" if m[2] in headers.noreturn else m[0], text)
    text = text.replace('extern "C"', 'extern "C-unwind"')
    text = re.sub(r"\b(cache[iI]d): ::core::ffi::c_int", r"\1: SysCacheIdentifier", text)
    text = text.replace("fn LockBuffer(buffer: Buffer, mode: ::core::ffi::c_int)", "fn LockBuffer(buffer: Buffer, mode: super::BufferLockMode)")
    types, other_types = ([t for t in facts if t[0] in complete] for facts in (types, other_types))
    declared = set(re.findall(r"\bpub (?:fn|static mut|static|type|struct|union) (\w+)", text))
    enums = re.findall(r"^impl (\w+) \{\n((?:    pub const \w+: \w+ = \w+\(\s*-?\d+,?\s*\);\n)+)\}", text, re.M)
    enumerators = [(n, v) for _, body in enums for n, v in re.findall(r"pub const (\w+): \w+ = \w+\(\s*(-?\d+)", body)]
    constants = headers.values(sorted(allow - declared - {n for n, _ in enumerators}))
    names = c_names(headers, [t[0] for t in types if "__bindgen" not in t[0]])

    text = declare_safe(text, headers.major)
    text = re.sub(r"pub fn (CreateTemplateTupleDesc|TupleDescFinalize)\(", r"pub(super) fn \1(", text)
    rust = [f"// @generated by scripts/build/pg-bindings.py from the PostgreSQL {headers.major} headers. Do not edit.", PREAMBLE, f"opaque!({', '.join(opaque)});", text.strip(), ""]
    rust += [const_line(n, *constants[n], headers.macros.get(n, "")) for n in sorted(constants)]
    for fact, other in zip(types, other_types, strict=True):
        if fact == other:
            rust.append(layout_line(*fact))
        else:
            rust += [f'#[cfg(target_arch = "{arch}")]\n{layout_line(*of_arch)}' for arch, of_arch in zip(ARCHES, (fact, other))]
    structs = set(re.findall(r"\bpub struct (\w+)", text))
    nodes = [n[2:] for n, _ in enumerators if n.startswith("T_") and n[2:] in structs]
    rust += [f"nodes!({', '.join(f'{n} T_{n}' for n in nodes)});", *node_access(headers, text, nodes), guarded(text, headers.major)]
    check = [f"/* @generated by scripts/build/pg-bindings.py from the PostgreSQL {headers.major} headers. Do not edit. */"]
    check += ["SIZE(pid_t, 4)", "SIZE(off_t, 8)", "SIZE(sig_atomic_t, 4)"]
    for fact, other in zip(types, other_types):
        if fact[0] in names and fact == other:
            check += layout_checks(names, *fact)
        elif fact[0] in names:
            for arch, of_arch in zip(ARCHES.values(), (fact, other)):
                check += [f"#if {arch}", *layout_checks(names, *of_arch), "#endif"]
    check += [f"VALUE({n}, {v})" for n, v in enumerators if not n.startswith("_")]
    for name in sorted(constants):
        if constants[name][0] != "f64":
            value = f"VALUE({name}, {const_c(*constants[name])})"
            check.append(f"#ifdef {name}\n{value}\n#endif" if name in headers.macros else value)
    found = declared | set(constants) | {n for n, _ in enumerators}
    return headers.major, formatted("\n".join(rust) + "\n"), "\n".join(check) + "\n", allow - found


def formatted(text):
    """The text in the layout of the tree; rustfmt can need two passes."""
    while (again := run(["rustfmt", "--config-path", ROOT / "rustfmt.toml"], input=text)) != text:
        text = again
    return text


def layout_line(name, size, align, fields):
    return f"layout!({name}, {size}, {align}, [{', '.join(f'{f} {o}' for f, o in fields)}]);"


def layout_checks(names, name, size, _, fields):
    size_chk = f"SIZE({names[name]}, {size})"
    if name == "pg_locale_struct":
        size_chk = f"#ifndef USE_ICU\n{size_chk}\n#endif"
    return [size_chk, *(f"AT({names[name]}, {f}, {o})" for f, o in headers_fields(fields))]


def headers_fields(fields):
    return [(re.sub(rf"^({KEYWORDS})_$", r"\1", f), o) for f, o in fields if "__bindgen" not in f and not f.startswith("_bindgen")]


def snake(name):
    return re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", name).lower()


def node_access(headers, text, nodes):
    """What sift-pg-base makes its safe accessors from: the tags of each kind of node, and the fields of each node with what they hold."""
    tags = headers.values(sorted(set(re.findall(r"\bT_\w+", (headers.include / "nodes/nodetags.h").read_text()))))
    held = {}
    for family, chains in FAMILIES.items():
        found = {tag for m in chains.split() for tag in headers.accepted({tag: members_of(family, tag, m) for tag in tags})}
        held[family] = sorted(found | ({f"T_{family}"} & tags.keys()), key=lambda tag: int(tags[tag][1]))
    structs = dict(re.findall(r"^pub struct (\w+) \{\n(.*?)\n\}", text, re.M | re.S))
    lines = [f"{family}: {' | '.join(tags[tag][1] for tag in names)};" for family, names in held.items() if names and family in structs]
    lines += [f"{n}: {tags[f'T_{n}'][1]};" for n in nodes if n not in held]
    kinds = nodes + [f for f in FAMILIES if f not in nodes] + ["Node"]
    access = []
    for name in [*nodes, *(f for f in FAMILIES if f in structs and f not in nodes)]:
        fields = [field_access(name, f, t, kinds, structs) for f, t in re.findall(r"pub ((?:r#)?\w+): (.*?),(?=\n\s*pub |\s*$)", structs[name], re.S)]
        access.append(f"{name} {{ {' '.join(f for f in fields if f)} }}")
    return [call_with("node_tags", "\n".join(lines)), call_with("node_fields", "\n".join(access))]


def members_of(family, tag, member):
    node = tag[2:]
    return f"_Static_assert(offsetof({node}, {member}) == 0 && _Generic((({node} *) 0)->{member}, {family}: 1, default: 0), \"\");"


def field_access(name, field, kind, kinds, structs):
    kind, method = " ".join(kind.split()), snake(field)
    if field == "type_" or "__" in kind and "__IncompleteArrayField" in kind:
        return ""
    pointed = re.fullmatch(r"\*(?:mut|const) (\w+)", kind)
    if kind == "*mut List":
        return f"{CELL_KIND.get(f'{name}.{field}', 'list')} {method} = {field};"
    if kind in ("Relids", "*mut Bitmapset"):
        return f"set {method} = {field};"
    if pointed and pointed[1] in kinds:
        return f"node({pointed[1]}) {method} = {field};"
    if kind in ("*mut ::core::ffi::c_char", "*const ::core::ffi::c_char"):
        return f"text {method} = {field};"
    if kind in kinds:
        return f"base({kind}) {method} = {field};"
    typed = re.sub(r"(?<![\w:])(?!(?:bool|mut|const|fn|unsafe|extern|u8|i8|u16|i16|u32|i32|u64|i64|usize|f64|C)\b)(?!\w+: )([A-Za-z_]\w*)", r"$crate::pg::\1", kind)
    return f"value({typed}) {method} = {field};" if "fn(" not in kind else ""


def const_c(kind, value):
    if value == str(-(2**63)):
        return "(-9223372036854775807LL - 1)"
    return value + ("LL" if abs(int(value)) > 2**31 else "")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    parser.add_argument("include", nargs="+", type=Path)
    args = parser.parse_args()
    stale = 0
    with tempfile.TemporaryDirectory(dir="/dev/shm" if os.path.isdir("/dev/shm") else None) as work, ThreadPoolExecutor() as pool:
        results = list(pool.map(lambda include: generate(include.resolve(), work), args.include))
    for major, rust, check, _ in results:
        for path, text in ((DIR / f"pg{major}.rs", rust), (DIR / f"pg{major}_check.h", check)):
            if args.check and (not path.exists() or path.read_text() != text):
                print(f"pg-bindings: {path.relative_to(ROOT)} is not what the headers give: run scripts/build/pg-bindings.py")
                stale = 1
            elif not args.check:
                path.write_text(text)
                print(f"pg-bindings: {path.relative_to(ROOT)}: {text.count(chr(10))} lines")
    for name in sorted(set.intersection(*(missing for *_, missing in results))):
        print(f"pg-bindings: allow.txt: {name}: in none of the headers")
        stale = 1
    sys.exit(stale)


if __name__ == "__main__":
    main()
