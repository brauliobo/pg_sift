"""Additional avoidable-unsafe & memory-safety UB gates (aa)-(ay) for rust-ffi-safety.py."""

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
        if m[0].startswith("matches") and not re.match(r",\s*Ok\s*\(", prod[pos:]):
            continue
        if pos < len(prod) and prod[pos] != "?":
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
                if counts[crate] > limits.get(crate, (0,))[0]:
                    gates["dropped_pg_error"].append(item)
            break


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
