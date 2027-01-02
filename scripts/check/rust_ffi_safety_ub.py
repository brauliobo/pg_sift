"""Additional avoidable-unsafe & memory-safety UB gates (aa)-(ay) for rust-ffi-safety.py."""

from __future__ import annotations

from collections import Counter
import re

from rust_ratchet import growth, read_rows

UNSAFE_BASELINE_REL = "scripts/check/rust-unsafe.baseline"
# Its functions are PostgreSQL's own interface, not C-style code of the library.
DECLARATION_CRATE = "sift-pg-sys"
FORBID_UNSAFE_FLOOR = 42

VEC_FROM_RAW_RE = re.compile(r"\bVec::from_raw_parts\s*\(")
STRING_FROM_RAW_RE = re.compile(r"\bString::from_raw_parts\s*\(")
PANIC_CALL_RE = re.compile(
    r"\.(?:unwrap|expect|unwrap_err|expect_err)\s*\("
    r"|\b(?:panic|unreachable|todo|unimplemented)!\s*[\(\[\{]"
)
LIST_HELPER_FN_RE = re.compile(
    r"\bfn\s+(list_items|slist_items|list_ints|list_oids|list_ptrs)\b[^{;]*\{"
)
PG_OWN_BOX_RE = re.compile(r"\bpg_own_box\s*\(")
OWN_IN_CX_RE = re.compile(r"\bown_in_cx\s*\(")
OWNED_DROP_RE = re.compile(r"\bowned_drop\s*\(")
STATS_HOOK_C_RE = re.compile(r"\b\w*(?:get_relation_stats_hook|get_index_stats_hook|stats_hook)\w*\b")
VARDATA_REL_C_RE = re.compile(r"\b(?:v|vardata)\s*->\s*rel\b")
VARDATA_REL_RS_RE = re.compile(r"\b(?:v|vardata)\.\s*rel\b|\(\*(?:v|vardata)\)\.\s*rel\b")
UNSAFE_BLOCK_RE = re.compile(r"\bunsafe\s*\{")
UNSAFE_FN_RE = re.compile(r'\bunsafe\s+(?:extern\s+"[^"]+"\s+)?fn\b')
FORBID_UNSAFE_RE = re.compile(r"#!\s*\[\s*forbid\s*\(\s*unsafe_code\s*\)\s*\]")
TRY_STATUS_RE = re.compile(r"\btry_status!\s*\(")
PG_OP_DISPATCH_RE = re.compile(r"\b(?:pg_op|plan_op|cd_op|lock_op)\s*\(\s*\d+")
STATUS_OF_CALL_RE = re.compile(r"\bstatus_of\s*\(")
OLD_GUARD_RS_RE = re.compile(
    r"\b(?:pg_try|pg_try_call|try_pg|pg_try_eb|pg_try_eb_or|pg_try_in_mcxt_or|pg_try_out|c_try|host_try|host_out|try_in_frame"
    r"|call_eb|call_host|call_host_ptr|call_host_init|run_ffi|run_host_try|pg_result|pg_result_out|pg_rs_call|pg_rs_call_out"
    r"|host_result!|ffi_guard!|ffi_catch_or!|ffi_catch_keep!)\s*[({\[]"
)
OLD_GUARD_C_RE = re.compile(r"\b(?:SIFT_HOST_TRY|SIFT_LEAF_TRY|SIFT_LEAF_TRY_ERR|SIFT_PG_LEAF|PG_LEAF)\s*\(")
GUARD_CALL_RE = re.compile(r"(?<![\w.])(?:guard|guard_with)\s*\(")
OWNING_VALUE_RE = re.compile(
    r"\b(?:Vec|String|Box|Rc|Arc|VecDeque|HashMap|HashSet|BTreeMap|BTreeSet|CString)\s*(?:::\s*<[^>]*>\s*)?::\s*\w+"
    r"|\b(?:vec|format)!|\.\s*(?:to_vec|to_owned|to_string|into_boxed_slice|lock)\s*\(|\.\s*collect\s*(?:::|\()"
)
WHILE_IDX_LOOP_RE = re.compile(r"\bwhile\s+[a-z_]\w*\s*<\s*[a-z_0-9]")
REQ_MACRO_RE = re.compile(r"\breq!\s*\(")
RES_SIFT_STATUS_RE = re.compile(r"\bResult\s*<[^>\n]+,\s*(?:[a-zA-Z0-9_]+::)*SiftStatus\s*>")
C_ALLOC_FN_RE = re.compile(
    r"\b(?:palloc0?|repalloc0?|repalloc_extended|palloc_extended|palloc_aligned"
    r"|MemoryContextAlloc\w*|SIFT_REGROW(?:_IN)?)\s*\("
)
C_RAW_MUL_SIZEOF_RE = re.compile(
    r"\*\s*sizeof\b|\bsizeof\s*\((?:[^()]|\([^)]*\))*\)\s*\*"
)
C_BANNED_UNSAFE_API_RE = re.compile(
    r"\b(?:alloca|v?[fs]?scanf|ato(?:i|l|ll|f)|strncpy|strncat|vsprintf)\s*\("
)
FN_HEADER_UB_RE = re.compile(r"\bfn\s+([A-Za-z_]\w*)\s*(?:<|\()")
OPT_PTR_RET_RE = re.compile(r"\bOption\s*<\s*\*(?:const|mut)\b")
THEN_SOME_RE = re.compile(r"\.then_some\s*\(")
HOST_OUT_NULL_RE = re.compile(r"\b(?:host_out|(?:pg_)?result_out)\s*\(")
NULL_CLOSURE_RE = re.compile(
    r"\bptr::null(?:_mut)?\s*\(\s*\)\s*,\s*(?:move\s+)?\|\s*([A-Za-z_]\w*)\b[^|]*\|"
)
CSTRING_TEMP_RE = re.compile(
    r"\b(?:CString::(?:new|from_vec_unchecked|from_vec_with_nul(?:_unchecked)?)|cstring_lossy)\s*\("
)
IDENT_PREFIX_RE = re.compile(r"[A-Za-z_]\w*")


def _fn_body_span_ub(text, m):
    n = len(text)
    if text[m.end() - 1] == "<":
        gt = _find_balanced(text, m.end() - 1, "<", ">")
        if gt < 0:
            return -1, -1
        lp = gt + 1
        while lp < n and text[lp].isspace():
            lp += 1
        if lp >= n or text[lp] != "(":
            return -1, -1
    else:
        lp = m.end() - 1
    cp = _find_balanced(text, lp, "(", ")")
    if cp < 0:
        return -1, -1
    i = cp + 1
    while i < n and text[i] not in "{;":
        i += 1
    if i >= n or text[i] != "{":
        return -1, -1
    eb = _find_balanced(text, i, "{", "}")
    return (i, eb) if eb > 0 else (-1, -1)


OLD_GUARD_DETAIL = "takes no new callers: move the whole path to sift_pg_base::pg::guard and #[pg_entry], and delete its C"


def _find_balanced(text, open_idx, op="{", cl="}"):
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


SYNC_IMPL_RE = re.compile(r"\bunsafe\s+impl\s*(?:<[^>{]*>)?\s*Sync\s+for\s+(\w+)")
BACKEND_CELL_STATIC_RE = re.compile(r"\bstatic\s+\w+\s*:\s*(?:\w+::)*PgBackend(?:Cell|Lazy|Tls)\b")
BACKEND_CELL_RS = "sift-pg-base/src/backend_cell.rs"
SHARED_CELL_DETAIL = (
    "state that only looks safe to share: a pool worker can use it without a lock and no test build sees it. Give each "
    "thread its own (`thread_local!`), use an atomic, or declare backend state with `pg_backend_local!` or `PgBackendRaw`"
)


def scan_shared_cells(prod, rel, crate, line_of, audit):
    """(aw) Record `Sync` promised by hand for a type with a cell, and backend cells declared without their checked macro."""
    if rel.endswith(BACKEND_CELL_RS):
        return
    hits = [m.start() for m in BACKEND_CELL_STATIC_RE.finditer(prod)]
    for m in SYNC_IMPL_RE.finditer(prod):
        body = re.search(rf"\bstruct\s+{m.group(1)}\b[^;{{]*(?:;|\{{[^}}]*\}})", prod)
        if body and re.search(r"\b\w*Cell\b", body.group(0)):
            hits.append(m.start())
    for at in hits:
        audit["shared_cell"].append({"file": rel, "crate": crate, "line": line_of(at), "detail": SHARED_CELL_DETAIL})


FROZEN_HANDLE_RE = re.compile(
    r"\bstruct\s+\w+\s*[({]\s*(?:(?:pub(?:\([^)]*\))?\s+)?(?:\w+\s*:\s*)?"
    r"(?:\[[^\];]*;\s*(?P<none>0)\s*\]|(?:\w+::)*PhantomData<[^;{}]*?>)\s*,?\s*)+[)}]"
)
FROZEN_HANDLE_DETAIL = (
    "type that stands for an object of C without an `UnsafeCell`: the compiler takes a reference to it for memory that "
    "nobody writes, and deletes writes made through it. Declare it with `opaque_handle!` of sift-abi, or hold the zero "
    "size field in an `UnsafeCell`"
)


def scan_frozen_handles(prod, rel, crate, line_of, audit):
    """(ax) Record opaque types whose references the compiler takes for memory that never changes."""
    for m in FROZEN_HANDLE_RE.finditer(prod):
        if m.group("none"):
            audit["frozen_handle"].append({"file": rel, "crate": crate, "line": line_of(m.start()), "detail": FROZEN_HANDLE_DETAIL})


PG_BASELINE = "scripts/check/rust-dropped-pg-error.baseline"
PG_RETURN = re.compile(
    r"\s*->\s*(?:\w+::)*(?:Result\s*<[^;{}]*,\s*(?:\w+::)*(?:SiftError|PgError)\s*,?\s*>\s*(?=where\b|[{;])|CtResult\s*<)"
)
DROP_PREFIX = re.compile(r"\blet\s+(?:_|Ok\s*\([^;=]*?\))\s*=\s*|\bmatches!\s*\(\s*")
DROP_SUFFIX = re.compile(r"\.\s*(ok|is_ok|is_err|is_ok_and|unwrap_or(?:_else|_default)?)\s*\(")
MATCH_DROP_START = re.compile(r"\bmatch\s+")
MATCH_ERR_DROP = re.compile(r"\bErr\s*\(\s*_\w*\s*\)\s*=>\s*(?:false|None|0|Ok\s*\(\s*(?:false|None|0|\(\))\s*\)|\{\s*\})")
CLEANUP_CALLEE = re.compile(
    r"(?:close|free|delete|unlock|release|park|end|reset|destroy|drop|abort|leave|ereport|elog|warn|notice|progress|cleanup|cancel|detach)",
    re.I,
)
CRITICAL_DROP_FILES = frozenset({
    "rust/crates/sift-pg-agg-exec/src/abi/host_shims.rs",
    "rust/crates/sift-pg-agg-exec/src/filter/eval.rs",
    "rust/crates/sift-pg-agg-exec/src/pipe/exec.rs",
    "rust/crates/sift-pg-agg-plan/src/ile/util.rs",
    "rust/crates/sift-pg-agg-plan/src/plan/rewrites/plan.rs",
    "rust/crates/sift-pg-agg-plan/src/plan/rewrites/plan_compile.rs",
    "rust/crates/sift-pg-agg-plan/src/plan/scope/keys_cube/two_level_mat_cte_arm.rs",
    "rust/crates/sift-pg-col/src/scope/host_a2.rs",
    "rust/crates/sift-pg-col/src/scope/journal_helpers.rs",
    "rust/crates/sift-pg-f1/src/leaf/write_buffer_hooks.rs",
    "rust/crates/sift-pg-f1/src/track/row_changes.rs",
    "rust/crates/sift-pg-f1/src/track/track.rs",
    "rust/crates/sift-pg-f2-scope/src/scope/exec/run/execution.rs",
    "rust/crates/sift-pg-f2-scope/src/scope/exec/run/list_cube_dim.rs",
    "rust/crates/sift-pg-f2-scope/src/scope/exec/run/list_cube_overlay.rs",
    "rust/crates/sift-pg-table/src/leaf/lock/tier1.rs",
    "rust/crates/sift-pg-table/src/leaf/lock_ops.rs",
    "rust/crates/sift-pg-table/src/leaf/slot_fetch/ops.rs",
    "rust/crates/sift-pg-table/src/lock/row.rs",
    "rust/crates/sift-pg-table/src/lock/tier1.rs",
    "rust/crates/sift-pg-f2-storage/src/manifest/core_f2_wrap_mf.rs",
    "rust/crates/sift-pg-f2-storage/src/manifest/mf/rt_tail.rs",
    "rust/crates/sift-pg-runtime/src/root/col/dictcache.rs",
})
CAUGHT = set("pg_try pg_try_call try_pg c_try host_try host_out call_eb call_host call_host_ptr call_host_init host_result! guard guard_with".split())
CALL_NAME = re.compile(r"(?:(\.)|([A-Z]\w*)::)?\b(\w+!?)(?:::<[^;(){}]*>)?\s*$")
IMPL = re.compile(r"\b(?:impl|trait)\s*(?:<[^;{}]*?>\s*)?(?:\w+::)*([A-Z]\w*)[^;{}]*\{")
PG_DROP_DETAIL = "pass the PostgreSQL error on with `?`; return Ok(None) from the callee for a legitimate absence"


def scan_dropped_pg_errors(prod, rel, crate, line_of, audit):
    """Cache declarations and uses independently so signature changes also affect unchanged callers."""
    pairs, stack = {}, []
    for m in re.finditer(r"[(){}]", prod):
        if m[0] in "({":
            stack.append(m.start())
        elif stack:
            left = stack.pop()
            pairs[left] = m.start()
            pairs[m.start()] = left

    owners = [(m.start(), pairs[m.end()-1], m[1]) for m in IMPL.finditer(prod) if m.end()-1 in pairs]
    signatures = [[], []]
    for m in FN_HEADER_UB_RE.finditer(prod):
        lp = m.end() - 1
        if prod[lp] == "<":
            lp = prod.find("(", _find_balanced(prod, lp, "<", ">") + 1)
        if lp not in pairs:
            continue
        rp = pairs[lp]
        owner = next((ty for a, b, ty in owners if a < lp < b), "")
        method = re.match(r"\s*(?:&(?:'\w+)?\s*)?(?:mut\s+)?self\b", prod[lp+1:rp])
        name = ("." if method else "") + m[1]
        signatures[bool(PG_RETURN.match(prod, rp+1))].append((name, owner))
    audit["pg_signatures"].append((rel, crate, *signatures))
    audit["pg_aliases"].extend(re.findall(r"\b([A-Z]\w+) as ([A-Z]\w+)\b", prod))
    audit["pg_readers"].extend(re.findall(r"\bfn (\w+)\b[^;{}]*?\)\s*->\s*Option<(?:\w+::)*([A-Z]\w+)", prod))
    if not DROP_PREFIX.search(prod) and not DROP_SUFFIX.search(prod):
        return
    receivers = dict(re.findall(
        r"\b(\w+)\s*:\s*(?:&(?:'\w+)?\s*)?(?:mut\s+)?(?:impl\s+)?(?:\w+::)*([A-Z]\w*)\b", prod))
    receivers.update(re.findall(
        r"let (?:mut )?(\w+) = (?:&\*\w+\.cast::<)?(?:\w+::)*([A-Z]\w*)(?:::|>| \{)", prod))
    readers = dict(re.findall(r"let Some\((\w+)\) = (?:\w+::)*(\w+)\(", prod))

    bindings = {}
    for binding in re.finditer(r"\blet (\w+) = (?:unsafe\s*\{\s*)?(?:\w+::)*\w+\(", prod):
        close = pairs.get(binding.end() - 1)
        if close and re.match(r"\s*}?\s*;", prod[close+1:]):
            bindings.setdefault(binding[1], []).append((binding.start(), close))

    def call(end, status=False):
        prefix = prod[:end].rstrip().removesuffix("else").rstrip()
        if prefix.endswith("}"):
            prefix = prefix[:-1].rstrip()
        var = re.search(r"\b(\w+)$", prefix)
        if var:
            for start, close in reversed(bindings.get(var[1], [])):
                if close < var.start() and not re.search(rf"\b(?:fn |let {var[1]}\b)", prod[close:var.start()]):
                    prefix = prod[:close+1]
                    break
        if not prefix.endswith(")") or len(prefix)-1 not in pairs:
            return
        lp = pairs[len(prefix)-1]
        m = CALL_NAME.search(prod, max(0, lp-180), lp)
        if not m or status and m[3] not in CAUGHT:
            return
        owner = m[2] or ""
        if m[1]:
            receiver = re.search(r"(\w+)\s*$", prod[max(0, m.start()-100):m.start()])
            if receiver:
                var = receiver[1]
                owner = "Self" if var == "self" else receivers.get(var, "")
                if var in readers:
                    owner = "@" + readers[var]
        if owner == "Self":
            owner = next((ty for a, b, ty in owners if a < lp < b), "")
        if prod[m.start()-1:m.start()] == "$":
            return
        name = (m[1] or "") + m[3]
        audit["pg_candidates"].append((rel, crate, line_of(m.start(3)), name, owner))

    for m in DROP_SUFFIX.finditer(prod):
        if m[1] in ("is_ok", "is_err"):
            recv = re.search(r"\b(\w+)\s*$", prod[max(0, m.start() - 60):m.start()])
            if recv and re.search(rf"(?:\breturn\s+{recv[1]}\b|\b{recv[1]}\s*\?|\b{recv[1]}\s*\}})", prod[m.end():m.end() + 300]):
                continue
        if m[1] == "unwrap_or_else" and m.end() - 1 in pairs:
            body = prod[m.end():pairs[m.end() - 1]]
            if "write_error(" in body:
                continue
            ep = re.match(r"\s*\|\s*([a-zA-Z]\w*)\s*\|", body)
            if ep and re.search(rf"(?:=\s*Some\(\s*{ep[1]}\s*\)|\.set\(\s*Some\(\s*{ep[1]}\s*\)\s*\))", body):
                continue
        call(m.start(), m[1].startswith("is_"))
    for m in DROP_PREFIX.finditer(prod):
        pos = m.end()
        while pos < len(prod) and prod[pos] not in ";,{}?&|":
            if prod[pos] == "(" and pos in pairs:
                pos = pairs[pos]
            pos += 1
        if prod.startswith("unsafe", m.end()) and pos in pairs and prod[pos] == "{":
            pos = pairs[pos] + 1
            pos += len(prod[pos:]) - len(prod[pos:].lstrip())
        if m[0].startswith("matches"):
            if not re.match(r",\s*Ok\s*\(", prod[pos:]):
                continue
            arg = prod[m.end():pos].strip()
            if re.fullmatch(r"\w+", arg) and re.search(rf"(?:\breturn\s+{arg}\b|\b{arg}\s*\?|\b{arg}\.map\()", prod[pos:pos + 300]):
                continue
        if m[0].startswith("let") and pos < len(prod) and re.match(r"\{\s*return\s+Err\s*\(", prod[pos:]):
            continue
        if pos < len(prod) and prod[pos] != "?":
            call(pos)
    for m in MATCH_DROP_START.finditer(prod):
        pos = m.end()
        while pos < len(prod) and prod[pos] not in "{;":
            if prod[pos] == "(" and pos in pairs:
                pos = pairs[pos]
            pos += 1
        if pos < len(prod) and prod[pos] == "{" and pos in pairs:
            body = prod[pos + 1:pairs[pos]]
            if MATCH_ERR_DROP.search(body):
                call(pos)


def check_dropped_pg_errors(root, audit, gates):
    """Match visible types and require agreement among declarations at the nearest scope."""
    candidates = sorted(audit.pop("pg_candidates"))
    wanted = {name for _, _, _, name, _ in candidates}
    aliases = {alias: original for original, alias in audit.pop("pg_aliases")}
    readers = dict(audit.pop("pg_readers"))
    scopes = {}
    for rel, crate, other, pg in audit.pop("pg_signatures"):
        for scope in (rel, crate, None):
            index = scopes.setdefault(scope, {})
            for result, names in enumerate((other, pg)):
                for name, owner in names:
                    if name in wanted:
                        index.setdefault(name, set()).add((owner, result))
    path = root / PG_BASELINE
    limits = read_rows(path) if path.is_file() else {}
    counts = {}
    for rel, crate, line, name, owner in candidates:
        if owner.startswith("@"):
            owner = readers.get(owner[1:], "")
        for scope in (rel, crate, None):
            matches = set()
            for ty, pg in scopes[scope].get(name, ()):
                if name in (".try_call", ".try_run") and not ty:
                    visible = True
                elif owner:
                    visible = ty == owner or ty == aliases.get(owner)
                elif name.startswith("."):
                    visible = name == ".call" and not ty and scope is not None
                else:
                    visible = not ty
                if visible:
                    matches.add(pg)
            if not matches and name != "host_result!":
                continue
            if matches == {1} or name == "host_result!":
                item = {"file": rel, "crate": crate, "line": line, "detail": f"{name}: {PG_DROP_DETAIL}"}
                audit["dropped_pg_error"].append(item)
                counts[crate] = counts.get(crate, 0) + 1
                critical_non_cleanup = rel in CRITICAL_DROP_FILES and not CLEANUP_CALLEE.search(name)
                if critical_non_cleanup or counts[crate] > limits.get(crate, (0,))[0]:
                    gates["dropped_pg_error"].append(item)
            break


ERR_BUF_NEW = re.compile(
    r"\blet\s+(?:mut\s+)?(\w+)\s*(?::\s*(?:\w+::)*SiftErrBuf\w*\s*)?=\s*(?:\w+::)*SiftErrBuf(?:Uninit)?::\w+\(\)\s*;")
ERR_BUF_TEMP = re.compile(r"&mut\s+(?:\w+::)*SiftErrBuf(?:Uninit)?::\w+\(\)")
ERR_BUF_OUT = re.compile(r"(?:&mut|&raw\s+mut|addr_of_mut!\s*\()\s*$")
# A pointer kept for later, or a buffer handed over with the status it belongs to, is read there.
ERR_BUF_KEPT = re.compile(r"\blet\s+\w+\s*=\s*$")
ERR_BUF_SETTLED = re.compile(r"[(,]\s*(?:st|status)\w*\s*,\s*&mut\s*$")
LOST_ERROR_BASELINE = "scripts/check/rust-lost-error.baseline"  # lost errors, and known nulls as `null:callee`
LOST_ERROR_DETAIL = ("the host call reports its error into `{}` and nothing reads it: return Result and pass the error up "
                     "with `?`")
NULL_VALUE = r"(?:(?:core::|std::)?(?:ptr::)?null(?:_mut)?(?:::<[^()]*>)?\(\)|0\s+as\s+\*(?:const|mut)\s+[\w:]+)"
NULL_ARG = re.compile(rf"{NULL_VALUE}(?:\.cast(?:_mut|_const)?(?:::<[^()]*>)?\(\))*$")
NULL_LET = re.compile(rf"\blet\s+(\w+)\s*(?::[^=;]+)?=\s*{NULL_VALUE}\s*;")
STRUCT_LET = re.compile(r"\blet\s+(?:mut\s+)?(\w+)\s*=\s*(?:\w+::)*[A-Z]\w*\s*\{")
RAW_PARAM = re.compile(r"^\s*(?:mut\s+)?(\w+)\s*:\s*\*(?:const|mut)\b")
FREE_CALL = re.compile(r"(?<![\w.!:])(?:(?:(\w+)|<[^<>]*>)::)*([a-z_]\w*)\s*(?:::<[^;(){}]*>)?\(")
MAYBE_NULL_ARG = re.compile(rf"\.(?:map_or|unwrap_or)\(\s*{NULL_VALUE}|\belse\s*\{{\s*{NULL_VALUE}\s*\}}$")
CLOSURE_ARG = re.compile(r"\s*(?:move\s*)?\|")
EXTERN_BEFORE = re.compile(r'\bextern\s+"[^"\n]*"\s*$')
HOOK_ALIAS = re.compile(r'\btype\s+(\w+)\s*=\s*(?:Option<\s*)?(?:unsafe\s+)?extern\s+"[^"\n]*"\s*fn\s*\(')
HOOK_FIELD = re.compile(r":\s*(?:Option<\s*(?:\w+::)*([A-Z]\w*)\s*>|(?:\w+::)*([A-Z]\w*Fn)\b)")
FIELD_NAME = re.compile(r"\b(\w+)\s*$")
HOOK_LOCAL = re.compile(r"\blet\s+(?:Some\s*\(\s*)?(?:mut\s+)?(\w+)\s*\)?\s*=\s*(?:unsafe\s*\{\s*)?[&*()\w]*\.\s*(\w+)\b"
                        r"(?=\s*(?:\?|;|\}|else\b|\{|\)|\.\s*(?:ok_or|ok_or_else|expect|unwrap)\b))")
C_CALL = re.compile(r"\b(sift_\w+)\s*\(")
C_NULL_ARG = re.compile(r"(?:\([\w\s*]+\)\s*)?NULL$|\?[^?]*:\s*(?:\([\w\s*]+\)\s*)?NULL$")
NULL_REF_DETAIL = ("null reaches `{}`, which makes a reference of it: take Option<&T> there, or give the case without a "
                   "value its own type")


BODY_OR_END = re.compile(r"[{;]")


def _brackets(prod):
    """{open: close} of every bracket, in one pass: far cheaper than matching them one by one."""
    pairs, stack = {}, []
    for m in re.finditer(r"[(){}\[\]]", prod):
        if m[0] in "([{":
            stack.append(m.start())
        elif stack:
            pairs[stack.pop()] = m.start()
    return pairs


def _function_bodies(prod, pairs):
    for m in FN_HEADER_UB_RE.finditer(prod):
        lp = m.end() - 1
        if prod[lp] == "<":
            lp = prod.find("(", _find_balanced(prod, lp, "<", ">") + 1)
        rp = pairs.get(lp)
        stop = BODY_OR_END.search(prod, rp + 1) if rp else None
        if stop and stop[0] == "{" and stop.start() in pairs:
            yield m, prod[lp + 1:rp], stop.start(), prod[stop.start():pairs[stop.start()]]


def _split_args(text):
    parts, depth, last = [], 0, 0
    for i, c in enumerate(text):
        if c in "([{<":
            depth += 1
        elif c in ")]}" or c == ">" and text[i - 1:i] not in ("-", "="):
            depth -= 1
        elif c == "," and depth == 0:
            parts.append(text[last:i].strip())
            last = i + 1
    parts.append(text[last:].strip())
    return parts if parts[-1] else parts[:-1]


def scan_lost_errors(prod, rel, crate, line_of, audit):
    """(au) Record error buffers that a call writes and nobody reads."""
    if "SiftErrBuf" not in prod:
        return
    names = [(m.start(), m[1]) for m, _, _, _ in _function_bodies(prod, _brackets(prod))]

    def record(at, var):
        fn = next((name for start, name in reversed(names) if start < at), "")
        audit["lost_error"].append({"file": rel, "crate": crate, "line": line_of(at), "fn": fn,
                                    "detail": LOST_ERROR_DETAIL.format(var)})

    for m in ERR_BUF_TEMP.finditer(prod):
        record(m.start(), "a temporary")
    for m in ERR_BUF_NEW.finditer(prod):
        depth, end = 0, len(prod)
        for brace in re.finditer(r"[{}]", prod[m.end():]):
            depth += 1 if brace[0] == "{" else -1
            if depth < 0:
                end = m.end() + brace.start()
                break
        scope = re.split(rf"\blet\s+(?:mut\s+)?{m[1]}\b", prod[m.end():end])[0]
        uses = [u.start() for u in re.finditer(rf"(?<![\w.]){m[1]}\b(?!\s*:[^:])", scope)]
        written = [u for u in uses
                   if not ERR_BUF_SETTLED.search(scope, max(0, u - 60), u)
                   and (ERR_BUF_OUT.search(scope, max(0, u - 30), u)
                        or re.compile(r"\w+\.as_mut_ptr\(\)").match(scope, u)
                        and not ERR_BUF_KEPT.search(scope, max(0, u - 60), u))]
        if written and len(written) == len(uses):
            record(m.start(), m[1])


def _types(params):
    return tuple(re.sub(r"(?:\w+::)+|\s+", "", p.split(":", 1)[-1] if re.match(r"\s*(?:mut\s+)?\w+\s*:(?!:)", p) else p)
                 for p in _split_args(params))


def _is_null(arg):
    return not CLOSURE_ARG.match(arg) and bool(NULL_ARG.match(arg) or MAYBE_NULL_ARG.search(arg))


BRANCH_HEAD = re.compile(r"\b(?:if|match|else|while|for)\b|=>")
MATCH_ARM = re.compile(r"(?m)(?:^|(?<=[{,}]))\s*([\w:]+(?:\s*\|\s*[\w:]+)*)\s*=>")


MAKES_REF = re.compile(r"&\s*(?:mut\s+)?(?:\(\s*)?\*\s*(\w+)\b(?!\s*\.\s*add\b)|\bnew_unchecked\(\s*(\w+)\b")
NULL_TEST = re.compile(r"\b(\w+)\s*(?:\.\s*(?:is_null|as_ref|as_mut)\b|(?:==|!=)\s*(?:\w+::)*null)|"
                       r"\b(?:NonNull::new\(|match)\s*(\w+)\b")


EAGER_CALL = re.compile(r"\.(unwrap_or|map_or|then_some|or)\(")
EAGER_REF = re.compile(r"&\s*(?:mut\s+)?\*\s*((?:\w+\.)*\w+)(\(\))?")
STRUCT_BODY = re.compile(r"\bstruct\s+\w+[^;{()]*\{")
FIELD_DECL = re.compile(r"\b(\w+)\s*:\s*([^,\n]+)")
DEREF_TYPE = re.compile(r"&|(?:\w+::)*(?:Box|Vec|String|CString|Rc|Arc|Cow|ManuallyDrop)\b")
RAW_BINDING = re.compile(r"\b(\w+)\s*:\s*\*(?:const|mut)\b|\blet\s+(?:mut\s+)?(\w+)\s*=[^;]*\bas\s+\*(?:const|mut)\b")
RAW_METHOD = re.compile(r"\bfn\s+(\w+)\s*\(\s*&[^;{]*?\)\s*->\s*\*(?:const|mut)\b")
EAGER_DETAIL = ("`&*{}` is an eager argument: the raw pointer is dereferenced even when the fallback is not taken; "
                "use unwrap_or_else, map_or_else, then or or_else")


def scan_eager_refs(prod, rel, crate, line_of, audit, pairs):
    """(av) Collect references made from a dereference that `unwrap_or` and its like evaluate on every path."""
    structs = [prod[m.end():pairs.get(m.end() - 1, m.end())] for m in STRUCT_BODY.finditer(prod)]
    audit["ref_fields"].extend(
        (rel, crate, name, kind.startswith("*"), bool(DEREF_TYPE.match(kind)))
        for body in structs for name, kind in FIELD_DECL.findall(body))
    audit["raw_methods"].extend((crate, name) for name in RAW_METHOD.findall(prod))
    raw = {a or b for a, b in RAW_BINDING.findall(prod)}
    for call in EAGER_CALL.finditer(prod):
        close = pairs.get(call.end() - 1)
        args = _split_args(prod[call.end():close]) if close else []
        if not args or args[0].startswith("|"):
            continue
        if ref := EAGER_REF.match(args[0].removeprefix("Some(")):
            path = ref[1].split(".")
            audit["eager_refs"].append((rel, crate, line_of(call.start()), ref[1] + (ref[2] or ""), path[-1],
                                        bool(ref[2]), len(path) == 1 and ref[1] in raw))


def _arms(body):
    """(constant, start, end) of the numbered or named arms of each `match` in a body."""
    for match in re.finditer(r"\bmatch\b[^{};]*\{", body):
        close = _find_balanced(body, match.end() - 1)
        arms, depth, at = [], 0, match.end()
        for hit in MATCH_ARM.finditer(body, match.end(), close):
            depth += sum(1 if c in "{([" else -1 for c in body[at:hit.start(1)] if c in "{}()[]")
            at = hit.start(1)
            if depth == 0:
                arms.append(hit)
        for arm, after in zip(arms, [*arms[1:], None]):
            for name in arm[1].split("|"):
                yield name.strip().split("::")[-1], arm.end(), after.start() if after else close


def _branch(body, pos):
    """Whether only some paths through a function body reach `pos`."""
    depth, mark = 0, pos
    for i in range(pos - 1, 0, -1):
        c = body[i]
        if c in ")]}":
            if c == "}" and depth == 0 and BRANCH_HEAD.search(body, i, mark):
                return True
            depth += 1
        elif c in "([{":
            if depth:
                depth -= 1
                continue
            if BRANCH_HEAD.search(body, i, mark):
                return True
            if c == "{":
                head = max(body.rfind(ch, 0, i) for ch in ";{}")
                if BRANCH_HEAD.search(body, head + 1, i):
                    return True
            mark = i
        elif c == ";" and depth == 0:
            if BRANCH_HEAD.search(body, i, mark):
                return True
            mark = i
    return False


def scan_c_null_args(clean, rel, line_of):
    """(av) The NULLs that C passes to functions of the library, some of them written in Rust."""
    found = []
    for call in C_CALL.finditer(clean):
        close = _find_balanced(clean, call.end() - 1, "(", ")")
        args = clean[call.end():close]
        if "NULL" in args:
            found += [(rel, "", line_of(call.start()), call[1], i)
                      for i, arg in enumerate(_split_args(args)) if C_NULL_ARG.search(arg)]
    return found


def scan_null_refs(prod, rel, crate, line_of, audit):
    """(av) Collect raw parameters that become references, and the nulls handed to functions and hooks."""
    for alias in HOOK_ALIAS.finditer(prod):
        close = _find_balanced(prod, alias.end() - 1, "(", ")")
        audit["hook_types"].append((alias[1], _types(prod[alias.end():close])))
    for field in HOOK_FIELD.finditer(prod):
        if name := FIELD_NAME.search(prod, max(0, field.start() - 60), field.start()):
            audit["hook_fields"].append((name[1], field[1] or field[2]))
    pairs = _brackets(prod)
    scan_eager_refs(prod, rel, crate, line_of, audit, pairs)
    for m, params, start, body in _function_bodies(prod, pairs):
        raw = {hit[1]: i for i, p in enumerate(_split_args(params)) if (hit := RAW_PARAM.match(p))} if "*" in params else {}
        extern = EXTERN_BEFORE.search(prod, max(0, m.start() - 40), m.start())
        if not raw and not extern and "null" not in body:
            continue
        checked = {a or b for a, b in NULL_TEST.findall(body)} if raw else set()
        referenced, selected, arms = set(), [], None
        for ref in MAKES_REF.finditer(body) if raw else ():
            name = ref[1] or ref[2]
            if name not in raw or name in checked:
                continue
            arms = list(_arms(body)) if arms is None else arms
            chosen = [arm for arm, a, b in arms if a <= ref.start() < b]
            selected += [(arm, raw[name]) for arm in chosen]
            if not chosen and not _branch(body, ref.start()):
                referenced.add(raw[name])
        nulls = set(NULL_LET.findall(body))
        hooks = dict(HOOK_LOCAL.findall(body))
        for made in STRUCT_LET.finditer(body):
            fields = body[made.end():_find_balanced(body, made.end() - 1)]
            nulls |= {f"{made[1]}.{f}" for f, v in re.findall(r"(\w+)\s*:\s*([^,{}]+)", fields)
                      if NULL_ARG.match(v.strip()) and not re.search(rf"\b{made[1]}\.{f}\s*=[^=]", body)}
        passed = []
        wanted = re.compile("|".join(["null", *map(re.escape, [*nulls, *raw])]))
        for call in FREE_CALL.finditer(body):
            close = pairs.get(start + call.end() - 1, start) - start
            if not wanted.search(body, call.end(), max(close, call.end())):
                continue
            for i, arg in enumerate(_split_args(body[call.end():close])):
                if _is_null(arg) or arg in nulls:
                    at = line_of(start + call.start())
                    callee = "." + hooks[call[2]] if call[2] in hooks else f"{call[1] or ''}::{call[2]}"
                    op = _split_args(body[call.end():close])[0].split("::")[-1]
                    audit["null_args"].append((rel, crate, at, callee, i, op))
                elif (name := arg.split(".cast")[0]) in raw and name not in checked and not _branch(body, call.start()):
                    passed.append((raw[name], f"{call[1] or ''}::{call[2]}", i))
        if raw or extern:
            sig = _types(params) if extern else None
            audit["ref_params"].append((rel, crate, m[1], tuple(sorted(referenced)), tuple(passed), sig,
                                        tuple(selected)))


def write_lost_error_baseline(root, items):
    rows = Counter((item["file"], item["fn"]) for item in items)
    text = "# Error buffers written and never read, and nulls made into references, per function: only remove.\n"
    (root / LOST_ERROR_BASELINE).parent.mkdir(parents=True, exist_ok=True)
    (root / LOST_ERROR_BASELINE).write_text(text + "".join(f"{f}\t{fn}\t{n}\n" for (f, fn), n in sorted(rows.items())),
                                            encoding="utf-8")


def check_lost_errors_and_nulls(root, audit, gates):
    """Fail on lost errors outside the baseline, and on every null that a callee turns into a reference."""
    path = root / LOST_ERROR_BASELINE
    known = {}
    if path.is_file():
        for row in path.read_text(encoding="utf-8").splitlines():
            if row and not row.startswith("#"):
                file, fn, count = row.split("\t")
                known[file, fn] = int(count)
    def unknown(item):
        key = item["file"], item["fn"]
        known[key] = known.get(key, 0) - 1
        return known[key] < 0

    gates["lost_error"].extend(item for item in audit["lost_error"] if unknown(item))

    defs, externs = {}, {}
    for rel, crate, name, referenced, passed, sig, selected in audit.pop("ref_params"):
        for scope in (rel, crate, None):
            defs.setdefault((scope, name), []).append((rel, crate, set(referenced), passed, selected))
        if sig is not None:
            externs.setdefault(sig, []).append((rel, crate, name))
    types = dict(audit.pop("hook_types"))
    hooks = {}
    for field, alias in audit.pop("hook_fields"):
        if alias in types:
            hooks.setdefault("." + field, set()).add(types[alias])

    def resolve(rel, crate, path):
        module, _, name = path.rpartition("::")
        if module and module not in ("self", "Self"):
            within = [d for d in defs.get((None, name), []) if d[0].endswith((f"/{module}.rs", f"/{module}/mod.rs"))]
            if within:
                return within
        return next((defs[scope, name] for scope in (rel, crate, None) if (scope, name) in defs), [])

    def makes_reference(rel, crate, name, i, seen, op=""):
        found = resolve(rel, crate, name)
        if not found or (name, i) in seen:
            return False
        seen = seen | {(name, i)}
        return all(i in referenced or (op, i) in selected or any(makes_reference(r, c, callee, j, seen)
                                                                 for own, callee, j in passed if own == i)
                   for r, c, referenced, passed, selected in found)

    audit["null_ref"] = []
    for rel, crate, line, name, i, *op in sorted(set(audit.pop("null_args"))):
        targets = [t for sig in hooks.get(name, ()) for t in externs.get(sig, ())] or [(rel, crate, name)]
        for target in sorted(set(targets)):
            if makes_reference(*target, i, frozenset(), *op):
                callee = target[2].rpartition("::")[2]
                item = {"file": rel, "crate": crate or "postgres", "line": line, "fn": f"null:{callee}",
                        "detail": NULL_REF_DETAIL.format(callee)}
                audit["null_ref"].append(item)
                if unknown(item):
                    gates["null_ref"].append(item)
                break

    fields = {}
    for rel, crate, name, raw, derefs in audit.pop("ref_fields"):
        for scope in (rel, crate):
            fields.setdefault((scope, name), set()).add((raw, derefs))
    methods = set(audit.pop("raw_methods"))
    for rel, crate, line, expr, name, called, local_raw in audit.pop("eager_refs"):
        kinds = fields.get((rel, name)) or fields.get((crate, name)) or set()
        field_raw = any(raw for raw, _ in kinds) and not any(derefs for _, derefs in kinds)
        if local_raw or (called and (crate, name) in methods) or (not called and "." in expr and field_raw):
            item = {"file": rel, "crate": crate, "line": line, "fn": f"eager:{expr}",
                    "detail": EAGER_DETAIL.format(expr)}
            audit["null_ref"].append(item)
            if unknown(item):
                gates["null_ref"].append(item)


def scan_guards(prod, rel, crate, line_of, audit):
    """(au)-(av) Record calls of the guards that `guard` replaces, and owning values made inside a guarded closure."""
    for m in OLD_GUARD_RS_RE.finditer(prod):
        if not prod[max(0, m.start() - 8):m.start()].rstrip().endswith("fn"):
            audit["old_guard"].append({"file": rel, "crate": crate, "line": line_of(m.start()), "detail": OLD_GUARD_DETAIL})
    for m in GUARD_CALL_RE.finditer(prod):
        end = _find_balanced(prod, m.end() - 1, "(", ")")
        if prod[max(0, m.start() - 8):m.start()].rstrip().endswith("fn") or end < 0:
            continue
        for value in OWNING_VALUE_RE.finditer(prod, m.end(), end):
            audit["guard_owned_local"].append({
                "file": rel, "crate": crate, "line": line_of(value.start()),
                "detail": f"`{value.group(0)}` inside a guard is skipped by a PostgreSQL error: make the value before the guard "
                "and borrow it, or return plain data and make it after",
            })


_RECORD_SIZE = re.compile(r"\bsize_of\s*::\s*<\s*([^>]+)>\s*\(\s*\)|\bsize_of_val\s*\(")
_SCALAR = re.compile(r"\[?\s*(?:[ui](?:8|16|32|64|128|size)|f(?:32|64)|c_(?:u?int|u?char)|bool)(?:\s*;[^]]+\])?\s*$")
_BYTE_VIEW = re.compile(r"\b(?:opt_slice|raw_slice|from_raw_parts|bytes_of|as_bytes)\s*(?:::\s*<[^>]+>)?\s*\(")
_BYTE_SINK = re.compile(r"\b(?:\w*hash_bytes\w*|memcmp|bcmp|hash|crc32c|\w+\.update)\s*\(")
_BYTE_CAST = re.compile(r"\.cast\s*(?:::\s*<\s*(?:u8|i8|c_(?:u?char|void))\s*>)?\s*\(|\bas\s+\*(?:const|mut)\s+(?:u8|i8|c_char)")
_BINDING = re.compile(r"\blet\s+(?:mut\s+)?(\w+)\s*(?::[^=;]+)?=\s*$")


def scan_record_bytes(prod, rel, crate, line_of, audit):
    """Catch raw record views at the comparison or hash, including local byte bindings."""
    if not any(word in prod for word in ("size_of", "bytes_of")):
        return
    for match in re.finditer(r"\b(?:size_of(?:_val)?|bytes_of)\b", prod):
        size = _RECORD_SIZE.match(prod, match.start())
        if not size and match.group() != "bytes_of":
            continue
        if size and size[1] and _SCALAR.fullmatch(size[1]):
            continue
        start = prod.rfind(";", 0, match.start()) + 1
        prefix = prod[start:match.start()]
        start += max((m.end() for m in re.finditer(r"\bunsafe\s*\{|\{", prefix) if m.group() == "{"), default=0)
        end = prod.find(";", match.end())
        statement = prod[start:end if end >= 0 else len(prod)].split("\n}", 1)[0]
        before_size = prod[start:match.start()]
        if size and not (_BYTE_CAST.search(before_size) or re.search(r"\b(?:memcmp|bcmp|\w*hash_bytes\w*)\s*\(", before_size)):
            continue
        if not size and prod.endswith("bytemuck::", 0, match.start()):
            continue
        view = _BYTE_VIEW.search(statement)
        direct = _BYTE_SINK.search(statement)
        compared = view and re.search(r"==|!=", statement)
        if not direct and not compared:
            if not view or end < 0:
                continue
            binding = _BINDING.search(statement[:statement.rfind("=", 0, view.start()) + 1])
            if not binding or binding[1] == "_":
                continue
            name = re.escape(binding[1])
            uses = prod[end + 1:].split("\n}", 1)[0]
            usage = re.search(rf"\b{name}\b", uses)
            if not usage:
                continue
            expr = uses[uses.rfind(";", 0, usage.start()) + 1:].split(";", 1)[0]
            if not (_BYTE_SINK.search(expr) or re.search(rf"\b{name}\s*(?:==|!=)|(?:==|!=)\s*{name}\b", expr)):
                continue
        audit["raw_record_bytes"].append({
            "file": rel, "crate": crate, "line": line_of(match.start()),
            "detail": "Hash or compare fields, or encode initialized bytes. Raw record bytes require a no-padding proof such as bytemuck::NoUninit.",
        })


def scan_rs_extra_ub(prod, rel, crate, line_of, audit):
    """Run permanent avoidable-unsafe checks (aa)-(ae) on a stripped non-test Rust source."""
    scan_record_bytes(prod, rel, crate, line_of, audit)
    if not rel.endswith("sift-pg-base/src/guard.rs"):
        for m in VEC_FROM_RAW_RE.finditer(prod):
            audit["vec_from_raw_parts"].append({
                "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0).strip(),
            })
        for m in STRING_FROM_RAW_RE.finditer(prod):
            audit["string_from_raw_parts"].append({
                "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0).strip(),
            })

    if not (
        rel.endswith("sift-ffi/src/selftest.rs")
        or rel.endswith("sift-host/src/page_guard/xlog.rs")
    ):
        for m in PANIC_CALL_RE.finditer(prod):
            audit["unwrap_expect_panic"].append({
                "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0).strip(),
            })

    for m in LIST_HELPER_FN_RE.finditer(prod):
        fn_name = m.group(1)
        end_b = _find_balanced(prod, m.end() - 1)
        if end_b < 0:
            continue
        body = prod[m.end():end_b]
        if re.search(rf"(?<!::)\b(?:self\.)?{fn_name}\s*\(", body):
            audit["list_items_self_recursion"].append({
                "file": rel, "crate": crate, "line": line_of(m.start()),
                "detail": f"fn {fn_name} calls itself recursively",
            })

    if PG_OWN_BOX_RE.search(prod) and OWNED_DROP_RE.search(prod) and not OWN_IN_CX_RE.search(prod):
        m = OWNED_DROP_RE.search(prod)
        audit["pg_own_box_drop_mismatch"].append({
            "file": rel, "crate": crate, "line": line_of(m.start()),
            "detail": "file mixes pg_own_box (*mut SiftRsOwned) with owned_drop (*mut OwnedSlot) without own_in_cx",
        })

    if STATS_HOOK_C_RE.search(prod):
        for m in VARDATA_REL_RS_RE.finditer(prod):
            audit["pg_hook_uninit_vardata_rel"].append({
                "file": rel, "crate": crate, "line": line_of(m.start()),
                "detail": f"stats hook reads uninitialized output field `{m.group(0).strip()}`",
            })

    for key, pat in (
        ("try_status_macro", TRY_STATUS_RE),
        ("pg_op_dispatch", PG_OP_DISPATCH_RE),
        ("status_of_calls", STATUS_OF_CALL_RE),
        ("while_idx_loop", WHILE_IDX_LOOP_RE),
        ("req_macro", REQ_MACRO_RE),
        ("res_sift_status", RES_SIFT_STATUS_RE),
    ):
        for m in pat.finditer(prod):
            audit[key].append({
                "file": rel, "crate": crate, "line": line_of(m.start()), "detail": m.group(0).strip(),
            })

    if ".then_some" in prod and "Option" in prod:
        prod_lines = prod.splitlines()
        for m in FN_HEADER_UB_RE.finditer(prod):
            b, eb = _fn_body_span_ub(prod, m)
            if eb < 0 or not OPT_PTR_RET_RE.search(prod[m.start():b]):
                continue
            body = prod[b + 1:eb]
            for tm in THEN_SOME_RE.finditer(body):
                ln = line_of(b + 1 + tm.start())
                prev_stmt = re.split(r"[;{}]", body[:tm.start()])[-1]
                prev_line = prod_lines[ln - 2] if ln >= 2 else ""
                if "is_null()" not in prev_stmt and "is_null()" not in prev_line:
                    audit["option_raw_ptr_some_null"].append({
                        "file": rel, "crate": crate, "line": ln,
                        "detail": f"fn {m.group(1)} returns Option<*ptr> via .then_some(...) without is_null() guard",
                    })

    if "null" in prod and ".cast" in prod:
        for m in HOST_OUT_NULL_RE.finditer(prod):
            end = _find_balanced(prod, m.end() - 1, "(", ")")
            if end < 0:
                continue
            args = prod[m.end():end]
            cm = NULL_CLOSURE_RE.search(args)
            if not cm:
                continue
            var = cm.group(1)
            cbody = args[cm.end():]
            if re.search(rf"(?<![.\w]){re.escape(var)}\s*\.cast\s*(?:::<[^>]*>)?\s*\(", cbody):
                audit["host_out_ptr_autoderef_cast"].append({
                    "file": rel, "crate": crate, "line": line_of(m.start()),
                    "detail": f"`{var}.cast()` auto-derefs `&mut *mut T` (NULL); use `ptr::from_mut({var}).cast()`",
                })

    if ".as_ptr" in prod and ("CString::" in prod or "cstring_lossy" in prod):
        n = len(prod)
        for m in CSTRING_TEMP_RE.finditer(prod):
            end = _find_balanced(prod, m.end() - 1, "(", ")")
            if end < 0:
                continue
            i = end + 1
            while i < n:
                while i < n and prod[i].isspace():
                    i += 1
                if i < n and prod[i] == "?":
                    i += 1
                    continue
                if i < n and prod[i] == ".":
                    i += 1
                    while i < n and prod[i].isspace():
                        i += 1
                    im = IDENT_PREFIX_RE.match(prod, i)
                    if not im:
                        break
                    ident = im.group(0)
                    i = im.end()
                    while i < n and prod[i].isspace():
                        i += 1
                    if prod[i:i + 2] == "::":
                        j = i + 2
                        while j < n and prod[j].isspace():
                            j += 1
                        if j < n and prod[j] == "<":
                            gt = _find_balanced(prod, j, "<", ">")
                            if gt < 0:
                                break
                            i = gt + 1
                    while i < n and prod[i].isspace():
                        i += 1
                    if i < n and prod[i] == "(":
                        cp = _find_balanced(prod, i, "(", ")")
                        if cp < 0:
                            break
                        i = cp + 1
                        if ident == "as_ptr":
                            audit["cstring_as_ptr_dangling"].append({
                                "file": rel, "crate": crate, "line": line_of(m.start()),
                                "detail": f"temporary `{m.group(0).strip()}...)` immediately `.as_ptr()`'d without a `let` binding",
                            })
                            break
                    continue
                break


def scan_c_stats_hook_uninit_text(clean, rel, line_of):
    """(af) Flag reads of uninitialized VariableStatData->rel inside C stats hooks."""
    hits = []
    if not STATS_HOOK_C_RE.search(clean):
        return hits
    for m in re.finditer(r"\b\w*stats_hook\w*\s*\([^)]*VariableStatData\s*\*\s*(\w+)\s*\)\s*\{", clean):
        var = m.group(1)
        end_b = _find_balanced(clean, m.end() - 1)
        if end_b < 0:
            continue
        body = clean[m.end():end_b]
        for rm in re.finditer(rf"\b{re.escape(var)}\s*->\s*rel\b", body):
            hits.append({
                "file": rel, "crate": "postgres", "line": line_of(m.end() + rm.start()),
                "detail": f"stats hook reads uninitialized output field `{var}->rel`",
            })
    return hits


def scan_c_memory_safety_text(clean, rel, line_of):
    """(ao)-(ap), (au) Flag raw `* sizeof` in C allocations and banned unsafe C APIs in one C/H file."""
    raw_mul_hits, unsafe_api_hits, old_guards = [], [], []
    crate = rel.split("/", 1)[0]
    for m in C_ALLOC_FN_RE.finditer(clean):
        end = _find_balanced(clean, m.end() - 1, "(", ")")
        if end < 0:
            continue
        args = clean[m.end():end]
        if C_RAW_MUL_SIZEOF_RE.search(args):
            fn_name = m.group(0).rstrip("(").strip()
            one = " ".join(args.split())[:80]
            raw_mul_hits.append({
                "file": rel, "crate": crate, "line": line_of(m.start()),
                "detail": f"{fn_name}({one})",
            })
    for m in C_BANNED_UNSAFE_API_RE.finditer(clean):
        unsafe_api_hits.append({
            "file": rel, "crate": crate, "line": line_of(m.start()),
            "detail": m.group(0).strip(),
        })
    for m in OLD_GUARD_C_RE.finditer(clean):
        if not clean[max(0, m.start() - 8):m.start()].rstrip().endswith("define"):
            old_guards.append({"file": rel, "crate": crate, "line": line_of(m.start()), "detail": OLD_GUARD_DETAIL})
    return raw_mul_hits, unsafe_api_hits, old_guards


def count_unsafe_in_prod(prod):
    """Return (unsafe_block_count, unsafe_fn_count) for non-test Rust source."""
    return len(UNSAFE_BLOCK_RE.findall(prod)), len(UNSAFE_FN_RE.findall(prod))


def check_unsafe_baseline(root, unsafe_blocks, unsafe_fns, forbid_crates, gates):
    """Enforce per-crate unsafe block/fn ratchets and #![forbid(unsafe_code)] crate floor."""
    if len(forbid_crates) < FORBID_UNSAFE_FLOOR and (root / UNSAFE_BASELINE_REL).is_file():
        gates["forbid_unsafe_floor"].append({
            "file": "rust/crates", "line": 1,
            "detail": f"#![forbid(unsafe_code)] crates dropped from floor {FORBID_UNSAFE_FLOOR} to {len(forbid_crates)}",
        })
    baseline_path = root / UNSAFE_BASELINE_REL
    if not baseline_path.is_file():
        return
    rows = read_rows(baseline_path)
    gates["unsafe_ratchet"] += growth("unsafe {} blocks", unsafe_blocks, rows, 0, UNSAFE_BASELINE_REL)
    gates["unsafe_ratchet"] += growth("unsafe fn count", unsafe_fns, rows, 1, UNSAFE_BASELINE_REL)
