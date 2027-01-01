#!/usr/bin/env python3
"""The declarations of the SQLite extension interface for Rust, from sqlite3ext.h and sqlite3.h.

  scripts/gen/sqlite_api.py HEADER_DIR > rust/crates/sift-sqlite/src/sys/api.rs

The function table only grows at its end, so a table written from any newer header fits every SQLite that has the functions named in USED.
A function outside USED, and a callback outside CALLBACKS, is an untyped slot: it keeps the place of the ones after it.

An object of SQLite is a reference, and a function without a raw pointer is safe to call. A module is typed by what its callbacks make: a table T, a cursor C, and the
data D it was created with. SQLite hands back the pointer it got, for the last time to the callback that ends the object."""
from pathlib import Path
import re
import sys

USED = """blob_bytes blob_close blob_open blob_read blob_reopen blob_write create_module_v2 declare_vtab errmsg free malloc64 result_int64 result_text value_bytes value_int64
value_text""".split()
CALLBACKS = "xConnect xBestIndex xDisconnect xOpen xClose xFilter xNext xEof xColumn xRowid".split()
CONSTANTS = "OK ERROR CONSTRAINT INDEX_CONSTRAINT_EQ".split()
OPAQUE = "sqlite3 sqlite3_blob sqlite3_context sqlite3_value".split()
OBJECTS = {f"*mut {name}": f"&{name}" for name in OPAQUE} | {"*mut *mut sqlite3_blob": "&mut Option<BlobHandle<'c>>", "*const sqlite3_module": "Slot"}
MADE = OBJECTS | {
    "*mut sqlite3_vtab": "&T", "*mut *mut sqlite3_vtab": "&mut MaybeUninit<Box<T>>", "*mut sqlite3_vtab_cursor": "&mut C",
    "*mut *mut sqlite3_vtab_cursor": "&mut MaybeUninit<Box<C>>", "*mut c_void": "&D", "*mut sqlite3_index_info": "&mut sqlite3_index_info", "*mut i64": "&mut i64",
    "*mut *mut sqlite3_value": "*const &sqlite3_value"}
OWN = {"xDisconnect": {"*mut sqlite3_vtab": "Box<T>"}, "xClose": {"*mut sqlite3_vtab_cursor": "Box<C>"},
       "blob_close": {"*mut sqlite3_blob": "BlobHandle<'_>"},
       "blob_read": {"*mut c_void": "*mut u8"}, "blob_write": {"*const c_void": "*const u8"},
       "result_text": {"Option<unsafe extern \"C\" fn(*mut c_void)>": "Slot"}}              # a function, or TRANSIENT
FIELDS = {"pModule": "Slot", "nRef": "Cell<c_int>", "zErrMsg": "Cell<*mut c_char>"}      # SQLite changes the last two while a callback has the table
STRUCTS = "sqlite3_vtab sqlite3_vtab_cursor sqlite3_index_constraint sqlite3_index_orderby sqlite3_index_constraint_usage sqlite3_index_info sqlite3_module".split()
SCALARS = {"int": "c_int", "unsigned int": "c_uint", "char": "c_char", "unsigned char": "c_uchar", "double": "f64", "void": "c_void",
           "sqlite3_int64": "i64", "sqlite_int64": "i64", "sqlite3_uint64": "u64"}
CALLBACK = "Option<unsafe extern \"C\" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int>"


def split(text):
    """the parts of a list, whose commas in parentheses do not count"""
    parts, depth = [""], 0
    for c in text:
        depth += (c == "(") - (c == ")")
        if c == "," and depth == 0:
            parts.append("")
        else:
            parts[-1] += c
    return [p.strip() for p in parts if p.strip()]


def rust(decl, types={}):
    """the Rust type of a C parameter, field or result, with or without its name"""
    decl = decl.replace("SQLITE_CDECL", "").replace("struct ", "").strip()
    if found := re.fullmatch(r"(.*?)\(\s*(\*+)\s*\w*\s*\)\s*\((.*)\)", decl, re.S):
        return "*mut " * (len(found[2]) - 1) + f"Option<{function(found[1], found[3], types)}>"
    if decl.startswith("sqlite3_callback"):
        return CALLBACK
    words = re.findall(r"\w+|\*", decl)
    stars = [i for i, w in enumerate(words) if w == "*"]
    base = " ".join(w for w in words[:stars[0] if stars else None] if w != "const")
    if not stars and base not in SCALARS and base not in STRUCTS:
        base = base.rsplit(" ", 1)[0]
    out = SCALARS.get(base, base)
    const = "const" in words[:stars[0]] if stars else False
    for n, i in enumerate(stars):
        out = f"*{'const' if const else 'mut'} {out}"
        const = i + 1 < len(words) and words[i + 1] == "const"
    return out


def function(result, params, types={}):
    args = [] if params.strip() in ("", "void") else ["..." if p == "..." else rust(p) for p in split(params)]
    args = [types.get(a, a) for a in args]
    of_connection = any("'c" in a for a in args)
    args = ["&'c sqlite3" if of_connection and a == "&sqlite3" else a for a in args]
    kind = ("for<'c> " if of_connection else "") + ("unsafe " if any("*" in a or "fn(" in a for a in args) else "")
    back = rust(result)
    return f"{kind}extern \"C\" fn({', '.join(args)})" + ("" if back == "c_void" else f" -> {back}")


def body(text, name):
    found = re.search(rf"struct {name} \{{(.*?)\n\s*\}}( \*\w+)?;", text, re.S)
    return re.sub(r"\s+", " ", found[1])


def fields(text, name):
    """name and type of each field; the structs declared inside a struct become pointers to them"""
    inner = body(text, name) if name != "sqlite3_index_info" else re.sub(
        r"struct (\w+) \{[^}]*\} \*(\w+);", r"\1 *\2;", re.sub(r"\s+", " ", re.search(r"\nstruct sqlite3_index_info \{(.*?)\n\};", text, re.S)[1]))
    for field in filter(None, (f.strip() for f in inner.split(";"))):
        pointer = re.match(r"[^(]*\(\s*\*\s*(\w+)\s*\)\s*\(", field)
        name = (pointer or re.search(r"(\w+)$", field))[1]
        yield name, FIELDS.get(name) or rust(field, MADE | OWN.get(name, {}) if name in CALLBACKS else {})
        if name == "xRename":      # the end of a module of version 1
            break


def main(headers):
    read = lambda name: re.sub(r"/\*.*?\*/", "", (Path(headers) / name).read_text(), flags=re.S)
    main_header, ext = read("sqlite3.h"), read("sqlite3ext.h")
    print("// Generated by scripts/gen/sqlite_api.py. Do not edit.\n#![allow(non_camel_case_types, non_snake_case)]\n")
    print("use core::cell::{Cell, UnsafeCell};\nuse core::ffi::{c_char, c_int, c_uchar, c_void};\nuse core::mem::MaybeUninit;\nuse core::ptr;\n\npub type Slot = *const c_void;\n")
    print("/// Tells SQLite to copy a text before the call returns.\npub const TRANSIENT: Slot = ptr::without_provenance(usize::MAX);\n")
    for name in CONSTANTS:
        value = re.search(rf"^#define SQLITE_{name}\s+(.+?)\s*$", main_header, re.M)[1]
        value = re.sub(r"SQLITE_(\w+)", lambda m: re.search(rf"^#define SQLITE_{m[1]}\s+(\S+)", main_header, re.M)[1], value)
        value = re.sub(r"\s*(\||<<)\s*", r" \1 ", value[1:-1] if value.startswith("(") else value)
        print(f"pub const {name}: c_int = {value};")
    for name in OPAQUE:
        print(f"\n#[repr(C)]\n#[derive(Debug)]\npub struct {name} {{\n    _opaque: UnsafeCell<[u8; 0]>,\n}}")
    print("""
#[repr(transparent)]
#[derive(Debug)]
pub struct BlobHandle<'c>(&'c sqlite3_blob);

impl BlobHandle<'_> {
    pub fn borrow(&self) -> &sqlite3_blob {
        self.0
    }
}""")
    for name in STRUCTS:
        print(f"\n#[repr(C)]\n#[derive(Debug)]\npub struct {name}{'<T, C, D>' if name == 'sqlite3_module' else ''} {{")
        typed = lambda field, kind: kind if "fn(" not in kind or field in CALLBACKS else "Slot"
        print("".join(f"    pub {field}: {typed(field, kind)},\n" for field, kind in fields(main_header, name)) + "}")
    print("\n#[repr(C)]\n#[derive(Debug)]\npub struct sqlite3_api_routines {")
    table = re.search(r"struct sqlite3_api_routines \{(.*?)\n\};", ext, re.S)[1]
    seen, types = set(), []
    for entry in filter(None, (re.sub(r"\s+", " ", e).strip() for e in table.split(";"))):
        found = re.fullmatch(r"(.*?)\(\s*(?:SQLITE_CDECL)?\s*\*\s*(\w+)\s*\)\s*\((.*)\)", entry)
        result, name, params = found.groups()
        used = name in USED
        seen.add(name)
        types += [f"pub type {name} = {function(result, params, OBJECTS | OWN.get(name, {}))};"] if used else []
        print(f"    pub {name}: " + (f"Option<{name}>" if used else "Slot") + ",")
        if seen >= set(USED):
            break
    print("}\n\n" + "\n".join(types))
    assert seen >= set(USED), f"not in the header: {set(USED) - seen}"


if __name__ == "__main__":
    main(*sys.argv[1:])
