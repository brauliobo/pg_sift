#!/usr/bin/env python3
"""Static FFI-boundary memory-safety verifier and UB audit for Rust/C interop.

Hard ratchet gates (default mode exits 1 on any violation):
  (a) Zero `transmute` / `transmute_copy` in `rust/crates/*/src/**`.
  (b) Zero raw byte-offset `read_at`/`write_at` pointer helpers in `rust/crates/*/src/**`.
  (b2) No rd_off, wr_off, ptr_off or ptr_off_mut helpers anywhere in rust/crates.
  (c) Zero `&'static mut` returned by `fn` in the FFI crates (`sift-ffi`, `sift-pg-sys`, `sift-pg-base`, `sift-pg-core`, `sift-pg-bm25`, `sift-pg-col`, `sift-pg-table`).
  (d) Zero Rust-owned `static mut` declarations (allows `extern "C" { static mut ...; }`).
  (e1) Ratcheted ceiling on unguarded `slice::from_raw_parts(_mut)`.
  (e2) Ratcheted ceiling on imported C hooks in `postgres/` + `include/` lacking `SIFT_HOST_TRY`/`PG_TRY`
       (and fails if `postgres/` exists but 0 C defs were checked).
  (e3) Zero unguarded `#[unsafe(no_mangle)] extern "C" fn` exports with explicit panic/unwrap/expect/assert,
       and ratcheted ceiling on unguarded exports with unchecked slice indexing.
  (e) Zero indexed `bag[]` slot accesses (`.p[0]`, `.u[0]`, `.i[0]`, `.b[0]`, `.w[0]`, `.s[0]`) in `rust/crates/*/src/**`.
  (f) `*mut c_void` / `*const c_void` ratchet baseline (`scripts/check/rust-cvoid.baseline`): per-crate count may never grow.
  (g) Zero untyped PG FFI integer literals (`pg_off::`, raw int `SearchSysCache*`/`LockBuffer`/`sift_mem_budget*`/`construct_array_builtin`).
  (h) Ratcheted ceiling on `core::mem::zeroed` / `std::mem::zeroed` / `mem::zeroed` in `rust/crates/*/src/**` (excluding comments/tests).
  (i) Ratcheted ceiling on hardcoded numeric `.byte_add(<digits>` / `.byte_offset(<digits>` in `rust/crates/*/src/**` (excluding comments/tests and `sift-pg-sys`).
  (j) Ratcheted ceiling on `.set_len(` in `rust/crates/*/src/**` (excluding comments/tests).
  (k) Ratcheted ceiling on unaligned integer/float pointer cast dereferences `*(...cast::<u16|u32|u64|i16|i32|i64|f32|f64|usize|isize>())` and `*(... as *const/mut T)` in `rust/crates/*/src/**`.
  (l) Ratcheted ceiling on functions allocating `Vec`/`String`/`Box` and calling a diverging PG raise function in the same body without confining the allocation to a helper/closure.

Audit report (`--audit`, exits 0 after printing full counts + top files):
  Prints full (a)-(d), (e1)-(e3), and (h)-(l) breakdown with per-crate and top-file counts.

Usage:
  python3 -I scripts/check/rust-ffi-safety.py            enforce hard gates (a)-(d)
  python3 -I scripts/check/rust-ffi-safety.py --audit    print gates (a)-(d) + full (e) audit
  python3 -I scripts/check/rust-ffi-safety.py --json     emit machine-readable JSON report
  python3 -I scripts/check/rust-ffi-safety.py --selftest verify planted UB patterns are caught
"""

import argparse, bisect, json, os, re, sys, tempfile, time
from collections import Counter, defaultdict
from pathlib import Path

C_COMMENT_RE = re.compile(r"/\*.*?\*/|//[^\n]*", re.S)
C_STR_RE = re.compile(r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'')
RS_TOKEN_RE = re.compile(
    r'r(#*)"(?s:.*?)"\1|"(?:\\.|[^"\\])*"|//[^\n]*|/\*(?:[^*]|\*(?!/))*\*/'
)

FFI_CRATES = ("sift-ffi", "sift-pg-runtime", "sift-pg-agg-exec", "sift-pg-agg-plan", "sift-pg-agg-abi", "sift-pg-sys", "sift-pg-base", "sift-pg-bm25", "sift-pg-col", "sift-pg-core", "sift-pg-table", "sift-pg-f1", "sift-pg-f2-storage", "sift-pg-f2-scope", "sift-pg-f2-agg", "sift-pg-f2-storage-maint", "sift-pg-f2-scope-maint", "sift-pg-agg-plan-cold")

# Permanent anti-regression ratchet ceilings (never raise; only lower as sites are fixed).
RATCHET_CEILINGS = {
    "from_raw_parts_unguarded": 0,
    "c_hooks_direct_err": 16,
    "c_hooks_pg_throw": 5,
    "unguarded_exports_panic_ops": 0,
    "unguarded_exports_indexing": 0,
    "mem_zeroed": 556,
    "literal_byte_add": 275,
    "vec_set_len": 3,
    "unaligned_int_cast_deref": 554,
    "drop_across_diverge": 18,
}
UNTYPED_PG_FFI_INT_RE = re.compile(
    r"\bpg_off::\w+"
    r"|\bSearchSysCache\d*\s*\(\s*\d+"
    r"|\bLockBuffer\s*\([^,)\n]+,\s*\d+\s*\)"
    r"|\bsift_mem_budget(?:_bytes)?\s*\(\s*\d+"
    r"|\bconstruct_array_builtin\s*\([^,)\n]+,[^,)\n]+,\s*\d+\s*\)"
)
TRANSMUTE_RE = re.compile(
    r"\b(?:(?:core|std)::mem::transmute(?:_copy)?|mem::transmute(?:_copy)?|transmute(?:_copy)?\s*(?:::<|\())"
)
OFFSET_HELPER_RE = re.compile(r"\b(?:rd_off|wr_off|ptr_off(?:_mut)?)\b(?=\s*(?:\(|<|::\s*<))")
BAG_SLOT_RE = re.compile(r"\.[puibws]\[\d+\]")
CVOID_PTR_RE = re.compile(r"\*(?:mut|const)\s+(?:core::ffi::|std::ffi::|libc::)?c_void\b")
CVOID_BASELINE_REL = "scripts/check/rust-cvoid.baseline"
READ_WRITE_AT_RE = re.compile(r"\b(unsafe\s+)?fn\s+(read_at|write_at)\s*(?:<[^>]*>)?\s*\(")
STATIC_MUT_RET_RE = re.compile(
    r"\bfn\s+([A-Za-z_]\w*)\s*(?:<[^>]*>)?\s*\("
)
STATIC_MUT_DECL_RE = re.compile(r"(?<!')\bstatic\s+mut\s+([A-Za-z_]\w*)\s*:")
EXTERN_BLOCK_RE = re.compile(r'\b(?:unsafe\s+)?extern\s+"[^"]+"\s*\{')
NO_MANGLE_FN_RE = re.compile(
    r'((?:#\[(?:[^\[\]]|\[[^\]]*\])*\]\s*)+)(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?extern\s+"C(?:-unwind)?"\s+fn\s+([A-Za-z_]\w*)\s*\('
)
FROM_RAW_RE = re.compile(r"\b(?:(?:core|std)::)?(?:slice::)?from_raw_parts(_mut)?\s*\(")
OPT_SLICE_RE = re.compile(r"\bopt_slice(_mut)?\s*\(")
NULL_LEN_GUARD_RE = re.compile(
    r"is_null\s*\(\)|==\s*0\b|!=\s*0\b|>\s*0\b|>=\s*[1-9]|\.\.=|contains\s*\(|"
    r"\.as_ptr\s*\(\)|\.as_mut_ptr\s*\(\)|NonNull|ptr::NonNull|slice_from_raw_parts|"
    r"if\s+!\w+\.is_empty\s*\(\)|opt_slice"
)
FFI_GUARD_RE = re.compile(r"\b(?:ffi_guard\s*!|run_ffi\b|run_host_try\b|catch_unwind\b)")
PANIC_OP_RE = re.compile(
    r"\.(?:unwrap|expect)\s*\(|\b(?:panic|assert|assert_eq|assert_ne|unreachable|todo|unimplemented)!\s*[\(\[\{]"
)
SLICE_INDEX_RE = re.compile(r"(?<![A-Za-z0-9_])([a-z_][a-z0-9_]*)\s*\[([^\]\n;]+)\]")

# C error-raising / PG longjmp-capable patterns
C_DIRECT_ERR_RE = re.compile(
    r"\b(?:ereport\s*\(\s*ERROR\b|elog\s*\(\s*ERROR\b|PG_RE_THROW\s*\(|errfinish\s*\(|"
    r"CHECK_FOR_INTERRUPTS\s*\(|SIFT_RS_CALL\s*\(|SIFT_RS_CHECK\s*\(|sift_err_raise\s*\()"
)
C_PG_THROW_RE = re.compile(
    r"\b(?:palloc0?|repalloc|pstrdup|pnstrdup|AllocSetContextCreate|MemoryContextAlloc(?:Zero|Extended)?|"
    r"initStringInfo|appendStringInfo(?:String|Char|VA)?|"
    r"ReadBuffer(?:Extended|WithoutRelcache)?|ExtendBufferedRel(?:By|To)?|MarkBufferDirty|"
    r"LockRelation(?:Oid)?|relation_open|table_open|index_open|"
    r"SearchSysCache\d*|SysCacheGetAttr|GetTypeCache|lookup_type_cache|"
    r"(?:Oid)?FunctionCall\d*(?:Coll)?|ExecEvalExpr|pg_detoast_datum(?:_packed|_slice|_copy)?|"
    r"detoast_attr|datumCopy|BufFile(?:Read|Write|Seek|CreateTemp|ReadExact)|"
    r"XLogInsert|GenericXLog(?:Start|Finish)|dsa_(?:allocate|allocate0|get_address)|"
    r"shm_mq_(?:send|receive)|heap_fetch|table_tuple_fetch_row_version|"
    r"systable_beginscan|CommandCounterIncrement)\s*\("
)
C_TRY_BASE_RE = re.compile(r"\b(?:SIFT_HOST_TRY|PG_TRY|SIFT_PG_TRY_QUIET|SIFT_SHM_TRY)\b")

# Memory-safety hardening gates (h)-(l)
CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
MEM_ZEROED_RE = re.compile(r"\b(?:(?:core|std)::)?mem::zeroed\b")
LITERAL_BYTE_ADD_RE = re.compile(r"\.(?:byte_add|byte_offset)\s*\(\s*-?\d+")
VEC_SET_LEN_RE = re.compile(r"\.set_len\s*\(")
UNALIGNED_INT_TY_FULL_RE = re.compile(r"^(?:u16|u32|u64|i16|i32|i64|f32|f64|usize|isize)$")
CAST_ANY_RE = re.compile(
    r"\.cast\s*::\s*<([^>]+)>\s*\(\s*\)|\bas\s+\*\s*(?:const|mut)\s+([A-Za-z_]\w*)"
)
UNARY_DEREF_RE = re.compile(r"(?<![A-Za-z0-9_)\]])\*(?!\s*(?:const|mut)\b)")
DROP_ALLOC_RE = re.compile(
    r"\b(?:Vec::(?:new|with_capacity)\s*(?:::<[^>]*>)?\s*\(|"
    r"vec!\s*[\[\(\{]|"
    r"String::(?:new|from)\s*\(|"
    r"Box::new\s*(?:::<[^>]*>)?\s*\()"
    r"|\.(?:to_vec|to_string)\s*\("
    r"|\.collect\s*::\s*<\s*Vec\b"
)
PG_DIVERGE_RE = re.compile(
    r"\b(?:pg_result|sift_pg_raise_status|bm25_raise|sift_agg_offset_value|sift_f2_sink_verdict)\s*(?:::<[^>]*>)?\s*\("
)
FN_HEADER_RE = re.compile(r"\bfn\s+([A-Za-z_]\w*)\s*(?:<|\()")
CLOSURE_BLOCK_RE = re.compile(r"(?:move\s+)?\|[^|{}\n;]*\|\s*(?:->\s*[^{;]+)?\{")


def strip_rs(text):
    """Replace Rust comments and string contents with whitespace, preserving newlines and ABI tags."""
    def repl(m):
        s = m.group(0)
        if s in ('"C"', '"C-unwind"'):
            return s
        nl = "\n" * s.count("\n")
        return nl if s[0] == "/" else ('""' if not nl else '"' + nl + '"')
    return RS_TOKEN_RE.sub(repl, text)


def strip_c(text):
    """Strip C comments and string literal interiors while preserving newlines."""
    no_c = C_COMMENT_RE.sub(lambda m: "\n" * m.group(0).count("\n"), text)
    return C_STR_RE.sub(lambda m: '""' if "\n" not in m.group(0) else '"' + "\n" * m.group(0).count("\n") + '"', no_c)


def find_balanced(text, open_idx, op="{", cl="}"):
    depth, i, n = 0, open_idx, len(text)
    while i < n:
        c = text[i]
        if c == op:
            depth += 1
        elif c == cl:
            depth -= 1
            if depth == 0:
                return i
        i += 1
    return -1


def line_index(text):
    nls = [i for i, ch in enumerate(text) if ch == "\n"]
    return lambda pos: bisect.bisect_right(nls, pos) + 1


def strip_cfg_test(clean):
    """Mask out `#[cfg(test)]` items (mod/fn blocks) while preserving newlines."""
    if "cfg" not in clean:
        return clean
    chars = None
    n = len(clean)
    for m in CFG_TEST_RE.finditer(clean):
        i = m.end()
        while i < n:
            while i < n and clean[i].isspace():
                i += 1
            if i + 1 < n and clean[i] == "#" and clean[i + 1] == "[":
                end_a = find_balanced(clean, i + 1, "[", "]")
                if end_a < 0:
                    break
                i = end_a + 1
                continue
            break
        while i < n and clean[i] not in "{;":
            i += 1
        if i >= n:
            continue
        if clean[i] == "{":
            end_b = find_balanced(clean, i, "{", "}")
            if end_b < 0:
                continue
            span_end = end_b + 1
        else:
            span_end = i + 1
        if chars is None:
            chars = list(clean)
        for k in range(m.start(), span_end):
            if chars[k] != "\n":
                chars[k] = " "
    return "".join(chars) if chars is not None else clean


def _top_level_last_cast_type(expr):
    """Return the target type of the last `.cast::<T>()` or `as *const/mut T` at paren-depth 0."""
    depth = 0
    depths = []
    for ch in expr:
        depths.append(depth)
        if ch in "([{":
            depth += 1
        elif ch in ")]}" and depth > 0:
            depth -= 1
    last_ty = None
    for m in CAST_ANY_RE.finditer(expr):
        if depths[m.start()] == 0:
            last_ty = (m.group(1) or m.group(2)).strip()
    return last_ty


def find_unaligned_int_cast_derefs(clean):
    """Find unary dereferences `*expr` whose top-level pointer cast targets an aligned int/float primitive."""
    if ".cast" not in clean and "as *" not in clean and "as*" not in clean:
        return []
    hits = []
    n = len(clean)
    for m in UNARY_DEREF_RE.finditer(clean):
        pos = m.end()
        while pos < n and clean[pos] in " \t":
            pos += 1
        if pos >= n:
            continue
        if clean[pos] == "(":
            end = find_balanced(clean, pos, "(", ")")
            if end < 0:
                continue
            expr = clean[pos + 1:end]
            ty = _top_level_last_cast_type(expr)
            if ty and UNALIGNED_INT_TY_FULL_RE.match(ty):
                hits.append((m.start(), re.sub(r"\s+", " ", clean[m.start():end + 1].strip())[:100]))
        else:
            i = pos
            while i < n:
                ch = clean[i]
                if ch.isalnum() or ch in "_.:":
                    i += 1
                elif ch == "(":
                    e = find_balanced(clean, i, "(", ")")
                    if e < 0:
                        break
                    i = e + 1
                elif ch == "[":
                    e = find_balanced(clean, i, "[", "]")
                    if e < 0:
                        break
                    i = e + 1
                elif ch == "<" and i >= 2 and clean[i - 2:i] == "::":
                    e = find_balanced(clean, i, "<", ">")
                    if e < 0:
                        break
                    i = e + 1
                elif ch.isspace():
                    j = i
                    while j < n and clean[j].isspace():
                        j += 1
                    if j < n and clean[j] == ".":
                        i = j
                    else:
                        break
                else:
                    break
            expr = clean[pos:i]
            if ".cast" in expr:
                ty = _top_level_last_cast_type(expr)
                if ty and UNALIGNED_INT_TY_FULL_RE.match(ty):
                    hits.append((m.start(), re.sub(r"\s+", " ", clean[m.start():i].strip())[:100]))
    return hits


def _fn_body_span(text, m):
    """Given a FN_HEADER_RE match, return (brace_idx, end_brace_idx) or (-1, -1)."""
    n = len(text)
    open_ch = text[m.end() - 1]
    if open_ch == "<":
        gt = find_balanced(text, m.end() - 1, "<", ">")
        if gt < 0:
            return -1, -1
        lp = gt + 1
        while lp < n and text[lp].isspace():
            lp += 1
        if lp >= n or text[lp] != "(":
            return -1, -1
    else:
        lp = m.end() - 1
    cp = find_balanced(text, lp, "(", ")")
    if cp < 0:
        return -1, -1
    i = cp + 1
    while i < n and text[i] not in "{;":
        i += 1
    if i >= n or text[i] != "{":
        return -1, -1
    eb = find_balanced(text, i, "{", "}")
    return (i, eb) if eb > 0 else (-1, -1)


def _strip_nested_fns_and_closures(body):
    """Mask nested `fn ... { ... }` and closure `|...| { ... }` bodies inside a function body."""
    chars = list(body)
    for m in FN_HEADER_RE.finditer(body):
        b, eb = _fn_body_span(body, m)
        if eb > 0:
            for k in range(b, eb + 1):
                if chars[k] != "\n":
                    chars[k] = " "
    masked = "".join(chars)
    for m in CLOSURE_BLOCK_RE.finditer(masked):
        brace = m.end() - 1
        eb = find_balanced(masked, brace, "{", "}")
        if eb > 0:
            for k in range(brace, eb + 1):
                if chars[k] != "\n":
                    chars[k] = " "
    return "".join(chars)


def find_drop_across_diverge(clean, rel, crate, line_of):
    """Find functions that allocate Drop types (Vec/String/Box) and call diverging PG raises in the same body."""
    if not (PG_DIVERGE_RE.search(clean) and DROP_ALLOC_RE.search(clean)):
        return []
    hits = []
    for m in FN_HEADER_RE.finditer(clean):
        b, eb = _fn_body_span(clean, m)
        if eb < 0:
            continue
        body = clean[b + 1:eb]
        if not (PG_DIVERGE_RE.search(body) and DROP_ALLOC_RE.search(body)):
            continue
        own = _strip_nested_fns_and_closures(body)
        a_m = DROP_ALLOC_RE.search(own)
        d_m = PG_DIVERGE_RE.search(own)
        if a_m and d_m:
            hits.append({
                "file": rel,
                "crate": crate,
                "line": line_of(m.start()),
                "fn": m.group(1),
                "alloc": a_m.group(0).strip(),
                "diverge": d_m.group(0).strip(),
            })
    return hits


def discover_try_macros(c_dirs):
    """Find all C macros in postgres/ and include/ whose expansion invokes SIFT_HOST_TRY / PG_TRY."""
    macro_bodies = {}
    for c_dir in c_dirs:
        if not c_dir.is_dir():
            continue
        for pat in ("*.h", "*.c"):
            for p in sorted(c_dir.rglob(pat)):
                raw = p.read_text(encoding="utf-8", errors="ignore")
                joined = re.sub(r"\\\r?\n", " ", raw)
                for m in re.finditer(r"(?m)^[ \t]*#[ \t]*define[ \t]+([A-Za-z_]\w*)(?:\([^)]*\))?[ \t]+(.+)$", joined):
                    macro_bodies.setdefault(m.group(1), []).append(m.group(2))
    try_names = {"SIFT_HOST_TRY", "PG_TRY", "SIFT_PG_TRY_QUIET", "SIFT_SHM_TRY"}
    for _ in range(4):
        added = False
        pat = re.compile(r"\b(?:" + "|".join(sorted(try_names)) + r")\b")
        for nm, bodies in macro_bodies.items():
            if nm not in try_names and any(pat.search(b) for b in bodies):
                try_names.add(nm)
                added = True
        if not added:
            break
    return re.compile(r"\b(?:" + "|".join(sorted(try_names)) + r")\b")


def scan_c_definitions(pg_dir, root):
    """Index non-static C function definitions in postgres/**/*.c (name -> list of (file, line, body))."""
    c_defs = defaultdict(list)
    fn_re = re.compile(r"(?m)^([A-Za-z_][^\n;{}]*\b([A-Za-z_]\w*)\s*\([^;{}]*\))\s*\{")
    r3_fn_re = re.compile(r"\bR3_FN\s*\([^,]+,\s*([A-Za-z_]\w*)\s*,\s*\([^)]*\)\s*\)\s*\{")
    for p in sorted(pg_dir.rglob("*.c")):
        rel = p.relative_to(root).as_posix()
        clean = strip_c(p.read_text(encoding="utf-8", errors="ignore"))
        line_of = line_index(clean)
        for m in r3_fn_re.finditer(clean):
            end = find_balanced(clean, m.end() - 1)
            if end > 0:
                c_defs[m.group(1)].append((rel, line_of(m.start()), clean[m.end():end]))
        for m in fn_re.finditer(clean):
            hdr, name = m.group(1), m.group(2)
            if re.search(r"\bstatic\b", hdr) or name in ("if", "for", "while", "switch", "R3_FN"):
                continue
            end = find_balanced(clean, m.end() - 1)
            if end > 0:
                c_defs[name].append((rel, line_of(m.start()), clean[m.end():end]))
    return c_defs


def scan_rust_safety(root):
    rust_dir = root / "rust" / "crates"
    pg_dir = root / "postgres"
    inc_dir = root / "include"

    gates = {
        "offset_helper": [],
        "transmute": [],
        "raw_read_write_at": [],
        "static_mut_ret": [],
        "rust_static_mut": [],
        "bag_slot": [],
        "c_void_ratchet": [],
        "untyped_pg_ffi_int": [],
    }
    cvoid_counts = Counter()
    audit = {
        "opt_slice_calls": 0,
        "from_raw_parts_total": 0,
        "from_raw_parts_guarded": 0,
        "from_raw_parts_unguarded": [],
        "unguarded_exports_total": 0,
        "unguarded_exports_panic_ops": [],
        "unguarded_exports_indexing": [],
        "guarded_exports_total": 0,
        "c_hooks_direct_err": [],
        "c_hooks_pg_throw": [],
        "c_hooks_checked": 0,
        "mem_zeroed": [],
        "literal_byte_add": [],
        "vec_set_len": [],
        "unaligned_int_cast_deref": [],
        "drop_across_diverge": [],
    }
    imported_c_syms = defaultdict(set)

    if not rust_dir.is_dir():
        return gates, audit

    for rs_path in sorted(rust_dir.rglob("*.rs")):
        parts = rs_path.relative_to(rust_dir).parts
        crate = parts[0]
        rel = rs_path.relative_to(root).as_posix()
        raw = rs_path.read_text(encoding="utf-8", errors="ignore")
        clean = strip_rs(raw)
        line_of = line_index(clean)
        for m in OFFSET_HELPER_RE.finditer(clean):
            gates["offset_helper"].append({
                "file": rel, "line": line_of(m.start()),
                "detail": f"replace {m.group()} with typed fields or bounded slices",
            })
        if len(parts) < 2 or parts[1] != "src":
            continue
        lines = clean.splitlines()

        # Locate extern "..." { ... } block spans (for static mut & C import extraction)
        extern_spans = []
        for em in EXTERN_BLOCK_RE.finditer(clean):
            end = find_balanced(clean, em.end() - 1)
            if end > 0:
                extern_spans.append((em.start(), end))
                if crate in FFI_CRATES:
                    body = clean[em.end():end]
                    pos = 0
                    for fm in re.finditer(
                        r'((?:#\[(?:[^\[\]]|\[[^\]]*\])*\]\s*)*)(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?fn\s+([A-Za-z_]\w*)\s*\(',
                        body,
                    ):
                        if fm.start() < pos:
                            continue
                        cp = find_balanced(body, fm.end() - 1, "(", ")")
                        if cp < 0:
                            continue
                        semi = body.find(";", cp)
                        if semi < 0:
                            continue
                        lm = re.search(r'link_name\s*=\s*"([^"]+)"', raw[em.end() + fm.start():em.end() + fm.end()])
                        sym = lm.group(1) if lm else fm.group(2)
                        imported_c_syms[sym].add(rel)
                        pos = semi + 1

        # (a) transmute / transmute_copy
        for m in TRANSMUTE_RE.finditer(clean):
            gates["transmute"].append({"file": rel, "line": line_of(m.start()), "detail": m.group(0).strip()})

        # (e) indexed bag[] slot access (permanently banned = 0)
        for m in BAG_SLOT_RE.finditer(clean):
            gates["bag_slot"].append({"file": rel, "line": line_of(m.start()), "detail": f"banned indexed bag slot `{m.group(0)}`: use a named typed field"})

        # (g) untyped PG FFI integer literals / pg_off:: (permanently banned = 0)
        for m in UNTYPED_PG_FFI_INT_RE.finditer(clean):
            gates["untyped_pg_ffi_int"].append({"file": rel, "line": line_of(m.start()), "detail": f"banned untyped PG FFI int `{m.group(0).strip()}`: use sift_pg_base::pg::{{SysCacheId,LockMode,BufferLock,BudgetKind}} or pg_layout()"})

        # (f) *c_void pointer count per crate (ratcheted against scripts/check/rust-cvoid.baseline)
        cvoid_counts[crate] += len(CVOID_PTR_RE.findall(clean))

        # (b) raw byte-offset read_at / write_at pointer helpers
        for m in READ_WRITE_AT_RE.finditer(clean):
            cp = find_balanced(clean, m.end() - 1, "(", ")")
            if cp < 0:
                continue
            params = clean[m.end():cp]
            if m.group(1) or "*const" in params or "*mut" in params:
                gates["raw_read_write_at"].append({
                    "file": rel, "line": line_of(m.start()), "detail": f"fn {m.group(2)}({params.strip()[:60]})",
                })

        # (d) Rust-owned static mut (outside extern "..." { ... })
        for m in STATIC_MUT_DECL_RE.finditer(clean):
            if not any(s <= m.start() <= e for s, e in extern_spans):
                gates["rust_static_mut"].append({"file": rel, "line": line_of(m.start()), "detail": m.group(1)})

        # Memory-safety hardening gates (h)-(l) over non-test source code
        prod = strip_cfg_test(clean)

        # (h) mem::zeroed
        for m in MEM_ZEROED_RE.finditer(prod):
            audit["mem_zeroed"].append({
                "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0),
            })

        # (i) hardcoded numeric .byte_add(<digits> / .byte_offset(<digits> (excluding sift-pg-sys layout accessors)
        if crate != "sift-pg-sys":
            for m in LITERAL_BYTE_ADD_RE.finditer(prod):
                audit["literal_byte_add"].append({
                    "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0),
                })

        # (j) .set_len(
        for m in VEC_SET_LEN_RE.finditer(prod):
            audit["vec_set_len"].append({
                "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0),
            })

        # (k) unaligned int/float pointer cast derefs
        for pos, snippet in find_unaligned_int_cast_derefs(prod):
            audit["unaligned_int_cast_deref"].append({
                "file": rel, "crate": crate, "line": line_of(pos), "detail": snippet,
            })

        # (l) Drop allocations across diverging PG raise calls
        audit["drop_across_diverge"].extend(find_drop_across_diverge(prod, rel, crate, line_of))

        if crate not in FFI_CRATES:
            continue

        # (c) &'static mut returned by fn in FFI crates
        for m in STATIC_MUT_RET_RE.finditer(clean):
            cp = find_balanced(clean, m.end() - 1, "(", ")")
            if cp < 0:
                continue
            tail_m = re.match(r"\s*->\s*([^{;]+)", clean[cp + 1:cp + 200])
            if tail_m and re.search(r"&\s*'static\s+mut\b", tail_m.group(1)):
                ret_ty = re.sub(r"\s+", " ", tail_m.group(1).strip())
                gates["static_mut_ret"].append({
                    "file": rel, "line": line_of(m.start()),
                    "detail": f"fn {m.group(1)} -> {ret_ty}",
                })

        # (e1) opt_slice vs raw slice::from_raw_parts(_mut)
        is_guard_rs = rel.endswith("sift-pg-base/src/guard.rs")
        if not is_guard_rs:
            audit["opt_slice_calls"] += len(OPT_SLICE_RE.findall(clean))
            for m in FROM_RAW_RE.finditer(clean):
                audit["from_raw_parts_total"] += 1
                ln = line_of(m.start())
                ctx = "\n".join(lines[max(0, ln - 13):ln])
                if NULL_LEN_GUARD_RE.search(ctx):
                    audit["from_raw_parts_guarded"] += 1
                else:
                    audit["from_raw_parts_unguarded"].append({
                        "file": rel, "line": ln, "detail": "from_raw_parts_mut" if m.group(1) else "from_raw_parts",
                    })

        # (e3) unguarded #[unsafe(no_mangle)] extern "C" fn with panicking ops / slice indexing
        for m in NO_MANGLE_FN_RE.finditer(clean):
            attrs, name = m.group(1), m.group(2)
            if "no_mangle" not in attrs and "export_name" not in attrs:
                continue
            cp = find_balanced(clean, m.end() - 1, "(", ")")
            if cp < 0:
                continue
            brace = clean.find("{", cp)
            if brace < 0 or brace - cp > 200:
                continue
            end_b = find_balanced(clean, brace)
            if end_b < 0:
                continue
            body = clean[brace:end_b + 1]
            if FFI_GUARD_RE.search(body):
                audit["guarded_exports_total"] += 1
                continue
            audit["unguarded_exports_total"] += 1
            ln = line_of(m.start())
            p_ops = [pm.group(0).rstrip("([{").strip() for pm in PANIC_OP_RE.finditer(body)]
            if p_ops:
                audit["unguarded_exports_panic_ops"].append({
                    "file": rel, "line": ln, "fn": name, "ops": sorted(set(p_ops)),
                })
            else:
                # Check slice indexing in body (ignore array literal [x; N], type [T; N], and attribute lines)
                idx_hits = []
                for im in SLICE_INDEX_RE.finditer(body):
                    ident, inner = im.group(1), im.group(2).strip()
                    if ident in ("let", "mut", "const", "type", "return", "pub", "as", "in", "match", "if", "else"):
                        continue
                    if ";" in inner:
                        continue
                    idx_hits.append(f"{ident}[{inner[:24]}]")
                if idx_hits:
                    audit["unguarded_exports_indexing"].append({
                        "file": rel, "line": ln, "fn": name, "count": len(idx_hits),
                    })

    # (e2) C functions imported by FFI crates whose C definition throws without SIFT_HOST_TRY / PG_TRY
    if pg_dir.is_dir() and imported_c_syms:
        try_re = discover_try_macros((pg_dir, inc_dir))
        c_defs = scan_c_definitions(pg_dir, root)
        for sym in sorted(imported_c_syms):
            defs = c_defs.get(sym)
            if not defs:
                continue
            audit["c_hooks_checked"] += 1
            # If ANY definition of sym has a try guard, treat as guarded unless another PG def lacks it
            for cfile, cline, body in defs:
                if try_re.search(body):
                    continue
                importers = sorted(imported_c_syms[sym])
                d_hits = sorted({m.group(0).split("(")[0].strip() for m in C_DIRECT_ERR_RE.finditer(body)})
                p_hits = sorted({m.group(0).split("(")[0].strip() for m in C_PG_THROW_RE.finditer(body)})
                if "MCXT_ALLOC_NO_OOM" in body:
                    p_hits = [h for h in p_hits if h != "MemoryContextAllocExtended"]
                if d_hits:
                    audit["c_hooks_direct_err"].append({
                        "symbol": sym, "c_file": cfile, "c_line": cline,
                        "calls": d_hits + p_hits[:4], "rust_importers": importers[:4],
                    })
                elif p_hits:
                    audit["c_hooks_pg_throw"].append({
                        "symbol": sym, "c_file": cfile, "c_line": cline,
                        "calls": p_hits[:6], "rust_importers": importers[:4],
                    })

    baseline_path = root / CVOID_BASELINE_REL
    audit["c_void_by_crate"] = dict(sorted((k, v) for k, v in cvoid_counts.items() if v > 0))
    audit["c_void_total"] = sum(cvoid_counts.values())
    if baseline_path.is_file():
        baseline = {}
        for line in baseline_path.read_text(encoding="utf-8").splitlines():
            s = line.strip()
            if not s or s.startswith("#"):
                continue
            parts_b = s.split()
            if len(parts_b) == 2:
                baseline[parts_b[0]] = int(parts_b[1])
        for crate_name, cnt in sorted(cvoid_counts.items()):
            limit = baseline.get(crate_name, 0)
            if cnt > limit:
                gates["c_void_ratchet"].append({
                    "file": f"rust/crates/{crate_name}/src",
                    "line": 1,
                    "detail": f"*c_void count grew from {limit} to {cnt} (ratchet baseline {CVOID_BASELINE_REL})",
                })

    return gates, audit


def print_audit(gates, audit, elapsed):
    print("=== rust-ffi-safety: Hard Ratchet Gates (a-d) ===")
    labels = [
        ("transmute", "(a) transmute / transmute_copy"),
        ("raw_read_write_at", "(b) raw pointer read_at / write_at"),
        ("offset_helper", "(b2) raw offset helpers"),
        ("static_mut_ret", "(c) &'static mut returned by fn (FFI crates)"),
        ("rust_static_mut", "(d) Rust-owned static mut"),
        ("bag_slot", "(e) indexed bag[] slots"),
        ("c_void_ratchet", "(f) *c_void ratchet baseline"),
    ]
    for key, label in labels:
        items = gates[key]
        print(f"  {label}: {len(items)}")
        for it in items:
            print(f"    - {it['file']}:{it['line']}: {it['detail']}")

    print("\n=== rust-ffi-safety: Audit Report (e) ===")
    ug_raw = audit["from_raw_parts_unguarded"]
    print(f"  (e1) slice::from_raw_parts(_mut): {audit['from_raw_parts_total']} total "
          f"({audit['from_raw_parts_guarded']} guarded, {len(ug_raw)} unguarded) "
          f"vs {audit['opt_slice_calls']} opt_slice(_mut) calls")
    for fl, cnt in Counter(x["file"] for x in ug_raw).most_common(12):
        print(f"    {cnt:4d}  {fl}")

    d_err, p_thr = audit["c_hooks_direct_err"], audit["c_hooks_pg_throw"]
    print(f"\n  (e2) Imported C hooks missing SIFT_HOST_TRY/PG_TRY (checked {audit['c_hooks_checked']} C defs):")
    print(f"    direct ereport(ERROR)/elog(ERROR)/CHECK_FOR_INTERRUPTS: {len(d_err)}")
    for x in d_err[:30]:
        print(f"      - {x['symbol']} ({x['c_file']}:{x['c_line']}) calls={','.join(x['calls'])} <- {x['rust_importers'][0]}")
    if len(d_err) > 30:
        print(f"      ... (+{len(d_err) - 30} more)")
    print(f"    PG throwing alloc/catalog/IO/datum calls without TRY:   {len(p_thr)}")
    for fl, cnt in Counter(x["c_file"] for x in p_thr).most_common(12):
        print(f"    {cnt:4d}  {fl}")
    for x in p_thr[:25]:
        print(f"      - {x['symbol']} ({x['c_file']}:{x['c_line']}) calls={','.join(x['calls'])} <- {x['rust_importers'][0]}")
    if len(p_thr) > 25:
        print(f"      ... (+{len(p_thr) - 25} more)")

    p_exp, i_exp = audit["unguarded_exports_panic_ops"], audit["unguarded_exports_indexing"]
    print(f"\n  (e3) #[unsafe(no_mangle)] extern \"C\" fn exports: "
          f"{audit['guarded_exports_total']} guarded, {audit['unguarded_exports_total']} unguarded")
    print(f"    unguarded with explicit panic/unwrap/expect/assert: {len(p_exp)}")
    for fl, cnt in Counter(x["file"] for x in p_exp).most_common(12):
        print(f"    {cnt:4d}  {fl}")
    print(f"    unguarded with slice indexing (no explicit panic):  {len(i_exp)}")
    for fl, cnt in Counter(x["file"] for x in i_exp).most_common(12):
        print(f"    {cnt:4d}  {fl}")

    print("\n=== rust-ffi-safety: Memory-Safety Hardening Gates (h-l) ===")
    ms_labels = [
        ("mem_zeroed", "(h) mem::zeroed"),
        ("literal_byte_add", "(i) literal .byte_add/.byte_offset"),
        ("vec_set_len", "(j) Vec::set_len"),
        ("unaligned_int_cast_deref", "(k) unaligned int/float cast deref"),
        ("drop_across_diverge", "(l) Drop allocation across PG diverge"),
    ]
    for key, label in ms_labels:
        items = audit[key]
        ceiling = RATCHET_CEILINGS[key]
        print(f"  {label}: {len(items)}/{ceiling}")
        by_crate = Counter(x["crate"] for x in items).most_common()
        if by_crate:
            print("    by crate: " + ", ".join(f"{c}={n}" for c, n in by_crate))
        for fl, cnt in Counter(x["file"] for x in items).most_common(12):
            print(f"    {cnt:4d}  {fl}")
        if key == "drop_across_diverge":
            for it in items[:25]:
                print(f"      - {it['file']}:{it['line']} fn {it['fn']} (alloc={it['alloc']}, diverge={it['diverge']})")
            if len(items) > 25:
                print(f"      ... (+{len(items) - 25} more)")
    print(f"\nrust-ffi-safety: audit completed in {elapsed:.2f}s")


def run_selftest():
    scratch = "/dev/shm" if os.path.isdir("/dev/shm") else None
    with tempfile.TemporaryDirectory(prefix="rust-ffi-safety-selftest-", dir=scratch) as td:
        root = Path(td)
        (root / "rust/crates/sift-ffi/src").mkdir(parents=True)
        (root / "rust/crates/sift-core/src").mkdir(parents=True)
        (root / "postgres").mkdir(parents=True)

        # Clean baseline: extern "C" { static mut }, safe read_at(&self), guarded C hook, guarded export
        (root / "postgres/host.c").write_text(
            "int ok_hook(int x) {\n    SIFT_HOST_TRY(err, st) { ereport(ERROR, (errmsg(\"x\"))); }\n    return 0;\n}\n",
            encoding="utf-8",
        )
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "// transmute in a comment must be ignored\n"
            "pub trait Store { fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), ()>; }\n",
            encoding="utf-8",
        )
        (root / "rust/crates/sift-ffi/src/lib.rs").write_text(
            'unsafe extern "C" { static mut C_OWNED: i32; fn ok_hook(x: i32) -> i32; }\n'
            '#[unsafe(no_mangle)] pub extern "C" fn safe_exp(err: *mut u8) -> i32 {\n'
            "    ffi_guard!(err, { Ok(()) })\n}\n"
            "pub unsafe fn ok_slice(p: *const u8, n: usize) -> &'static [u8] {\n"
            "    if p.is_null() || n == 0 { return &[]; }\n"
            "    unsafe { core::slice::from_raw_parts(p, n) }\n}\n",
            encoding="utf-8",
        )
        gates, audit = scan_rust_safety(root)
        assert all(not v for v in gates.values()), f"clean gates failed: {gates}"
        assert not audit["from_raw_parts_unguarded"] and not audit["c_hooks_direct_err"] and not audit["unguarded_exports_panic_ops"], f"clean audit failed: {audit}"

        helpers = ("rd_off", "wr_off", "ptr_off", "ptr_off_mut")
        (root / "rust/crates/sift-core/build.rs").write_text(
            '// rd_off()\nconst MSG: &str = "wr_off";\nfn ptr_off_mutable(ptr_off: usize) {}\n'
            + "".join(f"fn {name}<T>() {{}}\nfn use_{name}() {{ crate::{name}::<u8>();\n{name}(); }}\n" for name in helpers),
            encoding="utf-8",
        )
        (root / "postgres/host.c").write_text(
            "int bad_err_hook(int x) { ereport(ERROR, (errmsg(\"boom\"))); return 0; }\n"
            "void *bad_alloc_hook(int n) { return palloc(n); }\n",
            encoding="utf-8",
        )
        (root / "scripts/check").mkdir(parents=True)
        (root / CVOID_BASELINE_REL).write_text("# crate max_cvoid\nsift-ffi 1\n", encoding="utf-8")
        (root / "rust/crates/sift-ffi/src/lib.rs").write_text(
            'unsafe extern "C" { fn bad_err_hook(x: i32) -> i32; fn bad_alloc_hook(n: i32) -> *mut u8; }\n'
            "pub static mut BAD_GLOBAL: u32 = 0;\n"
            "pub unsafe fn bad_xform(x: u32) -> f32 { core::mem::transmute(x) }\n"
            "pub unsafe fn read_at(base: *const u8, off: usize) -> u32 { *(base.add(off) as *const u32) }\n"
            "pub unsafe fn leak_ref(p: *mut u32) -> Option<&'static mut u32> { Some(&mut *p) }\n"
            "pub fn bad_bag(a: &Req, p: *mut c_void, q: *const core::ffi::c_void) { let _ = (a.p[0], p, q); }\n"
            "pub unsafe fn bad_pg_int(b: i32) { LockBuffer(b, 0); }\n"
            '#[unsafe(no_mangle)] pub unsafe extern "C" fn bad_exp(p: *const u8, n: usize) -> u8 {\n'
            "    let s = core::slice::from_raw_parts(p, n);\n"
            "    s.first().copied().unwrap()\n}\n",
            encoding="utf-8",
        )
        gates, audit = scan_rust_safety(root)
        assert [v["line"] for v in gates["offset_helper"]] == list(range(4, 16)), gates
        assert len(gates["transmute"]) == 1, f"missed transmute: {gates}"
        assert len(gates["raw_read_write_at"]) == 1, f"missed read_at: {gates}"
        assert len(gates["static_mut_ret"]) == 1, f"missed &'static mut: {gates}"
        assert len(gates["rust_static_mut"]) == 1, f"missed static mut: {gates}"
        assert len(gates["bag_slot"]) == 1, f"missed bag_slot: {gates}"
        assert len(gates["c_void_ratchet"]) == 1, f"missed c_void_ratchet: {gates}"
        assert len(gates["untyped_pg_ffi_int"]) == 1, f"missed untyped_pg_ffi_int: {gates}"
        assert len(audit["from_raw_parts_unguarded"]) == 1, f"missed unguarded from_raw_parts: {audit}"
        assert len(audit["c_hooks_direct_err"]) == 1 and audit["c_hooks_direct_err"][0]["symbol"] == "bad_err_hook", f"missed C direct err: {audit}"
        assert len(audit["c_hooks_pg_throw"]) == 1 and audit["c_hooks_pg_throw"][0]["symbol"] == "bad_alloc_hook", f"missed C pg throw: {audit}"
        assert len(audit["unguarded_exports_panic_ops"]) == 1 and audit["unguarded_exports_panic_ops"][0]["fn"] == "bad_exp", f"missed unguarded export: {audit}"

        # (h)-(l) negative (allowed) cases: comments, strings, #[cfg(test)], sift-pg-sys, unaligned reads, confined allocs
        (root / "rust/crates/sift-pg-sys/src").mkdir(parents=True)
        (root / "rust/crates/sift-pg-sys/src/lib.rs").write_text(
            "pub unsafe fn sys_layout_acc(p: *const u8) -> *const u8 { p.byte_add(16) }\n",
            encoding="utf-8",
        )
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "// core::mem::zeroed() p.byte_add(4) v.set_len(1) *(p.cast::<u32>()) Vec::new() pg_result(0)\n"
            'const S: &str = "std::mem::zeroed p.byte_offset(8) v.set_len(2) *(p as *const u64)";\n'
            "pub unsafe fn allowed_patterns(p: *const u8, buf: *mut *mut u8, at: *const usize, off: usize, n: usize) -> u32 {\n"
            "    let _z = core::mem::MaybeUninit::<u32>::zeroed();\n"
            "    let _q = p.byte_add(off);\n"
            "    let _r = core::ptr::read_unaligned(p.cast::<u32>());\n"
            "    core::ptr::write_unaligned((*buf).add(*at).cast::<u32>(), 1);\n"
            "    let _mul = n * core::mem::size_of::<u32>();\n"
            "    let _b = *(p.cast::<u8>());\n"
            "    let _nested = *(helper_ptr(p.cast::<u32>()));\n"
            "    let _recast = *(p.cast::<u32>().cast::<MyAlignedStruct>());\n"
            "    _r\n"
            "}\n"
            "pub fn safe_closure_confined() {\n"
            "    let rc = (|| { let v = Vec::<u8>::new(); v.len() as i32 })();\n"
            "    pg_result(rc);\n"
            "}\n"
            "pub fn safe_helper_confined() {\n"
            "    fn work() -> i32 { let v = vec![1u8, 2]; v.len() as i32 }\n"
            "    pg_result(work());\n"
            "}\n"
            "pub fn safe_alloc_only() -> Vec<u8> { Vec::with_capacity(8) }\n"
            "pub fn safe_diverge_only(rc: i32) { pg_result(rc); }\n"
            "#[cfg(test)]\n"
            "mod tests {\n"
            "    fn ignored_in_tests(p: *const u8, v: &mut Vec<u8>) {\n"
            "        let _: u32 = unsafe { core::mem::zeroed() };\n"
            "        let _ = unsafe { p.byte_add(12) };\n"
            "        unsafe { v.set_len(1) };\n"
            "        let _ = unsafe { *(p.cast::<u64>()) };\n"
            "        let _s = String::new(); pg_result(0);\n"
            "    }\n"
            "}\n",
            encoding="utf-8",
        )
        # Clear sift-ffi so we isolate (h)-(l) assertions cleanly
        (root / "rust/crates/sift-ffi/src/lib.rs").write_text("", encoding="utf-8")
        _, audit = scan_rust_safety(root)
        for k in ("mem_zeroed", "literal_byte_add", "vec_set_len", "unaligned_int_cast_deref", "drop_across_diverge"):
            assert not audit[k], f"false positive in {k}: {audit[k]}"

        # (h)-(l) positive (caught) cases
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "pub unsafe fn bad_h_i_j_k(p: *const u8, r: usize, v: &mut Vec<u8>) -> u64 {\n"
            "    let _a: u32 = core::mem::zeroed();\n"
            "    let _b: u32 = std::mem::zeroed();\n"
            "    let _c: u32 = mem::zeroed::<u32>();\n"
            "    let _p1 = p.byte_add(4);\n"
            "    let _p2 = p.byte_offset(16);\n"
            "    let _p3 = p.byte_offset(-8);\n"
            "    v.set_len(r);\n"
            "    let _k1 = *(p.byte_add(r).cast::<u32>());\n"
            "    let _k2 = *p.cast::<i64>().add(r);\n"
            "    let _k3 = *(p as *const u16);\n"
            "    let _k4 = *(p.add(r) as *mut f64);\n"
            "    let _k5 = *p\n"
            "        .add(r)\n"
            "        .cast::<usize>();\n"
            "    _k1 as u64 + _k2 as u64 + _k3 as u64 + _k4 as u64 + _k5 as u64\n"
            "}\n"
            "pub fn bad_l_vec() { let v = Vec::new(); pg_result(v.len() as i32); }\n"
            "pub fn bad_l_string() { let s = String::from(\"x\"); bm25_raise(s.len() as i32); }\n"
            "pub fn bad_l_box() { let b = Box::new(1); sift_pg_raise_status(*b); }\n"
            "pub fn bad_l_collect<T: Copy>(xs: &[T]) { let _v = xs.iter().copied().collect::<Vec<_>>(); sift_agg_offset_value(0); }\n"
            "pub fn bad_l_tovec(xs: &[u8]) { let _v = xs.to_vec(); sift_f2_sink_verdict(0); }\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        assert len(audit["mem_zeroed"]) == 3, f"expected 3 mem_zeroed, got {audit['mem_zeroed']}"
        assert len(audit["literal_byte_add"]) == 3, f"expected 3 literal_byte_add, got {audit['literal_byte_add']}"
        assert len(audit["vec_set_len"]) == 1, f"expected 1 vec_set_len, got {audit['vec_set_len']}"
        assert len(audit["unaligned_int_cast_deref"]) == 5, f"expected 5 unaligned_int_cast_deref, got {audit['unaligned_int_cast_deref']}"
        got_l = [x["fn"] for x in audit["drop_across_diverge"]]
        assert got_l == ["bad_l_vec", "bad_l_string", "bad_l_box", "bad_l_collect", "bad_l_tovec"], f"unexpected drop_across_diverge: {audit['drop_across_diverge']}"

    print("rust-ffi-safety: selftest passed (offset helpers, transmute, read_at, &'static mut, static mut, bag_slot, c_void_ratchet, from_raw_parts, C PG_TRY, unguarded exports, mem_zeroed, literal_byte_add, vec_set_len, unaligned_int_cast_deref, drop_across_diverge)")
    return 0


def check_ratchets(root, audit):
    """Return list of ratchet violation strings for (e1)-(e3)."""
    violations = []
    if (root / "postgres").is_dir() and audit["c_hooks_checked"] == 0:
        violations.append("(e2) postgres/ exists but 0 C definitions were checked; check scanner paths")
    for key, ceiling in RATCHET_CEILINGS.items():
        actual = len(audit[key])
        if actual > ceiling:
            violations.append(f"{key}={actual} exceeds ratchet ceiling {ceiling} (never regress; fix or guard new sites)")
    return violations


def main():
    ap = argparse.ArgumentParser(description="Static FFI-boundary memory-safety verifier and UB audit.")
    ap.add_argument("--selftest", action="store_true", help="run self-test suite")
    ap.add_argument("--audit", action="store_true", help="print full audit report (exits 0)")
    ap.add_argument("--json", action="store_true", help="emit JSON report")
    ap.add_argument("--update-cvoid-baseline", action="store_true", help="write current per-crate *c_void counts to baseline")
    ap.add_argument("--root", default=None, help="repository root (default: auto-detect)")
    args = ap.parse_args()
    if args.selftest:
        return run_selftest()

    t0 = time.monotonic()
    root = Path(args.root).resolve() if args.root else Path(__file__).resolve().parents[2]
    gates, audit = scan_rust_safety(root)
    if args.update_cvoid_baseline:
        rows = ["# Permanent per-crate *c_void ratchet baseline (only lower; never raise)."]
        for k, v in sorted(audit["c_void_by_crate"].items()):
            rows.append(f"{k}\t{v}")
        (root / CVOID_BASELINE_REL).write_text("\n".join(rows) + "\n", encoding="utf-8")
        print(f"Updated {CVOID_BASELINE_REL}: {audit['c_void_total']} total *c_void across {len(audit['c_void_by_crate'])} crates")
        return 0
    ratchet_errs = check_ratchets(root, audit)
    elapsed = time.monotonic() - t0

    if args.json:
        print(json.dumps({"gates": gates, "audit": audit, "ratchet_violations": ratchet_errs, "elapsed": round(elapsed, 3)}, indent=2))
        return 0 if args.audit else (1 if (any(gates.values()) or ratchet_errs) else 0)
    if args.audit:
        print_audit(gates, audit, elapsed)
        return 0

    total = sum(len(v) for v in gates.values())
    for key, items in gates.items():
        for it in items:
            print(f"{it['file']}:{it['line']}: [{key}] {it['detail']}")
    for err in ratchet_errs:
        print(f"rust-ffi-safety: [ratchet] {err}")
    print(f"rust-ffi-safety: {total + len(ratchet_errs)} violation(s) "
          f"(transmute={len(gates['transmute'])}, raw_read_write_at={len(gates['raw_read_write_at'])}, "
          f"offset_helper={len(gates['offset_helper'])}, static_mut_ret={len(gates['static_mut_ret'])}, "
          f"rust_static_mut={len(gates['rust_static_mut'])}, bag_slot={len(gates['bag_slot'])}, "
          f"c_void_ratchet={len(gates['c_void_ratchet'])}, c_void_total={audit['c_void_total']}, "
          f"e1_raw_parts={len(audit['from_raw_parts_unguarded'])}/{RATCHET_CEILINGS['from_raw_parts_unguarded']}, "
          f"e2_direct={len(audit['c_hooks_direct_err'])}/{RATCHET_CEILINGS['c_hooks_direct_err']}, "
          f"e2_throw={len(audit['c_hooks_pg_throw'])}/{RATCHET_CEILINGS['c_hooks_pg_throw']}, "
          f"e2_checked={audit['c_hooks_checked']}, "
          f"e3_panic={len(audit['unguarded_exports_panic_ops'])}/{RATCHET_CEILINGS['unguarded_exports_panic_ops']}, "
          f"e3_index={len(audit['unguarded_exports_indexing'])}/{RATCHET_CEILINGS['unguarded_exports_indexing']}, "
          f"h_zeroed={len(audit['mem_zeroed'])}/{RATCHET_CEILINGS['mem_zeroed']}, "
          f"i_byte_add={len(audit['literal_byte_add'])}/{RATCHET_CEILINGS['literal_byte_add']}, "
          f"j_set_len={len(audit['vec_set_len'])}/{RATCHET_CEILINGS['vec_set_len']}, "
          f"k_unaligned_cast={len(audit['unaligned_int_cast_deref'])}/{RATCHET_CEILINGS['unaligned_int_cast_deref']}, "
          f"l_drop_diverge={len(audit['drop_across_diverge'])}/{RATCHET_CEILINGS['drop_across_diverge']}, {elapsed:.2f}s)")
    return 1 if (total or ratchet_errs) else 0


if __name__ == "__main__":
    sys.exit(main())
