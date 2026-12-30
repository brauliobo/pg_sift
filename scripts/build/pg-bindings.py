#!/usr/bin/env python3
"""The PostgreSQL declarations of rust/crates/sift-pg-sys/bindings, generated from the server headers.

    pg-bindings.py INCLUDEDIR...           writes pgNN.rs and pgNN_check.h for the major of each directory (pg_config --includedir-server)
    pg-bindings.py --check INCLUDEDIR...   exit 1 when a checked-in file differs from what the headers give
    pg-bindings.py --selftest

The output is checked in for each major version: a package build needs neither bindgen, libclang nor a network, and a change of a header shows up as a diff to review.
allow.txt names what is generated: functions, variables, types, constants (macros and enumerators), one for each line, `*` matches any text. headers.h names the headers.
Before 19 the functions of the system caches and LockBuffer take an int; here they take the SysCacheIdentifier and BufferLockMode of 19, which have the same representation.
pgNN_check.h is compiled into the library (postgres/shim.c): the build fails when a size, an offset, an enumerator or a constant differs in the headers it is built against.
Every function and callback is "C-unwind": an error of the server leaves by a jump, and the entries of the library have that type.
The headers are read for x86_64 and for aarch64: a layout that differs is written for each, any other difference stops the run.
Needs bindgen, clang and rustfmt: the Rust files are written in the layout of rustfmt.toml, which scripts/check/rust-format.sh checks.
"""
import argparse
import fnmatch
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
OPAQUE_TYPES = r"_IO_FILE|FILE|sigjmp_buf|jmp_buf|__jmp_buf_tag|stat|tm|sockaddr.*|addrinfo|sigaction|sigevent|siginfo_t|__locale_struct|MemoryContextMethods"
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
        self.major = int(re.search(r"#define PG_VERSION_NUM (\d+)", config)[1]) // 10000
        text = "".join(path.read_text(errors="replace") for path in sorted(Path(include).rglob("*.h")))
        before, after = r"^pg_noreturn extern void (\w+)\(", r"^extern void (\w+)\([^;]*\)\s*pg_attribute_noreturn\(\)"
        self.noreturn = set(re.findall(before, text, re.M)) | set(re.findall(after, text, re.M))
        self.macros = dict(re.findall(r"^#define (\w+) (.+)$", run(["clang", "-dM", "-E", self.header, *self.flags]), re.M))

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


def patterns():
    lines = [line.split("#")[0].strip() for line in (DIR / "allow.txt").read_text().splitlines()]
    return [line for line in lines if line]


def matcher(names):
    return re.compile("|".join(fnmatch.translate(n) for n in names))


def bindgen(headers, allow, target):
    regex = "|".join(n.replace("*", ".*") for n in allow)
    return run([
        "bindgen", headers.header, "--allowlist-function", regex, "--allowlist-var", regex, "--allowlist-type", regex,
        "--default-enum-style", "newtype", "--enable-function-attribute-detection", "--no-doc-comments", "--use-core",
        "--opaque-type", OPAQUE_TYPES, "--blocklist-type", ".*va_list.*", "--merge-extern-blocks", "--blocklist-function", ".*_va|.*VA|.*valist|v.*printf",
         "--rust-target", "1.90", "--rust-edition", "2024", "--disable-header-comment", "--rustfmt-configuration-file", "/dev/null", "--", f"--target={target}-linux-gnu", *headers.flags,
    ])


PREAMBLE = """use super::Datum;
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
pub type slock_t = u8;
#[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
pub type slock_t = i32;
#[repr(C)]
pub struct sigjmp_buf {
    _size_of_the_platform: [u8; 0],
}
macro_rules! layout {
    ($ty:ident, $size:expr, $align:expr, [$($field:ident $at:expr),*]) => {
        const _: () = assert!(size_of::<$ty>() == $size && align_of::<$ty>() == $align $(&& core::mem::offset_of!($ty, $field) == $at)*);
    };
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
    allow = patterns()
    match = matcher(allow)
    with ThreadPoolExecutor() as pool:
        (text, types), (other_text, other_types) = pool.map(lambda arch: layouts(bindgen(headers, allow, arch)), ARCHES)
    text, other_text = (PREAMBLE_TYPES.sub("", t) for t in (text, other_text))
    if text != other_text:
        sys.exit(f"pg-bindings: PostgreSQL {headers.major}: the declarations of {' and '.join(ARCHES)} differ")
    text = re.sub(r"^pub const \w+: (?:u8|u32|i32|f64|u64|i64|&\w* ?\[u8; \d+\]|&::core::ffi::CStr) =[^;]*;\n", "", text, flags=re.M)
    text = re.sub(r"(pub fn (\w+)\([^;]*?\));", lambda m: f"{m[1]} -> !;" if m[2] in headers.noreturn else m[0], text)
    text = text.replace('extern "C"', 'extern "C-unwind"')
    text = re.sub(r"\b(cache[iI]d): ::core::ffi::c_int", r"\1: SysCacheIdentifier", text)
    text = text.replace("fn LockBuffer(buffer: Buffer, mode: ::core::ffi::c_int)", "fn LockBuffer(buffer: Buffer, mode: super::BufferLockMode)")
    declared = set(re.findall(r"\bpub (?:fn|static mut|static|type|struct|union) (\w+)", text))
    enums = re.findall(r"^impl (\w+) \{\n((?:    pub const \w+: \w+ = \w+\(\s*-?\d+,?\s*\);\n)+)\}", text, re.M)
    enumerators = [(n, v) for _, body in enums for n, v in re.findall(r"pub const (\w+): \w+ = \w+\(\s*(-?\d+)", body)]
    known = declared | {n for n, _ in enumerators} | {n for n in allow if "*" not in n}
    wanted = {n for n in set(headers.macros) | known if match.match(n)} - declared - {n for n, _ in enumerators}
    constants = headers.values(sorted(wanted))
    names = c_names(headers, [t[0] for t in types if "__bindgen" not in t[0] and not re.fullmatch(OPAQUE_TYPES, t[0])])

    rust = [f"// @generated by scripts/build/pg-bindings.py from the PostgreSQL {headers.major} headers. Do not edit.", PREAMBLE, text.strip(), ""]
    rust += [const_line(n, *constants[n], headers.macros.get(n, "")) for n in sorted(constants)]
    for fact, other in zip(types, other_types, strict=True):
        if fact == other:
            rust.append(layout_line(*fact))
        else:
            rust += [f'#[cfg(target_arch = "{arch}")]\n{layout_line(*of_arch)}' for arch, of_arch in zip(ARCHES, (fact, other))]
    structs = set(re.findall(r"\bpub struct (\w+)", text))
    rust += [f"nodes!({', '.join(f'{n[2:]} {n}' for n, _ in enumerators if n.startswith('T_') and n[2:] in structs)});"]
    check = [f"/* @generated by scripts/build/pg-bindings.py from the PostgreSQL {headers.major} headers. Do not edit. */"]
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
    return headers.major, formatted("\n".join(rust) + "\n"), "\n".join(check) + "\n", {n for n in allow if not any(fnmatch.fnmatchcase(f, n) for f in ([n] if n in found else found if "*" in n else []))}


def formatted(text):
    """The text in the layout of the tree; rustfmt can need two passes."""
    while (again := run(["rustfmt", "--config-path", ROOT / "rustfmt.toml"], input=text)) != text:
        text = again
    return text


def layout_line(name, size, align, fields):
    return f"layout!({name}, {size}, {align}, [{', '.join(f'{f} {o}' for f, o in fields)}]);"


def layout_checks(names, name, size, _, fields):
    return [f"SIZE({names[name]}, {size})", *(f"AT({names[name]}, {f}, {o})" for f, o in headers_fields(fields))]


def headers_fields(fields):
    return [(re.sub(rf"^({KEYWORDS})_$", r"\1", f), o) for f, o in fields if "__bindgen" not in f and not f.startswith("_bindgen")]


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
