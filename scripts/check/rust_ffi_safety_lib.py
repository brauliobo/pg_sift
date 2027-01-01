"""Core scanner and ratchet helpers for scripts/check/rust-ffi-safety.py."""

import bisect
from collections import Counter, defaultdict
from pathlib import Path
import re

from lint_file_cache import map_files
from rust_ffi_safety_ub import (
    DECLARATION_CRATE,
    FORBID_UNSAFE_RE,
    UNSAFE_BASELINE_REL,
    check_unsafe_baseline,
    count_unsafe_in_prod,
    check_dropped_pg_errors,
    check_lost_errors_and_nulls,
    scan_dropped_pg_errors,
    scan_lost_errors,
    scan_null_refs,
    write_lost_error_baseline,
    scan_guards,
    scan_shared_cells,
    scan_frozen_handles,
    scan_c_memory_safety_text,
    scan_c_stats_hook_uninit_text,
    scan_c_null_args,
    scan_rs_extra_ub,
)

from rust_ratchet import growth, read_rows

_HERE = Path(__file__).resolve().parent
TOOL_FILES = (
    _HERE / "rust-ffi-safety.py",
    _HERE / "rust_ffi_safety_lib.py",
    _HERE / "rust_ffi_safety_ub.py",
    _HERE / "rust_ratchet.py",
)
C_DEFINE_MACRO_RE = re.compile(r"(?m)^[ \t]*#[ \t]*define[ \t]+([A-Za-z_]\w*)(?:\([^)]*\))?[ \t]+(.+)$")
C_FN_DEF_RE = re.compile(r"(?m)^([A-Za-z_][^\n;{}]*\b([A-Za-z_]\w*)\s*\([^;{}]*\))\s*\{")
C_R3_FN_RE = re.compile(r"\bR3_FN\s*\([^,]+,\s*([A-Za-z_]\w*)\s*,\s*\([^)]*\)\s*\)\s*\{")
EXTERN_FN_DECL_RE = re.compile(
    r'((?:#\[(?:[^\[\]]|\[[^\]]*\])*\]\s*)*)(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?fn\s+([A-Za-z_]\w*)\s*\('
)

C_COMMENT_RE = re.compile(r"/\*.*?\*/|//[^\n]*", re.S)
C_STR_RE = re.compile(r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'')
RS_TOKEN_RE = re.compile(
    r'r(#*)"(?s:.*?)"\1|"(?:\\.|[^"\\])*"|//[^\n]*|/\*(?:[^*]|\*(?!/))*\*/'
)

FFI_CRATES = (
    "sift-ffi", "sift-pg-runtime", "sift-pg-agg-exec", "sift-pg-agg-plan",
    "sift-pg-agg-abi", "sift-pg-sys", "sift-pg-base", "sift-pg-bm25",
    "sift-pg-col", "sift-pg-core", "sift-pg-table", "sift-pg-f1",
    "sift-pg-f2-storage", "sift-pg-f2-scope", "sift-pg-f2-agg",
    "sift-pg-f2-storage-maint", "sift-pg-f2-scope-maint", "sift-pg-agg-plan-cold",
)

# Permanent anti-regression ratchet ceilings (never raise; only lower as sites are fixed).
RATCHET_CEILINGS = {
    "from_raw_parts_unguarded": 0,
    "c_hooks_direct_err": 3,
    "c_hooks_pg_throw": 2,
    "unguarded_exports_panic_ops": 0,
    "unguarded_exports_indexing": 0,
    "mem_zeroed": 0,
    "literal_byte_add": 0,
    "vec_set_len": 0,
    "unaligned_int_cast_deref": 0,
    "drop_across_diverge": 0,
    "get_unchecked": 0,
    "assume_init": 0,
    "ptr_write_bytes": 0,
    "aligned_ptr_rw_cast": 0,
    "raw_from_raw_parts": 0,
    "raw_copy_nonoverlapping": 0,
    "unguarded_cstr_from_ptr": 0,
    "raw_mcxt_switch": 0,
    "while_bsearch": 0,
    "banned_c_str_fn": 0,
    "box_from_raw": 0,
    "opt_slice_cast_gt1": 0,
    "manual_bms_next": 0,
    "lcall_macro": 0,
    "vec_from_raw_parts": 0,
    "string_from_raw_parts": 0,
    "unwrap_expect_panic": 0,
    "list_items_self_recursion": 0,
    "pg_own_box_drop_mismatch": 0,
    "pg_hook_uninit_vardata_rel": 0,
    "try_status_macro": 0,
    "pg_op_dispatch": 0,
    "status_of_calls": 0,
    "while_idx_loop": 0,
    "req_macro": 0,
    "res_sift_status": 0,
    "c_raw_mul_alloc": 0,
    "c_banned_unsafe_api": 0,
    "option_raw_ptr_some_null": 0,
    "host_out_ptr_autoderef_cast": 0,
    "cstring_as_ptr_dangling": 0,
    "old_guard": 12817,
    "guard_owned_local": 0,
    "shared_cell": 0,
    "frozen_handle": 0,
    "raw_record_bytes": 0,
}

GET_UNCHECKED_RE = re.compile(r"\bget_unchecked(?:_mut)?\s*\(")
ASSUME_INIT_RE = re.compile(r"\bassume_init(?:_ref|_mut)?\s*\(")
PTR_WRITE_BYTES_RE = re.compile(r"\bptr::write_bytes\s*\(")
ALIGNED_PTR_RW_CAST_RE = re.compile(r"\bptr::(?:read|write)\s*\([^),]*\.cast::")
COPY_NONOVERLAPPING_RE = re.compile(r"\bcopy_nonoverlapping\s*(?:::<[^>]*>)?\s*\(")
CSTR_FROM_PTR_RE = re.compile(r"\bCStr::from_ptr\s*\(")
CSTR_GUARD_RE = re.compile(
    r'\bis_null\s*\(\)|\bc""|\.as_ptr\s*\(\)|\.as_mut_ptr\s*\(\)|\bNonNull\b|\bcstr_opt\b'
)
RAW_MCXT_SWITCH_RE = re.compile(r"\b(?:mcxt_switch|MemoryContextSwitchTo)\s*\(")
WHILE_BSEARCH_RE = re.compile(r"\bwhile\s+lo\s*<\s*hi\b")
BANNED_C_STR_FN_RE = re.compile(r"\b(?:sprintf|strcpy|strcat|gets)\s*\(")
BOX_FROM_RAW_RE = re.compile(r"\bBox::from_raw\s*\(")
OPT_SLICE_CALL_RE = re.compile(r"\bopt_slice(?:_mut)?\s*\(")
CAST_GT1_RE = re.compile(r"\.cast::<\s*(?!u8\b|i8\b|c_char\b|bool\b)[A-Za-z_]\w*\s*>\(\)")
MANUAL_BMS_NEXT_RE = re.compile(r"\bbms_next(?:_member)?\s*\(")
LCALL_MACRO_RE = re.compile(r"\blcall!\s*\(")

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
OPT_SLICE_BASELINE_REL = "scripts/check/rust-opt-slice.baseline"
CVOID_BASELINE_REL = "scripts/check/rust-cvoid.baseline"
READ_WRITE_AT_RE = re.compile(r"\b(unsafe\s+)?fn\s+(read_at|write_at)\s*(?:<[^>]*>)?\s*\(")
STATIC_MUT_RET_RE = re.compile(r"\bfn\s+([A-Za-z_]\w*)\s*(?:<[^>]*>)?\s*\(")
STATIC_MUT_DECL_RE = re.compile(r"(?<!')\bstatic\s+mut\s+([A-Za-z_]\w*)\s*:")
EXTERN_BLOCK_RE = re.compile(r'\b(?:unsafe\s+)?extern\s+"[^"]+"\s*\{')
NO_MANGLE_FN_RE = re.compile(
    r'((?:#\[(?:[^\[\]]|\[[^\]]*\])*\]\s*)+)(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?extern\s+"C(?:-unwind)?"\s+fn\s+([A-Za-z_]\w*)\s*\('
)
FROM_RAW_RE = re.compile(r"(?<!Vec::)(?<!String::)\b(?:(?:core|std)::)?(?:slice::)?from_raw_parts(_mut)?\s*\(")
OPT_SLICE_RE = re.compile(r"\bopt_slice(?:_mut)?\s*(?:\(|::\s*<)")
# Reexports in each crate's common module. Other crates have unrelated raw_slice methods.
SLICE_ALIASES = {
    "sift-pg-agg-plan": re.compile(r"\bc_slice(?:_mut)?\s*(?:\(|::\s*<)"),
    "sift-pg-f2-storage": re.compile(r"\braw_slice(?:_mut)?\s*(?:\(|::\s*<)"),
    "sift-pg-f2-agg": re.compile(r"\bslice_from_raw(?:_mut)?_opt\s*(?:\(|::\s*<)"),
}
NULL_LEN_GUARD_RE = re.compile(
    r"is_null\s*\(\)|==\s*0\b|!=\s*0\b|>\s*0\b|>=\s*[1-9]|\.\.=|contains\s*\(|"
    r"\.as_ptr\s*\(\)|\.as_mut_ptr\s*\(\)|NonNull|ptr::NonNull|slice_from_raw_parts|"
    r"if\s+!\w+\.is_empty\s*\(\)|opt_slice"
)
FFI_GUARD_RE = re.compile(r"\b(?:ffi_guard\s*!|ffi_catch_or\s*!|run_ffi\b|run_host_try\b|catch_unwind\b)")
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
    r"\b(?:Vec::(?:new|with_capacity)\s*(?::<[^>]*>)?\s*\(|"
    r"vec!\s*[\[\(\{]|"
    r"String::(?:new|from)\s*\(|"
    r"CString::new\s*\(|"
    r"cstring_lossy\s*\(|"
    r"(?:HashMap|HashSet|BTreeMap|BTreeSet)::(?:new|with_capacity)\s*(?::<[^>]*>)?\s*\(|"
    r"Box::new\s*(?::<[^>]*>)?\s*\()"
    r"|\.(?:to_vec|to_string)\s*\("
    r"|\.collect\s*::\s*<\s*Vec\b"
)
PG_DIVERGE_RE = re.compile(
    r"\b(?:pg_result|pg_result_val|pg_raise_err|raise_sift_err|sift_pg_raise_status|bm25_raise|sift_agg_offset_value|sift_f2_sink_verdict)\s*(?::<[^>]*>)?\s*\("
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
    return C_STR_RE.sub(
        lambda m: '""' if "\n" not in m.group(0) else '"' + "\n" * m.group(0).count("\n") + '"',
        no_c,
    )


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


def build_try_re(macro_bodies):
    """Build regex matching all C macros whose expansion invokes SIFT_HOST_TRY / PG_TRY."""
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


def scan_one_c_file(rel, raw_bytes):
    """Pure per-file scanner for one postgres/ or include/ C/H file."""
    raw = raw_bytes.decode("utf-8", errors="ignore")
    clean = strip_c(raw)
    line_of = line_index(clean)
    raw_mul, unsafe_api, old_guards = scan_c_memory_safety_text(clean, rel, line_of)
    is_pg = rel.startswith("postgres/")
    is_c = rel.endswith(".c")
    banned_c_str = [
        {"file": rel, "crate": "postgres", "line": line_of(m.start()), "detail": m.group(0).strip()}
        for m in BANNED_C_STR_FN_RE.finditer(clean)
    ] if is_pg else []
    stats_hook = scan_c_stats_hook_uninit_text(clean, rel, line_of) if (is_pg and is_c) else []
    joined = re.sub(r"\\\r?\n", " ", raw)
    macro_defs = [(m.group(1), m.group(2)) for m in C_DEFINE_MACRO_RE.finditer(joined)]
    c_defs = []
    if is_pg and is_c:
        def add_def(name, start, body_start, end):
            body = clean[body_start:end]
            d_hits = sorted({dm.group(0).split("(")[0].strip() for dm in C_DIRECT_ERR_RE.finditer(body)})
            p_hits = sorted({pm.group(0).split("(")[0].strip() for pm in C_PG_THROW_RE.finditer(body)})
            if "MCXT_ALLOC_NO_OOM" in body:
                p_hits = [h for h in p_hits if h != "MemoryContextAllocExtended"]
            c_defs.append((name, line_of(start), d_hits, p_hits, body if (d_hits or p_hits) else None))

        for m in C_R3_FN_RE.finditer(clean):
            end = find_balanced(clean, m.end() - 1)
            if end > 0:
                add_def(m.group(1), m.start(), m.end(), end)
        for m in C_FN_DEF_RE.finditer(clean):
            hdr, name = m.group(1), m.group(2)
            if re.search(r"\bstatic\b", hdr) or name in ("if", "for", "while", "switch", "R3_FN"):
                continue
            end = find_balanced(clean, m.end() - 1)
            if end > 0:
                add_def(name, m.start(), m.end(), end)
    null_args = scan_c_null_args(clean, rel, line_of) if is_pg else []
    return (rel, raw_mul, unsafe_api, old_guards, banned_c_str, stats_hook, macro_defs, c_defs, null_args)


def scan_one_rs_file(rel, raw_bytes):
    """Pure per-file scanner for one rust/crates/**/*.rs file."""
    parts = rel.split("/")[2:]
    crate = parts[0]
    raw = raw_bytes.decode("utf-8", errors="ignore")
    clean = strip_rs(raw)
    line_of = line_index(clean)

    gates = defaultdict(list)
    audit = defaultdict(list)

    for m in OFFSET_HELPER_RE.finditer(clean):
        gates["offset_helper"].append({
            "file": rel, "line": line_of(m.start()),
            "detail": f"replace {m.group()} with typed fields or bounded slices",
        })
    if len(parts) < 2 or parts[1] != "src":
        return (crate, dict(gates), {}, (0, 0, 0, 0, 0, 0, 0, 0), (), False)

    lines = clean.splitlines()
    imported_syms = set()

    # Locate extern "..." { ... } block spans (for static mut & C import extraction)
    extern_spans = []
    for em in EXTERN_BLOCK_RE.finditer(clean):
        end = find_balanced(clean, em.end() - 1)
        if end > 0:
            extern_spans.append((em.start(), end))
            if crate in FFI_CRATES:
                body = clean[em.end():end]
                pos = 0
                for fm in EXTERN_FN_DECL_RE.finditer(body):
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
                    imported_syms.add(sym)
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
    cvoid_count = len(CVOID_PTR_RE.findall(clean))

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

    # Memory-safety hardening gates (h)-(u) over non-test source code
    prod = strip_cfg_test(clean)
    prod_lines = prod.splitlines()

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

    # (j) Vec::set_len: unsafe, so a file without `unsafe` can only mean File::set_len
    for m in VEC_SET_LEN_RE.finditer(prod) if "unsafe" in prod else ():
        audit["vec_set_len"].append({
            "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0),
        })

    # (k) unaligned int/float pointer cast derefs
    for pos, snippet in find_unaligned_int_cast_derefs(prod):
        audit["unaligned_int_cast_deref"].append({
            "file": rel, "crate": crate, "line": line_of(pos), "detail": snippet,
        })

    # (l) Drop allocations across diverging PG raise calls
    drop_hits = find_drop_across_diverge(prod, rel, crate, line_of)
    if drop_hits:
        audit["drop_across_diverge"].extend(drop_hits)

    # (m)-(p) Zero get_unchecked, MaybeUninit::assume_init*, ptr::write_bytes, aligned ptr::read/write on cast
    for key, pat in (
        ("get_unchecked", GET_UNCHECKED_RE),
        ("assume_init", ASSUME_INIT_RE),
        ("ptr_write_bytes", PTR_WRITE_BYTES_RE),
    ):
        for m in pat.finditer(prod):
            audit[key].append({"file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0)})
    if not (rel.endswith("sift-pg-base/src/guard.rs") or rel.endswith("sift-pg-base/src/pg/frame.rs")):
        for m in ALIGNED_PTR_RW_CAST_RE.finditer(prod):
            audit["aligned_ptr_rw_cast"].append({"file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0)})

    # (r) raw copy_nonoverlapping outside sift-pg-base/src/guard.rs
    if not rel.endswith("sift-pg-base/src/guard.rs"):
        for m in COPY_NONOVERLAPPING_RE.finditer(prod):
            audit["raw_copy_nonoverlapping"].append({
                "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0).strip(),
            })

    # (s) unguarded CStr::from_ptr( without nearby is_null() / c"..." / .as_ptr()
    for m in CSTR_FROM_PTR_RE.finditer(prod):
        ln = line_of(m.start())
        ctx = "\n".join(prod_lines[max(0, ln - 13):ln])
        if not CSTR_GUARD_RE.search(ctx):
            audit["unguarded_cstr_from_ptr"].append({
                "file": rel, "crate": crate, "line": ln, "detail": "CStr::from_ptr without nearby null guard",
            })

    # (t) raw mcxt_switch / MemoryContextSwitchTo outside sift-pg-base/src/pg/{mcxt,try_call}.rs
    if not (crate == "sift-pg-sys" or rel.endswith("sift-pg-base/src/pg/mcxt.rs") or rel.endswith("sift-pg-base/src/pg/try_call.rs")):
        for m in RAW_MCXT_SWITCH_RE.finditer(prod):
            audit["raw_mcxt_switch"].append({
                "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0).strip(),
            })

    # (u) hand-rolled `while lo < hi` binary search
    for m in WHILE_BSEARCH_RE.finditer(prod):
        audit["while_bsearch"].append({
            "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0).strip(),
        })

    # (w) raw Box::from_raw outside sift-pg-base/src/guard.rs and the modules that keep the state of a function in the MariaDB server and of a table in SQLite
    if not rel.endswith(("sift-pg-base/src/guard.rs", "sift-mariadb/src/server/function.rs", "sift-sqlite/src/sys/table_function.rs")):
        for m in BOX_FROM_RAW_RE.finditer(prod):
            audit["box_from_raw"].append({
                "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0).strip(),
            })

    # (x) inline opt_slice(_mut)(...cast::<T>()) with align > 1 type T
    for m in OPT_SLICE_CALL_RE.finditer(prod):
        call = prod[m.start():find_balanced(prod, m.end() - 1, "(", ")") + 1]
        if CAST_GT1_RE.search(call):
            audit["opt_slice_cast_gt1"].append({
                "file": rel, "crate": crate, "line": line_of(m.start()), "detail": " ".join(call.split())[:64],
            })

    # (y) manual bms_next(_member)(...) loops outside sift-pg-base/src/pg/ast.rs
    if not rel.endswith("sift-pg-base/src/pg/ast.rs") and crate != "sift-pg-sys":
        for m in MANUAL_BMS_NEXT_RE.finditer(prod):
            audit["manual_bms_next"].append({
                "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0).strip(),
            })

    # (z) deleted lcall! macro invocations
    for m in LCALL_MACRO_RE.finditer(prod):
        audit["lcall_macro"].append({
            "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0).strip(),
        })

    # (aa)-(af) additional avoidable-unsafe & UB gates + per-crate unsafe counts
    scan_rs_extra_ub(prod, rel, crate, line_of, audit)
    scan_dropped_pg_errors(prod, rel, crate, line_of, audit)
    scan_lost_errors(prod, rel, crate, line_of, audit)
    scan_null_refs(prod, rel, crate, line_of, audit)
    scan_guards(prod, rel, crate, line_of, audit)
    scan_shared_cells(prod, rel, crate, line_of, audit)
    scan_frozen_handles(prod, rel, crate, line_of, audit)
    nb, nf = count_unsafe_in_prod(prod)
    forbid_unsafe = bool(rel.endswith(f"{crate}/src/lib.rs") and FORBID_UNSAFE_RE.search(prod))

    opt_slice_calls = len(OPT_SLICE_RE.findall(prod))
    if crate in SLICE_ALIASES:
        opt_slice_calls += len(SLICE_ALIASES[crate].findall(prod))
    frp_total = 0
    frp_guarded = 0
    guarded_exports = 0
    unguarded_exports = 0

    if crate in FFI_CRATES:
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

        # (e1)/(q) opt_slice vs raw slice::from_raw_parts(_mut)
        is_raw_slice_prim = rel.endswith("sift-pg-base/src/guard.rs") or rel.endswith("sift-pg-sys/src/host.rs")
        if not is_raw_slice_prim:
            for m in FROM_RAW_RE.finditer(prod):
                frp_total += 1
                ln = line_of(m.start())
                audit["raw_from_raw_parts"].append({
                    "file": rel, "crate": crate, "line": ln,
                    "detail": "from_raw_parts_mut" if m.group(1) else "from_raw_parts",
                })
                ctx = "\n".join(lines[max(0, ln - 13):ln])
                if NULL_LEN_GUARD_RE.search(ctx):
                    frp_guarded += 1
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
                guarded_exports += 1
                continue
            unguarded_exports += 1
            ln = line_of(m.start())
            p_ops = [pm.group(0).rstrip("([{").strip() for pm in PANIC_OP_RE.finditer(body)]
            if p_ops:
                audit["unguarded_exports_panic_ops"].append({
                    "file": rel, "line": ln, "fn": name, "ops": sorted(set(p_ops)),
                })
            else:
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

    counts = (cvoid_count, nb, nf, opt_slice_calls, frp_total, frp_guarded, guarded_exports, unguarded_exports)
    return (crate, dict(gates), dict(audit), counts, tuple(sorted(imported_syms)), forbid_unsafe)


def scan_rust_safety(root, use_cache=True):
    rust_dir = root / "rust" / "crates"
    pg_dir = root / "postgres"
    inc_dir = root / "include"

    gates = {
        "offset_helper": [],
        "dropped_pg_error": [],
        "lost_error": [],
        "null_ref": [],
        "transmute": [],
        "raw_read_write_at": [],
        "static_mut_ret": [],
        "rust_static_mut": [],
        "bag_slot": [],
        "c_void_ratchet": [],
        "opt_slice_ratchet": [],
        "untyped_pg_ffi_int": [],
        "unsafe_ratchet": [],
        "forbid_unsafe_floor": [],
    }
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
        "get_unchecked": [],
        "assume_init": [],
        "ptr_write_bytes": [],
        "aligned_ptr_rw_cast": [],
        "raw_from_raw_parts": [],
        "raw_copy_nonoverlapping": [],
        "unguarded_cstr_from_ptr": [],
        "raw_mcxt_switch": [],
        "while_bsearch": [],
        "banned_c_str_fn": [],
        "box_from_raw": [],
        "opt_slice_cast_gt1": [],
        "manual_bms_next": [],
        "lcall_macro": [],
        "vec_from_raw_parts": [],
        "string_from_raw_parts": [],
        "unwrap_expect_panic": [],
        "list_items_self_recursion": [],
        "pg_own_box_drop_mismatch": [],
        "pg_hook_uninit_vardata_rel": [],
        "try_status_macro": [],
        "pg_op_dispatch": [],
        "status_of_calls": [],
        "while_idx_loop": [],
        "req_macro": [],
        "res_sift_status": [],
        "c_raw_mul_alloc": [],
        "c_banned_unsafe_api": [],
        "option_raw_ptr_some_null": [],
        "host_out_ptr_autoderef_cast": [],
        "cstring_as_ptr_dangling": [],
        "dropped_pg_error": [],
        "pg_aliases": [],
        "pg_readers": [],
        "pg_signatures": [],
        "pg_candidates": [],
        "lost_error": [],
        "ref_params": [],
        "null_args": [],
        "ref_fields": [],
        "raw_methods": [],
        "eager_refs": [],
        "hook_types": [],
        "hook_fields": [],
        "old_guard": [],
        "guard_owned_local": [],
        "shared_cell": [],
        "frozen_handle": [],
        "raw_record_bytes": [],
    }

    c_items = []
    for c_dir in (pg_dir, inc_dir):
        if not c_dir.is_dir():
            continue
        for pat in ("*.c", "*.h"):
            for p in sorted(c_dir.rglob(pat)):
                c_items.append((p.relative_to(root).as_posix(), p))

    macro_bodies = defaultdict(list)
    c_defs = defaultdict(list)
    for rel, raw_mul, unsafe_api, old_guards, banned_c_str, stats_hook, mdefs, fdefs, c_nulls in map_files(
        "rust-ffi-safety-c", TOOL_FILES, c_items, scan_one_c_file, use_cache=use_cache, pool_min=128
    ):
        audit["null_args"].extend(c_nulls)
        if raw_mul:
            audit["c_raw_mul_alloc"].extend(raw_mul)
        if unsafe_api:
            audit["c_banned_unsafe_api"].extend(unsafe_api)
        if old_guards:
            audit["old_guard"].extend(old_guards)
        if banned_c_str:
            audit["banned_c_str_fn"].extend(banned_c_str)
        if stats_hook:
            audit["pg_hook_uninit_vardata_rel"].extend(stats_hook)
        for nm, body in mdefs:
            macro_bodies[nm].append(body)
        for nm, line, d_hits, p_hits, body in fdefs:
            c_defs[nm].append((rel, line, d_hits, p_hits, body))

    if not rust_dir.is_dir():
        return gates, audit

    slice_counts = Counter()
    cvoid_counts = Counter()
    unsafe_blocks = Counter()
    unsafe_fns = Counter()
    forbid_crates = set()
    imported_c_syms = defaultdict(set)

    rs_items = [(p.relative_to(root).as_posix(), p) for p in sorted(rust_dir.rglob("*.rs"))]
    for (rel, _), (crate, f_gates, f_audit, counts, imp_syms, forbid_unsafe) in zip(
        rs_items,
        map_files("rust-ffi-safety-rs", TOOL_FILES, rs_items, scan_one_rs_file, use_cache=use_cache),
    ):
        for k, v in f_gates.items():
            gates[k].extend(v)
        for k, v in f_audit.items():
            audit[k].extend(v)
        cvoid, nb, nf, opt_slice, frp_total, frp_guarded, guarded_exp, unguarded_exp = counts
        if cvoid:
            cvoid_counts[crate] += cvoid
        if nb:
            unsafe_blocks[crate] += nb
        if nf:
            unsafe_fns[crate] += nf
        if opt_slice:
            slice_counts[crate] += opt_slice
        if frp_total:
            audit["from_raw_parts_total"] += frp_total
        if frp_guarded:
            audit["from_raw_parts_guarded"] += frp_guarded
        if guarded_exp:
            audit["guarded_exports_total"] += guarded_exp
        if unguarded_exp:
            audit["unguarded_exports_total"] += unguarded_exp
        for sym in imp_syms:
            imported_c_syms[sym].add(rel)
        if forbid_unsafe:
            forbid_crates.add(crate)

    check_dropped_pg_errors(root, audit, gates)
    check_lost_errors_and_nulls(root, audit, gates)

    # (e2) C functions imported by FFI crates whose C definition throws without SIFT_HOST_TRY / PG_TRY
    if pg_dir.is_dir() and imported_c_syms:
        try_re = build_try_re(macro_bodies)
        for sym in sorted(imported_c_syms):
            defs = c_defs.get(sym)
            if not defs:
                continue
            audit["c_hooks_checked"] += 1
            for cfile, cline, d_hits, p_hits, body in defs:
                if body is None or try_re.search(body):
                    continue
                importers = sorted(imported_c_syms[sym])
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

    audit["opt_slice_by_crate"] = dict(sorted(slice_counts.items()))
    audit["opt_slice_calls"] = sum(slice_counts.values())
    baseline_path = root / OPT_SLICE_BASELINE_REL
    if baseline_path.is_file():
        gates["opt_slice_ratchet"] += growth(
            "opt_slice(_mut) calls", slice_counts, read_rows(baseline_path), 0, OPT_SLICE_BASELINE_REL
        )

    baseline_path = root / CVOID_BASELINE_REL
    for counts in (cvoid_counts, unsafe_blocks, unsafe_fns):
        counts.pop(DECLARATION_CRATE, None)

    audit["c_void_by_crate"] = dict(sorted((k, v) for k, v in cvoid_counts.items() if v > 0))
    audit["c_void_total"] = sum(cvoid_counts.values())
    if baseline_path.is_file():
        gates["c_void_ratchet"] += growth("*c_void count", cvoid_counts, read_rows(baseline_path), 0, CVOID_BASELINE_REL)

    audit["unsafe_blocks_by_crate"] = dict(sorted(unsafe_blocks.items()))
    audit["unsafe_fns_by_crate"] = dict(sorted(unsafe_fns.items()))
    audit["unsafe_blocks_total"] = sum(unsafe_blocks.values())
    audit["unsafe_fns_total"] = sum(unsafe_fns.values())
    audit["forbid_unsafe_crates"] = sorted(forbid_crates)
    check_unsafe_baseline(root, unsafe_blocks, unsafe_fns, forbid_crates, gates)

    return gates, audit


def check_ratchets(root, audit):
    violations = []
    if (root / "postgres").is_dir() and audit["c_hooks_checked"] == 0:
        violations.append("(e2) postgres/ exists but 0 C definitions were checked; check scanner paths")
    for key, ceiling in RATCHET_CEILINGS.items():
        actual = len(audit[key])
        if actual > ceiling:
            violations.append(f"{key}={actual} exceeds ratchet ceiling {ceiling} (never regress; fix or guard new sites)")
    return violations
