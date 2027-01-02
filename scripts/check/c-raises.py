#!/usr/bin/env python3
"""C functions that Rust calls without an error report must not raise: a PostgreSQL error jumps over the Rust frames above the call and skips their destructors.

This covers our own C functions, and every function that Rust declares `safe`: safe code calls it without a guard. (A PostgreSQL function that can raise is declared unsafe and called under a guard.)
A declaration without SiftErrBuf or SiftStatus reports nothing. Its function cannot raise when it is in pg-quiet.tsv (PostgreSQL and libc, proved over the sources of 17, 18 and 19; the second column says why),
or when it is ours, has no ereport, no elog and no call through a pointer, and calls only functions that cannot raise. The others are in c-raises.allow, which only shrinks. In doubt a function can raise.
A shim of sift-pg-sys (sift_shim_* in postgres/shim.c) stands for a macro or inline function of PostgreSQL, which has no symbol to link: like any function of PostgreSQL it is declared unsafe there and called under
a guard. That holds only while its body is one call of PostgreSQL, one for each version branch, with no other call in it.

  scripts/check/c-raises.py             the gate
  scripts/check/c-raises.py --update    drop the names that are gone or can no longer raise; adds none
  scripts/check/c-raises.py --why NAME  the first call that keeps NAME from being quiet
  scripts/check/c-raises.py --selftest
"""

import argparse
import os
from pathlib import Path
import re
import sys
import tempfile

sys.path[:0] = [str(Path(__file__).resolve().parent), str(Path(__file__).resolve().parents[2] / "bench/steps")]
from lint_file_cache import apply_nice, map_files  # noqa: E402
from pg_leaves import rust_leaves  # noqa: E402
import tmpfs  # noqa: E402,F401  (tempfile on tmpfs)

_HERE = Path(__file__).resolve().parent
TOOL_FILES = (_HERE / "c-raises.py", _HERE / "pg_leaves.py")

ROOT, QUIET, ALLOW = Path(__file__).resolve().parents[2], "scripts/check/pg-quiet.tsv", "scripts/check/c-raises.allow"
KEYWORDS = frozenset("defined if for while switch return do else case unsigned int bool void char long short double float struct const sizeof offsetof typeof".split())
NOISE = re.compile(r'//[^\n]*|/\*.*?\*/|"(?:[^"\\\n]|\\.)*"|\'(?:[^\'\\\n]|\\.)*\'|^[ \t]*#[ \t]*(?!define\b)[^\n]*', re.S | re.M)
MACRO = re.compile(r"^[ \t]*#[ \t]*define[ \t]+(\w+)(\([^)]*\))?((?:[^\n\\]|\\\n|\\.)*)", re.M)
FUNCTION = re.compile(r"^(?!typedef|\s|enum\b)[^;{}()=]*?\b(\w+)\s*\([^;{}]*\)[^;{}()=]*\{", re.M)
WRAPPER = re.compile(r"^([A-Z][A-Z0-9_]+)\(", re.M)
CALL, WORD = re.compile(r"\b([A-Za-z_]\w*)\s*\("), re.compile(r"\b[A-Za-z_]\w*\b")
RAISE = re.compile(r"\b(?:ereport|elog|PG_RE_THROW|CHECK_FOR_INTERRUPTS|SIFT_CORRUPT\w*|SIFT_DAMAGE\w*|\w*longjmp)\b")
POINTER = re.compile(r"\(\s*\*\s*\w[\w>.\-\[\]]*\s*\)\s*\(|(?:->|\.)\w+\s*\(|\]\s*\(")
EXTERN = re.compile(r'\bextern\s+"C(?:-unwind)?"\s*\{')
DECLARED = re.compile(r'((?:#\[[^\]]*\]\s*)*)(?:pub(?:\([^)]*\))?\s+)?(?:(safe|unsafe)\s+)?fn\s+(\w+)\s*\(([^;{]*)\)([^;{]*);')
# A Rust function hides a C declaration only when C can link to it: a plain Rust wrapper may share the name of what it wraps.
EXPORTED = re.compile(r'''((?:(?:#\[(?:[^\[\]]|\[[^\]]*\])*\]|//[^\n]*\n)\s*)+)(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?extern\s+"C(?:-unwind)?"\s+fn\s+(\w+)''')
EXPORT_NAME = re.compile(r'export_name\s*=\s*"(\w+)"')
LINK_NAME = re.compile(r'link_name\s*=\s*"(\w+)"')
SHIMS, SHIM = "postgres/shim.c", re.compile(r"^[^\n;{}#]*?\b(sift_shim_\w+)\([^;{}]*\)\s*\{", re.M)
ONE_CALL, BRANCH = re.compile(r"(?:return\s+)?(\w+)\(([^();]*)\);"), re.compile(r"^[ \t]*#[ \t]*(?:else|elif)\b", re.M)


def closing(text, at, pair="{}"):
    depth, brackets = 1, re.compile(f"[{re.escape(pair)}]")
    for m in brackets.finditer(text, at):
        depth += 1 if m[0] == pair[0] else -1
        if not depth:
            return m.end()
    return len(text)


def _scan_rs_decls(rel, raw_bytes):
    text = raw_bytes.decode("utf-8")
    exports = {(named := EXPORT_NAME.search(attributes)) and named[1] or name
               for attributes, name in EXPORTED.findall(text) if "no_mangle" in attributes or "export_name" in attributes}
    defined = "\0".join(exports).encode("utf-8")
    if 'extern "C' not in text and "pg_extern!" not in text and "pg_status!" not in text:
        return defined, (), ()
    text = rust_leaves(text)
    reports, silent = set(), []
    outside = rel.split("/")[2] != "sift-pg-sys"
    for block in EXTERN.finditer(text):
        for m in DECLARED.finditer(text, block.end(), closing(text, block.end())):
            name = (LINK_NAME.search(m[1]) or (None, m[3]))[1]
            if "SiftErrBuf" in m[4] or "SiftStatus" in m[5]:
                reports.add(name)
            else:
                silent.append((name, f"{rel}:{text.count(chr(10), 0, m.start(3)) + 1}", m[2] == "safe", outside))
    return defined, tuple(reports), tuple(silent)


def declarations(root):
    """C function that Rust declares and that reports no error -> (the first place, whether any declaration is safe, whether any is outside sift-pg-sys)"""
    items = [(p.relative_to(root).as_posix(), p) for p in sorted((root / "rust/crates").glob("*/src/**/*.rs"))]
    silent, reports, rust = {}, set(), set()
    for defined_b, reps, sils in map_files("c-raises-rs", TOOL_FILES, items, _scan_rs_decls):
        if defined_b:
            rust.update(defined_b.decode("utf-8").split("\0"))
        if reps:
            reports.update(reps)
        for name, place, is_safe, is_out in sils:
            at, safe, outside = silent.get(name, (place, False, False))
            silent[name] = at, safe or is_safe, outside or is_out
    excluded = reports | rust
    return {name: found for name, found in silent.items() if name not in excluded}


def calls_of(text, hidden):
    found = set(CALL.findall(text)) | set(WORD.findall(text)) & hidden
    return found | ({"a raise"} if RAISE.search(text) else set()) | ({"a call through a pointer"} if POINTER.search(text) else set())


def _scan_c_calls(_rel, raw_bytes):
    text = NOISE.sub(lambda m: "\n" * m[0].count("\n") or " ", raw_bytes.decode("utf-8", errors="replace"))
    macro_recs = []
    for m in MACRO.finditer(text):
        body = m[3]
        is_hidden = (not m[2]) and bool(CALL.search(body) or RAISE.search(body))
        macro_recs.append((m[1], is_hidden, tuple(calls_of(body, set())), tuple(set(WORD.findall(body)))))
    stripped = MACRO.sub("", text)
    fn_recs = []
    for m in FUNCTION.finditer(stripped):
        body = stripped[m.end():closing(stripped, m.end())]
        fn_recs.append((m[1], tuple(calls_of(body, set())), tuple(set(WORD.findall(body)))))
    wrap_recs = []
    for m in WRAPPER.finditer(stripped):
        end = closing(stripped, m.end(), "()")
        body = re.compile(r"\s*\{").match(stripped, end)
        whole = stripped[m.end():closing(stripped, body.end()) if body else end]
        wrap_recs.append((m[1], tuple(WORD.findall(whole[:300])), tuple(calls_of(whole, set())), tuple(set(WORD.findall(whole)))))
    return macro_recs, fn_recs, wrap_recs


def our_calls(root, wanted):
    """function or macro of our C -> what it calls. A macro at the start of a line defines the first of the wanted names in it. A macro without arguments that calls is a call wherever its name stands."""
    items = [(p.relative_to(root).as_posix(), p) for base in ("postgres", "include") for p in sorted((root / base).rglob("*.[ch]"))]
    parsed = map_files("c-raises-c", TOOL_FILES, items, _scan_c_calls, pool_min=128)
    hidden = {name for m_recs, _, _ in parsed for name, is_hidden, _, _ in m_recs if is_hidden}
    calls = {}
    for m_recs, fn_recs, wrap_recs in parsed:
        for name, _, direct, words in m_recs:
            calls.setdefault(name, set()).update(direct)
            if hidden:
                calls[name].update(hidden.intersection(words))
        for name, direct, words in fn_recs:
            calls.setdefault(name, set()).update(direct)
            if hidden:
                calls[name].update(hidden.intersection(words))
        for wname, head_words, direct, words in wrap_recs:
            if wname in ("AP_PG_CALL", "SIFT_PG_LEAF"):
                head_words = head_words[:1]
            elif wname == "F2_LEAF":
                head_words = head_words[1:2]
            for name in [w for w in head_words if w in wanted][:1]:
                s = calls.setdefault(name, set())
                s.update(direct)
                s.add(wname)
                if hidden:
                    s.update(hidden.intersection(words))
    return calls


def server_shims(root, ours):
    """The shims whose body is one call of PostgreSQL: the same function in every version branch, and nothing else"""
    path, found = root / SHIMS, set()
    text = path.read_text() if path.exists() else ""
    for m in SHIM.finditer(text):
        raw = text[m.end():closing(text, m.end()) - 1]
        body = NOISE.sub(" ", raw)
        called = [name for name, _ in ONE_CALL.findall(body)]
        if not ONE_CALL.sub("", body).strip() and len(set(called)) == 1 and len(called) == 1 + len(BRANCH.findall(raw)) and called[0] not in ours:
            found.add(m[1])
    return found


def analyse(root):
    """(declarations that can raise -> (place, first call that can), number of declarations)"""
    proved = {row.split("\t")[0] for row in (root / QUIET).read_text().splitlines()}
    declared = declarations(root)
    calls, quiet = our_calls(root, declared.keys() - proved), proved | KEYWORDS
    shims = server_shims(root, calls.keys())
    declared = {name: at for name, (at, safe, outside) in declared.items() if safe or name in calls and (outside or name not in shims)}
    while new := {name for name, called in calls.items() if name not in quiet and all(c in quiet or c == name for c in called)}:
        quiet |= new
    why = lambda name: min(calls.get(name, set()) - quiet - {name}, default="not proved quiet for PostgreSQL 17, 18 and 19")
    return {name: (at, why(name)) for name, at in declared.items() if name not in quiet}, len(declared)


def check(root, update=False):
    raising, declared = analyse(root)
    allowed = set((root / ALLOW).read_text().split())
    if update:
        allowed &= raising.keys()
        (root / ALLOW).write_text("".join(f"{name}\n" for name in sorted(allowed)))
    faults = [f"{raising[name][0]}: {name} can raise and reports no error (it calls {raising[name][1]}): give it a SiftErrBuf and return SiftStatus, or port it to Rust" for name in sorted(raising.keys() - allowed)]
    stale = len(allowed - raising.keys())
    return faults, f"c-raises: {declared} C functions report no error to Rust, {declared - len(raising)} of them cannot raise, {len(raising)} can" + (f"; {stale} rows of {ALLOW} are done, drop them with --update" if stale else "")


def selftest():
    old_cache = os.environ.get("SIFT_LINT_CACHE")
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        os.environ["SIFT_LINT_CACHE"] = str(root / ".cache")
        try:
            _run_selftest(root)
        finally:
            if old_cache is None:
                os.environ.pop("SIFT_LINT_CACHE", None)
            else:
                os.environ["SIFT_LINT_CACHE"] = old_cache
    print("c-raises: selftest ok")


def _run_selftest(root):
    if True:
        def put(path, text):
            (root / path).parent.mkdir(parents=True, exist_ok=True)
            (root / path).write_text(text)
        def names():
            return [fault.split(": ")[1].split()[0] for fault in check(root)[0]]
        put(QUIET, "pfree\tcaller\n")
        put(ALLOW, "")
        put("rust/crates/a/src/wrapper.rs", 'unsafe extern "C" { fn read_value(p: *mut u8, err: *mut SiftErrBuf); fn server_read(p: *mut u8); }\n')
        put("postgres/wrapper.c", "F2_LEAF(Status, read_value, (void *p, SiftErrBuf *err)) { server_read(p); }\n")
        assert not names(), "a call in a leaf body is not its definition"
        put("postgres/wrapper.c", "AP_PG_CALL(read_value, (void *p, SiftErrBuf *err), server_read(p))\n")
        assert not names(), "a call inside a status wrapper is not its definition"
        put("rust/crates/a/src/wrapper.rs", 'unsafe extern "C" { fn read_value(p: *mut u8); fn server_read(p: *mut u8); }\n')
        assert names() == ["read_value"], names()
        put("rust/crates/a/src/wrapper.rs", "")
        put("include/a.h", "#define HIDDEN work_that_raises()\n#define QUERY(proto, ...) proto { __VA_ARGS__ }\n#define NUMBER 7\n")
        put("postgres/a.c", 'void plain(void *p) {\n\tpfree(p); /* elog(ERROR) */\n}\nint named(void) { return NUMBER; }\nvoid raises(void) { elog(ERROR, "x"); }\nvoid deep(void) { raises(); }\n'
            "void pointer(struct s *s) { s->run(1); }\nvoid hidden(void) { HIDDEN; }\nQUERY(int wrapped(void), return named();)\nQUERY(int wrapped_raise(void), return palloc(1);)\nvoid told(void) { raises(); }\n")
        put("rust/crates/a/src/lib.rs", 'unsafe extern "C" {\n    fn plain(p: *mut u8);\n    safe fn named() -> i32;\n    fn palloc(n: usize) -> *mut u8;\n    #[link_name = "IndexGetRelation"]\n    safe fn heap_of(index: u32) -> u32;\n    fn raises();\n    fn deep();\n    fn pointer(s: *mut u8);\n    fn hidden();\n    fn wrapped() -> i32;\n'
            '    fn wrapped_raise() -> i32;\n    fn told(err: *mut SiftErrBuf);\n    #[link_name = "pfree"]\n    fn free_it(p: *mut u8);\n    fn of_rust();\n    fn of_export();\n}\n#[unsafe(no_mangle)]\n/// C links to it.\nextern "C" fn of_rust() {}\n'
            '#[unsafe(export_name = "of_export")]\npub unsafe extern "C" fn renamed() {}\npub fn deep() {}\nextern "C" fn hidden() {}\n')
        assert names() == ["IndexGetRelation", "deep", "hidden", "pointer", "raises", "wrapped_raise"], names()
        put(ALLOW, "IndexGetRelation\ndeep\nhidden\npointer\nraises\nwrapped_raise\n")
        assert not names()
        put("postgres/a.c", (root / "postgres/a.c").read_text().replace("return NUMBER", "deep(); return NUMBER"))
        assert names() == ["named", "wrapped"], "a quiet function that starts to raise passes"
        shim = "bool sift_shim_ask(int a)\n{\n#if V >= 19\n\treturn Ask(a, 0);\n#else\n\treturn Ask(a);\n#endif\n}\n"
        put(SHIMS, shim)
        link = 'unsafe extern "C" {\n    #[link_name = "sift_shim_ask"]\n    %sfn Ask(a: i32) -> bool;\n}\n'
        put("rust/crates/sift-pg-sys/src/pg.rs", link % "")
        assert "sift_shim_ask" not in names(), "one call of PostgreSQL behind an unsafe declaration of sift-pg-sys is refused"
        put("rust/crates/sift-pg-sys/src/pg.rs", link % "safe ")
        assert "sift_shim_ask" in names(), "a safe shim passes"
        put("rust/crates/sift-pg-sys/src/pg.rs", link % "")
        for body in ("\tAsk(a);\n\treturn Ask(a);", "\treturn Ask(Other(a));", "\tif (a)\n\t\tAsk(a);", "\treturn deep(a);", "\tAsk(a);\n\treturn true;"):
            put(SHIMS, "bool sift_shim_ask(int a)\n{\n" + body + "\n}\n")
            assert "sift_shim_ask" in names(), f"a shim that does more than one call of PostgreSQL passes: {body}"
        put(SHIMS, shim)
        put("rust/crates/z/src/lib.rs", link % "")
        assert "sift_shim_ask" in names(), "a shim declared outside sift-pg-sys passes"
        put("rust/crates/z/src/lib.rs", "")
        put("postgres/a.c", (root / "postgres/a.c").read_text() + "void asks(void) { sift_shim_ask(1); }\n")
        put("rust/crates/z/src/lib.rs", 'unsafe extern "C" {\n    fn asks();\n}\n')
        assert "asks" in names(), "a caller of a shim counts as quiet"
        put("rust/crates/z/src/lib.rs", "")
        put("postgres/a.c", "void raises(void) { }\n")
        assert names() == ["named"] and "rows of" in check(root)[1], "a stale row fails or is not named, or a safe function without a proof passes"
        check(root, update=True)
        assert not {"raises", "named", "wrapped"} & set((root / ALLOW).read_text().split()), "--update keeps a quiet name or adds one"


def main():
    apply_nice(10)
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--update", action="store_true")
    parser.add_argument("--why", metavar="NAME")
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--root", default=None)
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    root = Path(args.root).resolve() if args.root else ROOT
    if args.why:
        print(analyse(root)[0].get(args.why, "cannot raise, reports its error, or is not declared in Rust"))
        return 0
    faults, summary = check(root, args.update)
    print("\n".join([*faults, summary]))
    return int(bool(faults))


if __name__ == "__main__":
    sys.exit(main())
