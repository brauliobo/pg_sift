#!/usr/bin/env bash
# An ERROR reaches PG_CATCH() and PG_FINALLY() through errfinish(), which zeroed InterruptHoldoffCount and left the current memory context where the error was raised. In those blocks:
#   - a lock is released (UnlockReleaseBuffer, LockBuffer, LWLockRelease, sift_xlog_release/_abort_release/_done) only after the holdoff of the locks still held is given back: each release
#     resumes one interrupt holdoff, and on a zero count an Assert-enabled server aborts (and a release one wraps the count, so the backend never takes an interrupt again). A record of
#     core/xlog.h is given back with sift_xlog_catch_release(x, holdoff, extra) of core/f2/meta.h, any other lock after `InterruptHoldoffCount = Max(InterruptHoldoffCount, <saved> + <locks held>)`;
#   - FlushErrorState() runs after a MemoryContextSwitchTo() out of ErrorContext, which it resets;
#   - a cleanup that swallows its own errors (a *_quiet call) runs with interrupts held (HOLD_INTERRUPTS(), or the holdoff given back as above): with the count at zero a cancel that arrives
#     during it is raised inside it and flushed there, and the cancel is lost while the caller goes on holding its locks;
#   - a PG_CATCH that may swallow the error (flushes it and does not raise, or abort the transaction, on every path: a raise under an if is not one) is SIFT_PG_CATCH_QUIET of
#     core/sift.h, which gives back the holdoff and context of the try;
#   - the PG_CATCH of a *_quiet function gives back the InterruptHoldoffCount it was called with (`InterruptHoldoffCount = <saved>`): it returns normally, and its caller's
#     RESUME_INTERRUPTS() would find the count errfinish() zeroed.
# Inside any PG_TRY / PG_CATCH / PG_FINALLY / SIFT_HOST_TRY / SIFT_PG_TRY_QUIET / SIFT_PG_CATCH_QUIET / F2E_TRY / R3_PG_TRY / R3_TRY_VOID / F2A_TRY / F2B_TRY / R3_TRY / R3_TRY_BEGIN / SIFT_SHM_TRY / SIFT_ARENA_TRY / CC_SCRATCH_TRY block:
#   - never `return`, `goto` out of the block, or use top-level `break`/`continue` (outside an inner loop/`switch`): any early jump skips `PG_END_TRY()` and leaves `PG_exception_stack` dangling on a popped stack frame;
#   - any automatic local variable declared before the try block that is modified inside it and read in PG_CATCH()/PG_FINALLY() (or on an unguarded/error path after a swallowing try block) must be `volatile` (C11 7.13.2.1p3: siglongjmp clobbers non-volatile locals modified after sigsetjmp; GCC -Wclobbered misses cases under -O2/LTO).
# Anywhere: an ErrorData is thrown with sift_error_rethrow or sift_error_throw (core/pg.h), never ReThrowError or ThrowErrorData, which leave its file, function, domains and message id
# in the context of the copy.
#
#   scripts/check/pg-catch.sh                 the tracked sources of src/
#   scripts/check/pg-catch.sh --audit-volatile  also report unguarded post-try non-volatile locals after swallowing try blocks
#   scripts/check/pg-catch.sh --selftest
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
cd "$(dirname "$0")/../.."

check_tokens() {
	python3 -I - "$@" <<'PY'
from bisect import bisect_right
from pathlib import Path
import re
import sys


SPLICE = re.compile(r"\\[ \t]*\n")
ERR_TOKEN = re.compile(
    r"(?P<trivia>\s+|/\*.*?\*/|//[^\n]*)"
    r"""|"([^"\\\n]|\\[^\n])*"|'([^'\\\n]|\\[^\n])*'"""
    r"|[A-Za-z_]\w*|.",
    re.DOTALL,
)
JUMP_TOKEN = re.compile(
    r"(?P<pp>^[ \t]*#[^\n]*)"
    r"|(?P<trivia>[ \t\r\n]+|/\*.*?\*/|//[^\n]*)"
    r"""|(?P<lit>"([^"\\\n]|\\[^\n])*"|'([^'\\\n]|\\[^\n])*')"""
    r"|(?P<word>[A-Za-z_]\w*)"
    r"|(?P<punct>.)",
    re.DOTALL | re.MULTILINE,
)
BANNED = {"ReThrowError", "ThrowErrorData"}
ERRCTX = Path("postgres/include/core/pg.h")
WRAPPERS = {"rethrow": "ReThrowError", "throw": "ThrowErrorData"}
WRAPPER = re.compile(r"^sift_error_(rethrow|throw)\s*\(\s*const\s+ErrorData\s*\*\s*[A-Za-z_]\w*\s*\)\s*\{", re.MULTILINE)

# Block-style try openers: opener -> (closer, mid_clauses)
BLOCK_OPEN = {
    "PG_TRY": ("PG_END_TRY", {"PG_CATCH", "PG_FINALLY"}),
    "SIFT_PG_TRY_QUIET": ("SIFT_PG_END_TRY_QUIET", {"SIFT_PG_CATCH_QUIET"}),
    "SIFT_SHM_TRY": ("SIFT_SHM_END_TRY", {"SIFT_SHM_CATCH"}),
    "SIFT_HOST_TRY": ("SIFT_HOST_CATCH", set()),
    "R3_TRY": ("R3_CATCH", set()),
    "R3_TRY_BEGIN": ("R3_TRY_END", set()),
    "SIFT_ARENA_TRY": ("SIFT_ARENA_END", set()),
    "CC_SCRATCH_TRY": ("CC_SCRATCH_END", set()),
}

# Call-style try macros whose body is passed as macro arguments.
# "all_split" checks every comma-separated arg independently (e.g. F2E_TRY(body, on_err));
# an integer N skips the first N args and checks the remainder as one try body.
ARG_TRY = {
    "F2E_TRY": "all_split",
    "R3_PG_TRY": 1,
    "R3_TRY_VOID": 1,
    "F2B_TRY": 1,
    "F2A_TRY": 1,
    "F2A_ENT_CALL": 3,
}

# PostgreSQL and Sift loop-header macros that expand to for/while loops.
LOOP_MACROS = {
    "foreach", "foreach_ptr", "foreach_node", "foreach_int", "foreach_oid", "foreach_xid",
    "for_each_from", "for_each_cell", "for_both_cell",
    "forboth", "forthree", "forfour", "forfive",
    "dlist_foreach", "dlist_foreach_modify", "dlist_reverse_foreach",
    "slist_foreach", "slist_foreach_modify",
    "dclist_foreach", "dclist_foreach_modify",
    "SIFT_RETRY_LOOP",
    "SIFT_HT_FOREACH", "AGG_FOR_EACH_ROW", "PAR_EACH_ROW", "foreach_att_leaf",
}

TRY_TRIGGERS = set(BLOCK_OPEN) | set(ARG_TRY)


def wrapper_calls(source):
    openers = {match.end() - 1: WRAPPERS[match[1]] for match in WRAPPER.finditer(source)}
    depth = 0
    allowed = None
    for token in ERR_TOKEN.finditer(source):
        word = token[0]
        if word == "{":
            if depth == 0:
                allowed = openers.get(token.start())
            depth += 1
        elif word == "}":
            depth -= 1
        elif depth > 0 and word == allowed:
            yield token.start()


def skip_balanced(toks, i, end, open_ch="(", close_ch=")"):
    if i >= end or toks[i][1] != open_ch:
        return i
    depth = 0
    while i < end:
        v = toks[i][1]
        if v == open_ch:
            depth += 1
        elif v == close_ch:
            depth -= 1
            if depth == 0:
                return i + 1
        i += 1
    return i


def split_args(toks, lpar, rpar):
    args = []
    cur = lpar + 1
    dp = db = ds = 0
    i = cur
    while i < rpar:
        v = toks[i][1]
        if v == "(":
            dp += 1
        elif v == ")":
            dp -= 1
        elif v == "{":
            db += 1
        elif v == "}":
            db -= 1
        elif v == "[":
            ds += 1
        elif v == "]":
            ds -= 1
        elif v == "," and dp == 0 and db == 0 and ds == 0:
            args.append((cur, i))
            cur = i + 1
        i += 1
    if cur < rpar or args:
        args.append((cur, rpar))
    return args


class TryFrame:
    __slots__ = ("section", "closer", "mids", "loops", "switches", "labels", "gotos")

    def __init__(self, section, closer, mids):
        self.section = section
        self.closer = closer
        self.mids = mids
        self.loops = 0
        self.switches = 0
        self.labels = set()
        self.gotos = []


def check_try_jumps(filename, source, splices):
    nls = [m.start() for m in re.finditer("\n", source)]
    toks = []
    for m in JUMP_TOKEN.finditer(source):
        kind = m.lastgroup
        if kind in ("pp", "trivia"):
            continue
        pos = m.start()
        toks.append((kind, m[0], bisect_right(nls, pos) + bisect_right(splices, pos) + 1))

    n = len(toks)
    stack = []

    def report_return(line, section):
        print(f"{filename}:{line}: return inside {section} skips PG_END_TRY() and leaves PG_exception_stack dangling:"
              " record the result and return after the try/catch block")

    def report_break_continue(line, kw, section):
        print(f"{filename}:{line}: {kw} outside an inner loop/switch in {section} skips PG_END_TRY() and leaves PG_exception_stack dangling")

    def flush_gotos(frame):
        for gline, target, section in frame.gotos:
            if target not in frame.labels:
                print(f"{filename}:{gline}: goto {target} jumps out of {section}, skipping PG_END_TRY() and leaving PG_exception_stack dangling:"
                      " jump only to a label inside the same block or exit after the try/catch block")
        frame.labels.clear()
        frame.gotos.clear()

    def parse_range(i, end, stop_on_frame=None, stop_on_rbrace=False):
        while i < end:
            val = toks[i][1]
            if stop_on_frame is not None and (val == stop_on_frame.closer or val in stop_on_frame.mids):
                return i
            if val == "}":
                if stop_on_rbrace:
                    return i
                i += 1
                continue
            i = parse_stmt(i, end, stop_on_frame)
        return i

    def scan_expr_parens(lpar, rpar):
        j = lpar + 1
        while j < rpar:
            k, v, ln = toks[j]
            if v == "{" and j > lpar and toks[j - 1][1] == "(":
                j = parse_stmt(j, rpar, None)
                continue
            if k == "word" and (
                v in BLOCK_OPEN
                or (v in ARG_TRY and j + 1 < rpar and toks[j + 1][1] == "(")
                or (v == "SIFT_TEST_MUTANT" and j + 1 < rpar and toks[j + 1][1] == "(")
            ):
                j = parse_stmt(j, rpar, None)
                continue
            if stack and k == "word":
                f = stack[-1]
                if v == "return":
                    report_return(ln, f.section)
                elif v == "goto":
                    tgt = toks[j + 1][1] if j + 1 < rpar and toks[j + 1][0] == "word" else "*"
                    f.gotos.append((ln, tgt, f.section))
                elif v == "break" and f.loops == 0 and f.switches == 0:
                    report_break_continue(ln, "break", f.section)
                elif v == "continue" and f.loops == 0:
                    report_break_continue(ln, "continue", f.section)
            j += 1

    def parse_stmt(i, end, stop_on_frame=None):
        while i + 1 < end and toks[i][0] == "word" and toks[i][1] != "default" and toks[i + 1][1] == ":":
            if stack:
                stack[-1].labels.add(toks[i][1])
            i += 2
        if i >= end:
            return i
        kind, val, line = toks[i]
        if val == "}" or (stop_on_frame is not None and (val == stop_on_frame.closer or val in stop_on_frame.mids)):
            return i

        if val == "{":
            i += 1
            i = parse_range(i, end, stop_on_frame=stop_on_frame, stop_on_rbrace=True)
            if i < end and toks[i][1] == "}":
                i += 1
            return i

        if val == ";":
            return i + 1

        if kind == "word" and val in BLOCK_OPEN:
            closer, mids = BLOCK_OPEN[val]
            i += 1
            if i < end and toks[i][1] == "(":
                i = skip_balanced(toks, i, end)
            if i < end and toks[i][1] == ";":
                i += 1
            frame = TryFrame(val, closer, mids)
            stack.append(frame)
            while i < end:
                i = parse_range(i, end, stop_on_frame=frame, stop_on_rbrace=True)
                if i >= end:
                    break
                cur = toks[i][1]
                if cur in frame.mids:
                    flush_gotos(frame)
                    frame.section = cur
                    frame.loops = 0
                    frame.switches = 0
                    i += 1
                    if i < end and toks[i][1] == "(":
                        i = skip_balanced(toks, i, end)
                    if i < end and toks[i][1] == ";":
                        i += 1
                elif cur == frame.closer:
                    flush_gotos(frame)
                    i += 1
                    if i < end and toks[i][1] == "(":
                        i = skip_balanced(toks, i, end)
                    if i < end and toks[i][1] == ";":
                        i += 1
                    break
                else:
                    break
            flush_gotos(frame)
            stack.pop()
            return i

        if kind == "word" and val in ARG_TRY and i + 1 < end and toks[i + 1][1] == "(":
            lpar = i + 1
            after = skip_balanced(toks, lpar, end)
            rpar = after - 1
            args = split_args(toks, lpar, rpar)
            spec = ARG_TRY[val]
            if spec == "all_split":
                slices = args
            else:
                slices = [(args[spec][0], rpar)] if len(args) > spec else []
            for idx, (a_start, a_end) in enumerate(slices):
                sec = val if (spec != "all_split" or idx == 0) else f"{val} on_err"
                frame = TryFrame(sec, None, set())
                stack.append(frame)
                parse_range(a_start, a_end)
                flush_gotos(frame)
                stack.pop()
            i = after
            if i < end and toks[i][1] == ";":
                i += 1
            return i

        if kind == "word" and val == "SIFT_TEST_MUTANT" and i + 1 < end and toks[i + 1][1] == "(":
            lpar = i + 1
            after = skip_balanced(toks, lpar, end)
            rpar = after - 1
            args = split_args(toks, lpar, rpar)
            if len(args) >= 2:
                parse_range(args[1][0], rpar)
            i = after
            if i < end and toks[i][1] == ";":
                i += 1
            return i

        if kind == "word" and (val in ("for", "while", "switch") or (val in LOOP_MACROS and i + 1 < end and toks[i + 1][1] == "(")):
            is_switch = val == "switch"
            i += 1
            if i < end and toks[i][1] == "(":
                lpar = i
                i = skip_balanced(toks, lpar, end)
                scan_expr_parens(lpar, i - 1)
            if stack:
                if is_switch:
                    stack[-1].switches += 1
                else:
                    stack[-1].loops += 1
            i = parse_stmt(i, end, stop_on_frame)
            if stack:
                if is_switch:
                    stack[-1].switches -= 1
                else:
                    stack[-1].loops -= 1
            return i

        if kind == "word" and val == "do":
            i += 1
            if stack:
                stack[-1].loops += 1
            i = parse_stmt(i, end, stop_on_frame)
            if stack:
                stack[-1].loops -= 1
            if i < end and toks[i][1] == "while":
                i += 1
                if i < end and toks[i][1] == "(":
                    lpar = i
                    i = skip_balanced(toks, lpar, end)
                    scan_expr_parens(lpar, i - 1)
                if i < end and toks[i][1] == ";":
                    i += 1
            return i

        if kind == "word" and val == "if":
            i += 1
            if i < end and toks[i][1] == "(":
                lpar = i
                i = skip_balanced(toks, lpar, end)
                scan_expr_parens(lpar, i - 1)
            i = parse_stmt(i, end, stop_on_frame)
            if i < end and toks[i][1] == "else":
                i += 1
                i = parse_stmt(i, end, stop_on_frame)
            return i

        if kind == "word" and val == "else":
            return parse_stmt(i + 1, end, stop_on_frame)

        if kind == "word" and val == "case":
            i += 1
            dp = 0
            while i < end:
                v = toks[i][1]
                if v == "(":
                    dp += 1
                elif v == ")":
                    dp -= 1
                elif v == ":" and dp == 0:
                    return i + 1
                elif v in (";", "{", "}") and dp == 0:
                    return i
                i += 1
            return i

        if kind == "word" and val == "default" and i + 1 < end and toks[i + 1][1] == ":":
            return i + 2

        if kind == "word" and val == "return":
            if stack:
                report_return(line, stack[-1].section)
            i += 1
            while i < end and toks[i][1] not in (";", "}"):
                if toks[i][1] == "(":
                    i = skip_balanced(toks, i, end)
                elif toks[i][1] == "{":
                    i = skip_balanced(toks, i, end, "{", "}")
                else:
                    i += 1
            if i < end and toks[i][1] == ";":
                i += 1
            return i

        if kind == "word" and val == "goto":
            tgt = toks[i + 1][1] if i + 1 < end and toks[i + 1][0] == "word" else "*"
            if stack:
                stack[-1].gotos.append((line, tgt, stack[-1].section))
            i += 1
            while i < end and toks[i][1] not in (";", "}"):
                i += 1
            if i < end and toks[i][1] == ";":
                i += 1
            return i

        if kind == "word" and val == "break":
            if stack and stack[-1].loops == 0 and stack[-1].switches == 0:
                report_break_continue(line, "break", stack[-1].section)
            i += 1
            if i < end and toks[i][1] == ";":
                i += 1
            return i

        if kind == "word" and val == "continue":
            if stack and stack[-1].loops == 0:
                report_break_continue(line, "continue", stack[-1].section)
            i += 1
            if i < end and toks[i][1] == ";":
                i += 1
            return i

        saw_assign = False
        while i < end:
            k, v, _ = toks[i]
            if v == ";":
                return i + 1
            if v == "}":
                return i
            if stop_on_frame is not None and (v == stop_on_frame.closer or v in stop_on_frame.mids):
                return i
            if k == "word" and (v in BLOCK_OPEN or (v in ARG_TRY and i + 1 < end and toks[i + 1][1] == "(")):
                return i
            if v == "=":
                saw_assign = True
            if v == "(":
                lpar = i
                i = skip_balanced(toks, lpar, end)
                scan_expr_parens(lpar, i - 1)
                continue
            if v == "{":
                i = parse_stmt(i, end, stop_on_frame)
                if not saw_assign:
                    if i < end and toks[i][1] == ";":
                        i += 1
                    return i
                continue
            i += 1
        return i

    parse_range(0, n)


VTOK = re.compile(r"(?P<pp>^[ \t]*#[^\n]*)|(?P<trivia>[ \t\r\n]+|/\*.*?\*/|//[^\n]*)"
                  r"""|(?P<lit>"([^"\\\n]|\\[^\n])*"|'([^'\\\n]|\\[^\n])*')|(?P<word>[A-Za-z_]\w*)"""
                  r"|(?P<op><<=|>>=|\+=|-=|\*=|/=|%=|&=|\|=|\^=|\+\+|--|->|==|!=|<=|>=|&&|\|\||<<|>>)|(?P<punct>.)", re.DOTALL | re.MULTILINE)
CKW = {"auto","break","case","char","const","continue","default","do","double","else","enum","extern","float","for","goto","if","inline","int","long","register","restrict","return","short","signed","sizeof","static","struct","switch","typedef","union","unsigned","void","volatile","while","_Bool","_Complex","_Imaginary","_Atomic","_Thread_local","_Alignas","_Alignof","_Static_assert","__extension__","__restrict","__restrict__","__inline","__inline__","__volatile__","__attribute__","__typeof__","typeof","NULL","true","false","bool"}
QKW = {"const","register","auto","restrict","__restrict","__restrict__","inline","__inline","__inline__","_Atomic","_Thread_local","__extension__","PGDLLIMPORT"}
PKW = {"unsigned","signed","short","long","int","char","float","double","void","bool","_Bool"}
VKW = {"volatile","__volatile__"}
NDKW = {"return","if","else","for","while","do","switch","case","default","break","continue","goto","sizeof","typedef"}
AOPS = {"=","+=","-=","*=","/=","%=","&=","|=","^=","<<=",">>="}
RTFN = {"PG_RE_THROW","sift_error_rethrow","sift_error_throw","sift_uncommitted_guard_rethrow","ereport","elog","pg_re_throw","AbortCurrentTransaction"}
VOPEN = {k: BLOCK_OPEN[k] for k in ("PG_TRY","SIFT_PG_TRY_QUIET","SIFT_SHM_TRY","SIFT_HOST_TRY","R3_TRY","R3_TRY_BEGIN")}
VTRIG = set(VOPEN) | {"F2E_TRY"}
UPREV = {"","(",",","=","?",":","!",";","{","}","return","==","!="}


def find_top(t, i, e, stop):
    dp = db = ds = 0
    while i < e:
        v = t[i][1]
        if v == "(": dp += 1
        elif v == ")": dp -= 1
        elif v == "{":
            if dp == db == ds == 0 and v in stop: return i
            db += 1
        elif v == "}":
            if dp == db == ds == 0: return i
            db -= 1
        elif v == "[": ds += 1
        elif v == "]": ds -= 1
        elif dp == db == ds == 0 and v in stop: return i
        i += 1
    return i


def parse_decls(t, s, e):
    if s >= e or t[s][0] != "word" or t[s][1] in NDKW or t[s][1] in TRY_TRIGGERS: return []
    i, se, bv, saw = s, False, False, False
    while i < e:
        k, v, _ = t[i]
        if k == "word" and v in ("static","extern","typedef"): se = True; i += 1
        elif k == "word" and v in VKW: bv = True; i += 1
        elif k == "word" and v in QKW: i += 1
        elif k == "word" and v == "__attribute__": i = skip_balanced(t, i + 1, e) if i + 1 < e and t[i + 1][1] == "(" else i + 1
        elif k == "word" and v in ("struct","union","enum"):
            saw = True; i += 1 + (i + 1 < e and t[i + 1][0] == "word")
            if i < e and t[i][1] == "{": i = skip_balanced(t, i, e, "{", "}")
        elif k == "word" and v in PKW: saw = True; i += 1
        elif k == "word" and not saw and v not in CKW and i + 1 < e:
            nk, nv, _ = t[i + 1]
            if nv == "*":
                j = i + 1
                while j < e and (t[j][1] == "*" or (t[j][0] == "word" and t[j][1] in (QKW | VKW))): j += 1
                if j < e and t[j][0] == "word" and t[j][1] not in CKW: saw = True; i += 1; continue
                return []
            if nk == "word" and (nv not in CKW or nv in (QKW | VKW)): saw = True; i += 1; continue
            return []
        else: break
    if not saw or i >= e: return []
    out, cur = [], i
    while cur < e:
        j = find_top(t, cur, e, {","}); eq = find_top(t, cur, j, {"="})
        ls, vs, nm, nl, ar, p = -1, False, None, 0, False, cur
        while p < eq:
            k, v, ln = t[p]
            if v == "*": ls, vs, p = p, False, p + 1
            elif k == "word" and v in VKW:
                if ls >= 0: vs = True
                else: bv = True
                p += 1
            elif k == "word" and v in QKW: p += 1
            elif k == "word" and v == "__attribute__": p = skip_balanced(t, p + 1, eq) if p + 1 < eq and t[p + 1][1] == "(" else p + 1
            elif k == "word" and v not in CKW and nm is None: nm, nl, p = v, ln, p + 1
            elif v == "[": ar, p = True, skip_balanced(t, p, eq, "[", "]")
            elif v == "(":
                if nm is not None: nm = None; break
                r = skip_balanced(t, p, eq)
                for q in range(p + 1, r - 1):
                    qk, qv, qln = t[q]
                    if qv == "*": ls, vs = q, False
                    elif qk == "word" and qv in VKW: vs = True
                    elif qk == "word" and qv not in CKW: nm, nl = qv, qln
                p = r
            else: p += 1
        if nm is not None: out.append((nm, nl, vs if ls >= 0 else bv, ar, se))
        cur = j + 1
    return out


def rw_scan(t, s, e, outer, ov_trk=False):
    dw, at, rd, ov, sh = {}, {}, {}, set(), [set()]
    i, st, bd, cd = s, True, 0, 0
    while i < e:
        k, v, ln = t[i]
        if v == "{": bd += 1; sh.append(set()); st = True; i += 1; continue
        if v == "}": bd = max(0, bd - 1); (len(sh) > 1 and sh.pop()); st = True; i += 1; continue
        if v == ";": st = True; cd = 0 if bd <= 1 else cd; i += 1; continue
        if st and k == "word":
            if v in ("if","else","for","while","do","switch"): cd += 1; st = False; i += 1; continue
            j = find_top(t, i, e, {";"}); ds = parse_decls(t, i, j)
            if ds:
                p, dp, db, dk, eq = i, 0, 0, 0, False
                while p < j:
                    pk, pv, pl = t[p]
                    if pv == "(": dp += 1
                    elif pv == ")": dp -= 1
                    elif pv == "{": db += 1
                    elif pv == "}": db -= 1
                    elif pv == "[": dk += 1
                    elif pv == "]": dk -= 1
                    elif pv == "=" and dp == db == dk == 0: eq = True; p += 1; continue
                    elif pv == "," and dp == db == dk == 0: eq = False
                    if eq and pk == "word" and pv in outer and not any(pv in z for z in sh):
                        pr, nx = (t[p - 1][1] if p > i else ""), (t[p + 1][1] if p + 1 < j else "")
                        if pr not in (".","->"):
                            if pr == "&" and nx not in ("->","[") and (p - 2 < i or t[p - 2][1] in UPREV): at.setdefault(pv, pl)
                            elif pv not in ov: rd.setdefault(pv, pl)
                    p += 1
                sh[-1].update(d[0] for d in ds); i = j + (j < e and t[j][1] == ";"); st = True; continue
            st = False
        if k == "word" and v in outer and not any(v in z for z in sh):
            pr, nx = (t[i - 1][1] if i > s else ""), (t[i + 1][1] if i + 1 < e else "")
            if pr in (".","->") or (pr == "(" and i - 2 >= s and t[i - 2][1] == "sizeof"): i += 1; continue
            if pr == "*": (v not in ov and rd.setdefault(v, ln)); i += 1; continue
            if pr in ("++","--"): dw.setdefault(v, ln); (v not in ov and rd.setdefault(v, ln)); i += 1; continue
            if pr == "&" and (i - 2 < s or t[i - 2][1] in UPREV):
                if nx in ("->","["): (v not in ov and rd.setdefault(v, ln))
                else: at.setdefault(v, ln)
                i += 1; continue
            if nx == "=":
                dw.setdefault(v, ln)
                if ov_trk and bd <= 1 and cd == 0 and v not in rd and not any(t[r][0] == "word" and t[r][1] == v and (r == i + 2 or t[r - 1][1] not in (".","->")) for r in range(i + 2, find_top(t, i + 2, e, {";"}))):
                    ov.add(v)
                i += 1; continue
            if nx in AOPS or nx in ("++","--"): dw.setdefault(v, ln); (v not in ov and rd.setdefault(v, ln)); i += 1; continue
            if nx == ".":
                q = i + 1
                while q + 1 < e and t[q][1] == "." and t[q + 1][0] == "word":
                    q += 2
                    while q < e and t[q][1] == "[": q = skip_balanced(t, q, e, "[","]")
                if q < e and (t[q][1] in AOPS or t[q][1] in ("++","--")):
                    dw.setdefault(v, ln); (t[q][1] != "=" and v not in ov and rd.setdefault(v, ln)); i += 1; continue
            if v not in ov: rd.setdefault(v, ln)
        i += 1
    return dw, at, rd


def catch_rethrows(t, s, e):
    if s < e and t[s][1] == "{":
        r = skip_balanced(t, s, e, "{","}")
        if r == e or (r < e and t[r][1] == ";"): s, e = s + 1, r - 1
    d, c = 0, False
    while s < e:
        k, v, _ = t[s]
        if v == "{": d += 1
        elif v == "}": d -= 1
        elif d == 0:
            if k == "word" and v in ("if","else","for","while","do","switch","case","default"):
                c = True
                if v in ("if","for","while","switch") and s + 1 < e and t[s + 1][1] == "(": s = skip_balanced(t, s + 1, e); continue
            elif not c and k == "word" and v in RTFN:
                if v not in ("ereport","elog") or (s + 2 < e and t[s + 1][1] == "(" and t[s + 2][1] in ("ERROR","FATAL","PANIC")): return True
            elif v == ";": c = False
        s += 1
    return False


def unguarded_post(t, s, e, var, stv):
    if not stv: return rw_scan(t, s, e, {var: None}, True)[2].get(var)
    def send(p):
        if p < e and t[p][1] == "{": return skip_balanced(t, p, e, "{","}")
        j = find_top(t, p, e, {";"}); return j + (j < e and t[j][1] == ";")
    i = s
    while i < e:
        k, v, _ = t[i]
        if v == ";": i += 1; continue
        if v == "{":
            r = skip_balanced(t, i, e, "{","}"); h = unguarded_post(t, i + 1, r - 1, var, stv)
            if h is not None: return h
            i = r; continue
        if k == "word" and v == "if" and i + 1 < e and t[i + 1][1] == "(":
            ce = skip_balanced(t, i + 1, e); cs = " ".join(t[x][1] for x in range(i + 2, ce - 1))
            r = rw_scan(t, i + 2, ce - 1, {var: None})[2]
            if var in r: return r[var]
            te = send(ce); es, ee = (te + 1, send(te + 1)) if te < e and t[te][1] == "else" else (te, te)
            if f"{stv} == SIFT_STATUS_OK" in cs or f"SIFT_STATUS_OK == {stv}" in cs:
                if ee > es:
                    r = rw_scan(t, es, ee, {var: None}, True)[2]
                    if var in r: return r[var]
                    if any(t[x][1] in ("return","goto") for x in range(es, ee)): return None
                i = ee; continue
            if f"{stv} != SIFT_STATUS_OK" in cs or f"SIFT_STATUS_OK != {stv}" in cs:
                r = rw_scan(t, ce, te, {var: None}, True)[2]
                if var in r: return r[var]
                if any(t[x][1] in ("return","goto") for x in range(ce, te)): return None
                i = ee; continue
            r = rw_scan(t, ce, ee, {var: None})[2]
            if var in r: return r[var]
            i = ee; continue
        j = find_top(t, i, e, {";"}); st = [t[x][1] for x in range(i, j)]
        if "?" in st and ":" in st:
            qi, ci = i + st.index("?"), i + st.index(":"); lhs = " ".join(t[x][1] for x in range(i, qi))
            if f"{stv} == SIFT_STATUS_OK" in lhs or f"SIFT_STATUS_OK == {stv}" in lhs:
                r = rw_scan(t, i, qi, {var: None})[2] or rw_scan(t, ci + 1, j, {var: None})[2]
                if var in r: return r[var]
                i = j + 1; continue
            if f"{stv} != SIFT_STATUS_OK" in lhs or f"SIFT_STATUS_OK != {stv}" in lhs:
                r = rw_scan(t, i, ci, {var: None})[2]
                if var in r: return r[var]
                i = j + 1; continue
        r = rw_scan(t, i, j, {var: None}, True)[2]
        if var in r: return r[var]
        if k == "word" and v in ("return","goto"): return None
        i = j + 1
    return None


def check_try_volatile(filename, source, splices, audit_post):
    nls = [m.start() for m in re.finditer("\n", source)]
    t = [(m.lastgroup, m[0], bisect_right(nls, m.start()) + bisect_right(splices, m.start()) + 1) for m in VTOK.finditer(source) if m.lastgroup not in ("pp","trivia")]
    n, closers = len(t), {c for c, _ in VOPEN.values()}
    def rep(ln, mac, var, dl, ml, wh, rl):
        print(f"{filename}:{ln}: non-volatile local `{var}` (declared line {dl}) modified inside {mac} (line {ml}) and read {wh} (line {rl}): siglongjmp can clobber it under -O2/LTO; declare `{var}` volatile or guard post-try reads")
    def walk(s, e, bend, scs):
        def nv_map():
            m = {}
            for sc in scs: m.update(sc)
            return {nm: info for nm, info in m.items() if not (info[1] or info[2] or info[3])}
        i = s
        while i < e:
            k, v, ln = t[i]
            if v == "{": r = skip_balanced(t, i, e, "{","}"); scs.append({}); walk(i + 1, r - 1, bend, scs); scs.pop(); i = r; continue
            if v == ";": i += 1; continue
            if k == "word" and v in VOPEN:
                cl, mids = VOPEN[v]; tln, tm, stv = ln, v, None; i += 1
                if i < e and t[i][1] == "(":
                    af = skip_balanced(t, i, e)
                    if tm == "SIFT_HOST_TRY":
                        a = split_args(t, i, af - 1)
                        if len(a) >= 2 and a[1][1] - a[1][0] == 1: stv = t[a[1][0]][1]
                    i = af
                i += (i < e and t[i][1] == ";")
                secs, csec, ss, db, dt, ep = [], tm, i, 0, 0, i
                while i < e:
                    tk, tv, _ = t[i]
                    if tv == "{": db += 1
                    elif tv == "}":
                        if db == 0: break
                        db -= 1
                    elif tk == "word" and tv in VOPEN: dt += 1
                    elif dt > 0: dt -= (tk == "word" and tv in closers)
                    elif db == 0 and tk == "word" and tv in mids:
                        secs.append((csec, ss, i)); csec = tv; i += 1
                        if i < e and t[i][1] == "(": i = skip_balanced(t, i, e)
                        i += (i < e and t[i][1] == ";"); ss = i; continue
                    elif db == 0 and tk == "word" and tv == cl:
                        secs.append((csec, ss, i)); i += 1
                        if i < e and t[i][1] == "(":
                            af = skip_balanced(t, i, e)
                            if tm == "R3_TRY_BEGIN":
                                a = split_args(t, i, af - 1)
                                if len(a) >= 2 and a[1][1] - a[1][0] == 1: stv = t[a[1][0]][1]
                            i = af
                        i += (i < e and t[i][1] == ";"); ep = i; break
                    i += 1
                if secs:
                    nv = nv_map(); nv.pop(stv, None)
                    dw, at, _ = rw_scan(t, secs[0][1], secs[0][2], nv)
                    sw = tm in ("SIFT_HOST_TRY","SIFT_PG_TRY_QUIET","R3_TRY","R3_TRY_BEGIN")
                    for sn, a, b in secs[1:]:
                        cr = rw_scan(t, a, b, nv, True)[2]
                        if sn in ("PG_CATCH","SIFT_SHM_CATCH") and not catch_rethrows(t, a, b): sw = True
                        elif sn == "SIFT_PG_CATCH_QUIET" and catch_rethrows(t, a, b): sw = False
                        for var, rl in cr.items():
                            if var in dw: rep(tln, tm, var, nv[var][0], dw[var], f"in {sn}", rl)
                    if audit_post and sw and ep < bend:
                        for var, ml in sorted({**at, **dw}.items()):
                            rl = unguarded_post(t, ep, bend, var, stv)
                            if rl is not None: rep(tln, tm, var, nv[var][0], ml, f"after {cl}", rl)
                    for _, a, b in secs: scs.append({}); walk(a, b, bend, scs); scs.pop()
                continue
            if k == "word" and v == "F2E_TRY" and i + 1 < e and t[i + 1][1] == "(":
                af = skip_balanced(t, i + 1, e); a = split_args(t, i + 1, af - 1); ep = af + (af < e and t[af][1] == ";")
                if len(a) >= 2:
                    nv = nv_map(); dw = rw_scan(t, a[0][0], a[0][1], nv)[0]; cdw, _, cr = rw_scan(t, a[1][0], a[1][1], nv, True)
                    for var, rl in cr.items():
                        if var in dw: rep(ln, "F2E_TRY", var, nv[var][0], dw[var], "in F2E_TRY on_err", rl)
                    if audit_post and ep < bend:
                        for var, rl in rw_scan(t, ep, bend, nv, True)[2].items():
                            if var in dw and var not in cdw: rep(ln, "F2E_TRY", var, nv[var][0], dw[var], "after F2E_TRY", rl)
                i = ep; continue
            if k == "word" and v in ("for","while","if","switch"):
                i += 1
                if i < e and t[i][1] == "(":
                    af = skip_balanced(t, i, e)
                    if v == "for":
                        fd = parse_decls(t, i + 1, find_top(t, i + 1, af - 1, {";"}))
                        if fd:
                            scs.append({d[0]: d[1:] for d in fd}); i = af
                            if i < e and t[i][1] == "{": r = skip_balanced(t, i, e, "{","}"); walk(i + 1, r - 1, bend, scs); i = r
                            scs.pop(); continue
                    i = af
                continue
            if k == "word" and v in ("else","do"): i += 1; continue
            j = find_top(t, i, e, {";","{"})
            if j < e and t[j][1] == ";":
                for d in parse_decls(t, i, j): scs[-1][d[0]] = d[1:]
                i = j + 1
            else: i = j if j > i else i + 1
    i = 0
    while i < n:
        if t[i][1] == "(":
            rp = skip_balanced(t, i, n) - 1
            if rp + 1 < n and t[rp + 1][1] == "{" and i > 0 and t[i - 1][0] == "word" and t[i - 1][1] not in CKW and t[i - 1][1] not in TRY_TRIGGERS:
                fe = skip_balanced(t, rp + 1, n, "{","}")
                pd = {d[0]: d[1:] for a_s, a_e in split_args(t, i, rp) if a_s < a_e and not (a_e - a_s == 1 and t[a_s][1] == "void") for d in parse_decls(t, a_s, a_e)}
                walk(rp + 2, fe - 1, fe - 1, [pd]); i = fe; continue
        if t[i][1] == "{": i = skip_balanced(t, i, n, "{","}"); continue
        i += 1


audit_post = len(sys.argv) > 1 and sys.argv[1] == "--audit-volatile"
for filename in sys.argv[2 if audit_post else 1:]:
    path = Path(filename)
    source = path.read_text()
    splices, removed = [], 0
    for splice in SPLICE.finditer(source):
        splices.append(splice.start() - removed)
        removed += len(splice[0])
    source = SPLICE.sub("", source)
    if not audit_post and any(name in source for name in BANNED):
        allowed = set(wrapper_calls(source)) if path == ERRCTX else ()
        for token in ERR_TOKEN.finditer(source):
            if token[0] in BANNED and token.start() not in allowed:
                line = source.count("\n", 0, token.start()) + bisect_right(splices, token.start()) + 1
                print(f"{filename}:{line}: {token[0]} leaves error metadata in the context of its copy, which a frame it unwinds"
                      " can delete before the report reads it: use sift_error_rethrow or sift_error_throw (core/pg.h)")
    if not audit_post and any(name in source for name in TRY_TRIGGERS):
        check_try_jumps(filename, source, splices)
    if any(name in source for name in VTRIG):
        check_try_volatile(filename, source, splices, audit_post)
PY
}

# check FILE...: the lines of the files that break a rule, as FILE:LINE: text
check() {
	(( $# )) || return 0
	awk '
		FNR == 1 { inb = 0; incatch = 0; fn = "" }
		/^[ \t]*(\/?\*|\/\/)/ { next }
		/^[A-Za-z_][A-Za-z0-9_]*\(/ { fn = $0 }
		/SIFT_PG_CATCH_QUIET\(\)/ { inb = 1; incatch = 1; depth = 0; ctl = 0; restored = 1; switched = 1; held = 0; flushed = 0; thrown = 0; next }
		/PG_CATCH\([^)]*\)/ { incatch = 1 }
		/PG_CATCH\([^)]*\)|PG_FINALLY\([^)]*\)/ { inb = 1; depth = 0; ctl = 0; restored = 0; switched = 0; held = 0; flushed = 0; thrown = 0; next }
		/PG_END_TRY(_QUIET)?\([^)]*\)/ {
			if (incatch && !restored && fn ~ /_quiet\(/)
				print FILENAME ":" FNR ": a *_quiet function returns from PG_CATCH with the interrupt holdoff errfinish() zeroed, and its caller resumes one: restore InterruptHoldoffCount saved before PG_TRY()"
			else if (incatch && !restored && flushed && !thrown)
				print FILENAME ":" FNR ": a PG_CATCH that swallows the error goes on with the interrupt holdoff errfinish() zeroed, and a RESUME_INTERRUPTS() after it wraps the count: use SIFT_PG_TRY_QUIET / SIFT_PG_CATCH_QUIET (core/sift.h), which give back the holdoff and context of the try"
			inb = 0; incatch = 0; next }
		/FlushErrorState\(\)/ { flushed = 1 }
		!inb { next }
		depth == 1 && !ctl && !/^[ \t]*(if|else|for|while|do|case|default)([^A-Za-z0-9_]|$)/ && /PG_RE_THROW\(\)|sift_error_(re)?throw\(|ereport\(ERROR|elog\(ERROR|pg_re_throw\(|AbortCurrentTransaction\(\)/ { thrown = 1 }
		/InterruptHoldoffCount *=|sift_xlog_catch_release\(/ { restored = 1 }
		/MemoryContextSwitchTo\(/ { switched = 1 }
		/HOLD_INTERRUPTS\(\)/ { held = 1 }
		!restored && !held && /[A-Za-z0-9_]+_quiet\(/ {
			print FILENAME ":" FNR ": a cleanup that swallows its errors runs in PG_CATCH/PG_FINALLY with the interrupt holdoff errfinish() zeroed: a cancel raised inside it is flushed and lost; HOLD_INTERRUPTS() around it" }
		!restored && /(UnlockReleaseBuffer|LockBuffer|LWLockRelease|sift_xlog_release|sift_xlog_abort_release|sift_xlog_done)\(/ {
			print FILENAME ":" FNR ": a lock released in PG_CATCH/PG_FINALLY before the interrupt holdoff errfinish() zeroed is given back: call sift_xlog_catch_release (core/f2/meta.h) or restore InterruptHoldoffCount from a count saved before the locks were taken" }
		!switched && /FlushErrorState\(\)/ { print FILENAME ":" FNR ": FlushErrorState() in the error context: switch to the memory context of the caller first" }
		{ o = gsub(/\{/, "{"); depth += o - gsub(/\}/, "}"); ctl = /^[ \t]*(if|else|for|while)([^A-Za-z0-9_]|$)/ && !/[;{][ \t]*$/ }
	' "$@" && check_tokens "$@"
}

if [[ ${1:-} == --selftest ]]; then
	d=$(mktemp -d)
	trap 'rm -rf "$d"' EXIT
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tsift_xlog_abort(&x);\n\tUnlockReleaseBuffer(buf);\n\tPG_RE_THROW();\n}\nPG_END_TRY();\n' >"$d/a.c"
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tLWLockRelease(&t->lock);\n\tPG_RE_THROW();\n}\nPG_END_TRY();\n' >"$d/b.c"
	printf 'PG_TRY();\n{\n}\nPG_FINALLY();\n{\n\tsift_xlog_abort_release(x);\n}\nPG_END_TRY();\n' >"$d/c.c"
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tFlushErrorState();\n}\nPG_END_TRY();\n' >"$d/d.c"
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tsift_mf_free_created_quiet(rel, \&created);\n\tPG_RE_THROW();\n}\nPG_END_TRY();\n' >"$d/e.c"
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tMemoryContextSwitchTo(cx);\n\tFlushErrorState();\n}\nPG_END_TRY();\n' >"$d/g.c"
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tif (keep(geterrcode()))\n\t\tPG_RE_THROW();\n\tMemoryContextSwitchTo(cx);\n\tFlushErrorState();\n}\nPG_END_TRY();\n' >"$d/h.c"
	printf 'PG_TRY(2);\n{\n}\nPG_CATCH(2);\n{\n\tMemoryContextSwitchTo(cx);\n\tFlushErrorState();\n\tif (bad)\n\t{\n\t\tsift_error_rethrow(e);\n\t}\n}\nPG_END_TRY(2);\n' >"$d/i.c"
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tMemoryContextSwitchTo(cx);\n\te = CopyErrorData();\n\tFlushErrorState();\n\tReThrowError(e);\n}\nPG_END_TRY();\n' >"$d/j.c"
	printf 'static void\nraise_read(ErrorData *const *read, int col)\n{\n\tThrowErrorData(read[col]);\n}\n' >"$d/k.c"
	printf 'void\nfree_quiet(Relation rel)\n{\n\tPG_TRY();\n\t{\n\t}\n\tPG_CATCH();\n\t{\n\t\tMemoryContextSwitchTo(cx);\n\t\tFlushErrorState();\n\t}\n\tPG_END_TRY();\n}\n' >"$d/f.c"
	printf '%s\n' 'PG_TRY();' '{' '	UnlockReleaseBuffer(buf);' '}' 'PG_CATCH();' '{' '	/* UnlockReleaseBuffer(buf) */' '	sift_xlog_catch_release(x, holdoff, buf0);' \
		'	PG_RE_THROW();' '}' 'PG_END_TRY();' 'LWLockRelease(&t->lock);' 'PG_TRY();' '{' '}' 'PG_CATCH();' '{' '	InterruptHoldoffCount = Max(InterruptHoldoffCount, holdoff + 1);' \
		'	LWLockRelease(&t->lock);' '	MemoryContextSwitchTo(cx);' '	FlushErrorState();' '}' 'PG_END_TRY();' \
		'PG_TRY();' '{' '}' 'PG_CATCH();' '{' '	HOLD_INTERRUPTS();' '	sift_mf_free_created_quiet(rel, &created);' '	RESUME_INTERRUPTS();' '	PG_RE_THROW();' '}' 'PG_END_TRY();' \
		'void' 'free_quiet(Relation rel)' '{' '	PG_TRY();' '	{' '	}' '	PG_CATCH();' '	{' '		InterruptHoldoffCount = holdoff;' '		MemoryContextSwitchTo(cx);' '		FlushErrorState();' '	}' '	PG_END_TRY();' '}' \
		'SIFT_PG_TRY_QUIET();' '{' '}' 'SIFT_PG_CATCH_QUIET();' '{' '	FlushErrorState();' '}' 'SIFT_PG_END_TRY_QUIET();' \
		'PG_TRY();' '{' '}' 'PG_CATCH();' '{' '	MemoryContextSwitchTo(cx);' '	FlushErrorState();' '	PG_RE_THROW();' '}' 'PG_END_TRY();' \
		'PG_TRY(2);' '{' '}' 'PG_CATCH(2);' '{' '	MemoryContextSwitchTo(cx);' '	e = CopyErrorData();' '	FlushErrorState();' '	if (e->code)' '	{' '		log(e);' '	}' '	sift_error_rethrow(e);' '}' 'PG_END_TRY(2);' 'sift_error_throw(read[col]);' \
		'SIFT_PG_TRY_QUIET();' '{' '}' 'SIFT_PG_CATCH_QUIET();' '{' '	if (keep(geterrcode()))' '		PG_RE_THROW();' '	FlushErrorState();' '}' 'SIFT_PG_END_TRY_QUIET();' >"$d/ok.c"
	for f in a b c d e f g h i j k; do
		[[ -n $(check "$d/$f.c") ]] || { echo "check-pg-catch: selftest: $f.c passed"; exit 1; }
	done
	cat >"$d/tokens.c" <<'EOF'
extern void (ThrowErrorData)(ErrorData *);
void raise(ErrorData *e) { (ThrowErrorData)(e); }
#define RAISE ThrowErrorData
#define STRINGIFY(x) #x
const char *text = STRINGIFY(ThrowErrorData(e));
EOF
	bad=$(check "$d/tokens.c")
	for line in 1 2 3 5; do
		[[ $bad == *"$d/tokens.c:$line: ThrowErrorData "* ]] || { echo "check-pg-catch: selftest: missed token on line $line"; exit 1; }
	done
	for name in ReThrowError ThrowErrorData; do
		for separator in ' ' $'\t' $'\n' $'/* gap\n */'; do
			printf 'void raise(ErrorData *e) {\n\t%s%s(e);\n}\n' "$name" "$separator" >"$d/raise.c"
			[[ $(check "$d/raise.c") == "$d/raise.c:2: $name "* ]] ||
				{ printf 'check-pg-catch: selftest: missed %s with separator %q\n' "$name" "$separator"; exit 1; }
			printf 'check-pg-catch: selftest: %s with separator %q: rejected\n' "$name" "$separator"
		done
		printf '#define RAISE(e) %s\\\n%s \\\n  (e)\n' "${name%Error*}" "Error${name##*Error}" >"$d/macro.h"
		[[ $(check "$d/macro.h") == "$d/macro.h:1: $name "* ]] ||
			{ echo "check-pg-catch: selftest: missed macro wrapping $name"; exit 1; }
		echo "check-pg-catch: selftest: macro wrapping $name: rejected"
	done
	cat >>"$d/ok.c" <<'EOF'
/*
ReThrowError(e);
*/
const char *message = "/* \" ThrowErrorData(e)";
char quote = '\'';
// ReThrowError \
(e);
sift_ReThrowError(e);
ThrowErrorData_suffix(e);
EOF
	[[ -z $(check "$d/ok.c" postgres/include/core/pg.h) ]] ||
		{ echo "check-pg-catch: selftest: a clean file was reported:"; check "$d/ok.c" postgres/include/core/pg.h; exit 1; }
	mkdir -p "$d/postgres/include/core"
	sed '$d' postgres/include/core/pg.h >"$d/postgres/include/core/pg.h"
	line=$(wc -l <"$d/postgres/include/core/pg.h")
	cat >>"$d/postgres/include/core/pg.h" <<'EOF'
static inline void
sift_errctx_report(ErrorData *err)
{
	ThrowErrorData(err);
}

#endif
EOF
	bad=$(cd "$d" && check postgres/include/core/pg.h)
	[[ $bad == "postgres/include/core/pg.h:$((line + 4)): ThrowErrorData "* && $bad != *$'\n'* ]] ||
		{ echo "check-pg-catch: selftest: expected only the call in sift_errctx_report: $bad"; exit 1; }
	echo "check-pg-catch: selftest: direct call in another errctx.h helper: rejected"

	printf 'int f(void) {\n\tPG_TRY(); {\n\t\tif (cond)\n\t\t\treturn 1;\n\t} PG_CATCH(); { PG_RE_THROW(); } PG_END_TRY();\n\treturn 0;\n}\n' >"$d/j_pg_try_ret.c"
	printf 'void *f(void) {\n\tPG_TRY(); { work(); } PG_CATCH(); {\n\t\tMemoryContextSwitchTo(cx); FlushErrorState(); InterruptHoldoffCount = holdoff;\n\t\treturn NULL;\n\t} PG_END_TRY();\n\treturn p;\n}\n' >"$d/j_pg_catch_ret.c"
	printf 'int f(void) {\n\tPG_TRY(); { work(); } PG_FINALLY(); {\n\t\treturn -1;\n\t} PG_END_TRY();\n\treturn 0;\n}\n' >"$d/j_pg_finally_ret.c"
	printf 'SiftStatus f(SiftErrBuf *err) {\n\tSiftStatus st;\n\tSIFT_HOST_TRY(err, st) {\n\t\tif (done)\n\t\t\treturn SIFT_STATUS_OK;\n\t} SIFT_HOST_CATCH();\n\treturn st;\n}\n' >"$d/j_host_try_ret.c"
	printf 'bool f(void) {\n\tSIFT_PG_TRY_QUIET(); { work(); } SIFT_PG_CATCH_QUIET(); {\n\t\tFlushErrorState();\n\t\treturn false;\n\t} SIFT_PG_END_TRY_QUIET();\n\treturn true;\n}\n' >"$d/j_quiet_catch_ret.c"
	printf 'void *f(void) {\n\tF2E_TRY({ return NULL; }, p = NULL);\n\treturn p;\n}\n' >"$d/j_f2e_body_ret.c"
	printf 'void *f(void) {\n\tF2E_TRY({ p = alloc(); }, { MemoryContextSwitchTo(old); return NULL; });\n\treturn p;\n}\n' >"$d/j_f2e_onerr_ret.c"
	printf 'void f(void **err) {\n\tR3_PG_TRY(err, { if (skip) return; work(); });\n}\n' >"$d/j_r3_pg_try_ret.c"
	printf 'SiftStatus f(SiftErrBuf *err) {\n\tR3_TRY_VOID(err, if (skip) return SIFT_STATUS_OK);\n}\n' >"$d/j_r3_try_void_ret.c"
	printf 'SiftStatus f(SiftErrBuf *err) {\n\tSiftStatus st;\n\tSIFT_HOST_TRY(err, st) {\n\t\tSIFT_TEST_MUTANT(4, return SIFT_STATUS_OK);\n\t} SIFT_HOST_CATCH();\n\treturn st;\n}\n' >"$d/j_mutant_ret.c"
	printf 'SiftStatus f(SiftErrBuf *err) {\n\tSiftStatus st;\n\tfor (int i = 0; i < 4; i++) {\n\t\tSIFT_HOST_TRY(err, st) {\n\t\t\tif (stop)\n\t\t\t\tbreak;\n\t\t} SIFT_HOST_CATCH();\n\t}\n\treturn st;\n}\n' >"$d/j_host_try_break.c"
	printf 'void f(void) {\n\tfor (int i = 0; i < 4; i++) {\n\t\tPG_TRY(); {\n\t\t\tif (skip)\n\t\t\t\tcontinue;\n\t\t} PG_CATCH(); { PG_RE_THROW(); } PG_END_TRY();\n\t}\n}\n' >"$d/j_pg_try_cont.c"
	printf 'void f(int x) {\n\tfor (int i = 0; i < 4; i++) {\n\t\tPG_TRY(); {\n\t\t\tswitch (x) {\n\t\t\tcase 1:\n\t\t\t\tcontinue;\n\t\t\t}\n\t\t} PG_CATCH(); { PG_RE_THROW(); } PG_END_TRY();\n\t}\n}\n' >"$d/j_switch_cont.c"
	printf 'void f(void) {\n\tPG_TRY(); {\n\t\tfor (int i = 0; i < 4; i++) {\n\t\t\tif (bad)\n\t\t\t\tgoto out;\n\t\t}\n\t} PG_CATCH(); { PG_RE_THROW(); } PG_END_TRY();\nout:\n\treturn;\n}\n' >"$d/j_goto_out.c"
	printf 'void f(void) {\n\tPG_TRY(); {\n\t\tif (bad)\n\t\t\tgoto err;\n\t} PG_CATCH(); {\nerr:\n\t\tPG_RE_THROW();\n\t} PG_END_TRY();\n}\n' >"$d/j_goto_catch.c"
	jbad=$(check "$d"/j_pg_try_ret.c "$d"/j_pg_catch_ret.c "$d"/j_pg_finally_ret.c "$d"/j_host_try_ret.c "$d"/j_quiet_catch_ret.c "$d"/j_f2e_body_ret.c "$d"/j_f2e_onerr_ret.c "$d"/j_r3_pg_try_ret.c "$d"/j_r3_try_void_ret.c "$d"/j_mutant_ret.c "$d"/j_host_try_break.c "$d"/j_pg_try_cont.c "$d"/j_switch_cont.c "$d"/j_goto_out.c "$d"/j_goto_catch.c)
	for expect in "j_pg_try_ret.c:4: return inside PG_TRY " "j_pg_catch_ret.c:4: return inside PG_CATCH " "j_pg_finally_ret.c:3: return inside PG_FINALLY " "j_host_try_ret.c:5: return inside SIFT_HOST_TRY " "j_quiet_catch_ret.c:4: return inside SIFT_PG_CATCH_QUIET " "j_f2e_body_ret.c:2: return inside F2E_TRY " "j_f2e_onerr_ret.c:2: return inside F2E_TRY on_err " "j_r3_pg_try_ret.c:2: return inside R3_PG_TRY " "j_r3_try_void_ret.c:2: return inside R3_TRY_VOID " "j_mutant_ret.c:4: return inside SIFT_HOST_TRY " "j_host_try_break.c:6: break outside an inner loop/switch in SIFT_HOST_TRY " "j_pg_try_cont.c:5: continue outside an inner loop/switch in PG_TRY " "j_switch_cont.c:6: continue outside an inner loop/switch in PG_TRY " "j_goto_out.c:5: goto out jumps out of PG_TRY," "j_goto_catch.c:4: goto err jumps out of PG_TRY,"; do
		[[ $jbad == *"$d/$expect"* ]] || { echo "check-pg-catch: selftest: missed expected diagnostic: $expect"; echo "$jbad"; exit 1; }
	done
	printf 'SiftStatus f(SiftErrBuf *err, int x, List *xs) {\n\tSiftStatus st;\n\tPG_TRY(); {\n\t\tfor (int i = 0; i < 10; i++) { if (i == 2) continue; if (i == 5) break; }\n\t\twhile (cond()) if (done()) break;\n\t\tdo { if (again()) continue; break; } while (0);\n\t\tswitch (x) { case 1: break; default: break; }\n\t\tforeach_node(Node, n, xs) { if (n == NULL) continue; break; }\n\t\tSIFT_RETRY_LOOP(attempt, 4) { if (ready()) break; }\n\t\tif (early()) goto local_done;\n\t\t/* return; break; goto out; */\n\t\tconst char *s = "return; goto out; break;"; (void) s;\nlocal_done:;\n\t} PG_CATCH(); { PG_RE_THROW(); } PG_END_TRY();\n\tSIFT_HOST_TRY(err, st) {\n\t\tbool locked = true; SIFT_TEST_MUTANT(4, locked = false);\n\t\tfor (int i = 0; i < 3; i++) { if (i == 1) break; }\n\t\tif (!locked) goto host_done;\nhost_done:;\n\t} SIFT_HOST_CATCH();\n\tSIFT_TEST_MUTANT(4, return st);\n\treturn st;\n}\n' >"$d/j_ok.c"
	[[ -z $(check "$d/j_ok.c") ]] ||
		{ echo "check-pg-catch: selftest: clean jump file was reported:"; check "$d/j_ok.c"; exit 1; }
	echo "check-pg-catch: selftest: try/catch jump rules ok"
	printf 'void f(void) {\n\tint locked = 0;\n\tPG_TRY(); { locked = 1; work(); } PG_CATCH(); { if (locked) unlock(); PG_RE_THROW(); } PG_END_TRY();\n}\n' >"$d/v1.c"
	printf 'void f(void) {\n\tvolatile Foo *p = NULL;\n\tPG_TRY(); { p = make_foo(); work(p); } PG_FINALLY(); { if (p) free_foo(p); } PG_END_TRY();\n}\n' >"$d/v2.c"
	printf 'int f(void) {\n\tint n = 0;\n\tSIFT_PG_TRY_QUIET(); { n = compute(); } SIFT_PG_CATCH_QUIET(); { FlushErrorState(); log_err(n); } SIFT_PG_END_TRY_QUIET();\n\treturn n;\n}\n' >"$d/v3.c"
	printf 'SiftStatus f(SiftErrBuf *err, int *out) {\n\tSiftStatus st; bool pushed = false; int res = 0, kind = 0;\n\tSIFT_HOST_TRY(err, st) { pushed = true; res = compute(&kind); pushed = false; } SIFT_HOST_CATCH();\n\tif (st != SIFT_STATUS_OK && pushed) pop_ctx();\n\t*out = res + kind; return st;\n}\n' >"$d/v4.c"
	printf 'int f(void) {\n\tint res = 0;\n\tSIFT_PG_TRY_QUIET(); { res = compute(); } SIFT_PG_CATCH_QUIET(); { FlushErrorState(); } SIFT_PG_END_TRY_QUIET();\n\treturn res;\n}\n' >"$d/v5.c"
	printf 'SiftStatus f(SiftErrBuf *err, int *out, Foo *arr) {\n\tSiftStatus st; volatile int locked = 0; Foo *volatile p = NULL; int got = 0, ok_v = 0, gv = 0;\n\tPG_TRY(); { int inner = 0; locked = 1; p = mk(); *out = 1; arr->x = 1; use(&arr->x); use(&arr[0]); inner = 2; (void) inner; }\n\tPG_CATCH(); { if (locked) unlock(); if (p) free_foo(p); PG_RE_THROW(); } PG_END_TRY();\n\tPG_TRY(); { ok_v = compute(); } PG_CATCH(); { PG_RE_THROW(); } PG_END_TRY();\n\tSIFT_HOST_TRY(err, st) { got = compute(); gv = compute(); } SIFT_HOST_CATCH();\n\trestore_cx(); if (st == SIFT_STATUS_OK) *out = got + ok_v;\n\treturn st == SIFT_STATUS_OK ? (gv ? SIFT_STATUS_OK : SIFT_STATUS_OK) : st;\n}\n' >"$d/v_ok.c"
	vbad=$(check "$d/v1.c" "$d/v2.c" "$d/v3.c")
	for expect in "v1.c:3: non-volatile local \`locked\` " "v2.c:3: non-volatile local \`p\` " "v3.c:3: non-volatile local \`n\` "; do
		[[ $vbad == *"$d/$expect"* ]] || { echo "check-pg-catch: selftest: missed volatile catch diagnostic: $expect"; echo "$vbad"; exit 1; }
	done
	vpost=$(check_tokens --audit-volatile "$d/v4.c" "$d/v5.c")
	for expect in "v4.c:3: non-volatile local \`pushed\` " "v4.c:3: non-volatile local \`res\` " "v4.c:3: non-volatile local \`kind\` " "v5.c:3: non-volatile local \`res\` "; do
		[[ $vpost == *"$d/$expect"* ]] || { echo "check-pg-catch: selftest: missed volatile post-try diagnostic: $expect"; echo "$vpost"; exit 1; }
	done
	[[ -z $(check "$d/v_ok.c") && -z $(check_tokens --audit-volatile "$d/v_ok.c") ]] ||
		{ echo "check-pg-catch: selftest: clean volatile file was reported:"; check "$d/v_ok.c"; check_tokens --audit-volatile "$d/v_ok.c"; exit 1; }
	echo "check-pg-catch: selftest: try/catch volatile rules ok"
	echo "check-pg-catch: selftest ok"
	exit 0
fi

audit_volatile=0
[[ ${1:-} != --audit-volatile ]] || audit_volatile=1
mapfile -t files < <(git ls-files 'include/*.h' 'postgres/*.c' 'postgres/*.h')
bad=
# Catch/finally/try-jump rules need a try/catch opener; a banned identifier can also be formed by a line splice.
if candidates=$(git grep --threads 4 -l -E 'PG_(TRY|CATCH|FINALLY)|SIFT_(PG_TRY_QUIET|PG_CATCH_QUIET|HOST_TRY|SHM_TRY|ARENA_TRY)|CC_SCRATCH_TRY|R3_(TRY|TRY_BEGIN|PG_TRY|TRY_VOID)|F2(E|B|A)_TRY|F2A_ENT_CALL|ReThrowError|ThrowErrorData|\\[[:blank:]]*$' -- 'include/*.h' 'postgres/*.c' 'postgres/*.h'); then
	mapfile -t candidates <<<"$candidates"
	if (( audit_volatile )); then bad=$(check_tokens --audit-volatile "${candidates[@]}")
	else bad=$(check "${candidates[@]}"); fi
else
	rc=$?; (( rc == 1 )) || exit "$rc"
fi
if (( audit_volatile )); then
	[[ -z $bad ]] || { echo "check-pg-catch (--audit-volatile):"; echo "$bad"; exit 1; }
	echo "check-pg-catch (--audit-volatile): ok, ${#files[@]} files"; exit 0
fi
[[ -z $bad ]] || { echo "check-pg-catch:"; echo "$bad"; exit 1; }
echo "check-pg-catch: ok, ${#files[@]} files"
