#!/usr/bin/env python3
"""Rust workspace hygiene and DRY/clone gate across rust/crates/**/*.rs:

  1. Hard <= 1,000 LOC limit on every .rs file (both src/ and tests/).
  2. Zero #[cfg(test)] inside rust/crates/*/src/**/*.rs (tests live in tests/).
  3. unsafe isolation: every crate's src/lib.rs outside ALLOWED_UNSAFE_CRATES
     must declare #![forbid(unsafe_code)].
  4. Type-2 DRY/clone detector on rust/crates/*/src/**/*.rs (WINDOW=55 tokens,
     MIN_LINES=10 lines, function-body scoped, periodic-table filtered) against
     ratchet baseline scripts/check/rust-clones.baseline (never raises a row).
  5. no-sift-abi-redecl: reject local `const NAME:` or `#[repr(C)] struct NAME`
     outside `sift-abi` matching an exported `pub const` / `#[repr(C)] pub struct`
     in `rust/crates/sift-abi/src/**/*.rs`.
  6. no-self-ffi: reject `extern "C" { ... }` imports in `rust/crates/**/src/**/*.rs`
     matching a `#[unsafe(no_mangle)]` / `#[export_name]` export in `sift-ffi`.
  7. naming: reject arbitrary numeric/part/letter/ext/aux/misc/util/common/rs
     filename suffixes and parent-directory prefix duplication (`dir/dir_*.rs`).
  8. Reject growth in pointer encodings and retired planner dispatch functions.
  9. An extern C function must be exported, or C must be able to reach its address: a cast, a macro argument, a repr(C)
     field or a parameter. One that Rust only calls or binds in a Rust host table uses the Rust ABI.
  10. Boundary ratchet per crate: [av] a safe function must not dereference a raw pointer parameter; [ax] an extern C function must be
     named by production C, since a table or a test that takes its address can hold a Rust function. [aw] a no_mangle export needs a user.
  11. Reject numbered host request slots.

  scripts/check/rust-hygiene.py                    the gate
  scripts/check/rust-hygiene.py --update-baseline  lower baseline rows (never raises)
  scripts/check/rust-hygiene.py --boundaries CRATE list what rust-boundary.baseline counts for a crate
  scripts/check/rust-hygiene.py --report FILE      write Markdown clone families report
  scripts/check/rust-hygiene.py --selftest
"""

import argparse
from array import array
from bisect import bisect_right
from collections import defaultdict
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parent))
from lint_file_cache import apply_nice, map_files  # noqa: E402
from rust_hygiene_macros import macro_c_functions  # noqa: E402
from rust_ratchet import over  # noqa: E402

_HERE = Path(__file__).resolve().parent
TOOL_FILES = tuple(_HERE / name for name in ("rust-hygiene.py", "rust_hygiene_macros.py", "rust_ratchet.py"))
C_SYM_COMMENT_RE = re.compile(r"/\*.*?\*/|//[^\n]*", re.S)
C_SYM_WORD_RE = re.compile(r"\b[A-Za-z_]\w*\b")

GENERATED_BINDINGS = ("rust/crates/sift-pg-sys/bindings/", "rust/crates/sift-vulkan/bindings/")
LOC_LIMIT, WINDOW, MIN_LINES, FUNC_MIN = 1000, 55, 10, 45
MAX_PERIOD, PERIODIC = WINDOW // 2, 0.8
BASELINE = "scripts/check/rust-clones.baseline"
RETIRED_DISPATCHERS = {
    "jpg4", "sift_rs_pl_cte_call", "pg_raw_ap", "scope_rw_ext_cb_rs", "sift_scope_pg_cb", "pred_full",
    "cte_predicate", "node_set", "node_get", "node_get_rest", "pg_cb_rs", "get_planner_path", "get_query_rte",
    "ast_leaf", "exec_leaf", "gen_leaf", "cat_ap", "cat_ap_part", "exec_ap", "scope_struct", "leaf_q", "exec_host",
    "exec_host_fuse", "grp_host", "dk_host", "stream_host_rs", "pipe_pg_host_rs", "cb_scan", "cb_sql_stream",
    "expr_plan_run", "expr_eval_dispatch", "expr_num_rewrite", "sift_rs_fuse_run", "f2s_pg_two_op", "f2s_pg_rel_op",
    "f2s_pg_btree_op", "f2s_pg_state_op", "sift_pg_spill_op", "sift_pg_f2_gate", "sift_pg_chunk_stats_add",
    "sift_pg_w6b_note_stat", "pt_list_dispatch_rs",
}
POINTER_BASELINE = "scripts/check/rust-pointer-casts.baseline"
BOUNDARY_BASELINE = "scripts/check/rust-boundary.baseline"
BOUNDARY_HEADER = "# per crate: safe functions that dereference a raw pointer parameter, extern C functions no production C names (only lower)\n"
POINTER_VERSION = "# rust pointer casts baseline v1"
BASELINE_VERSION = "# rust clones baseline v1"
PG_ENTRY_RE = re.compile(r"#\[pg_entry\b[^\]]*\]\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?fn\s+(\w+)")
ALLOWED_UNSAFE_CRATES = frozenset({"sift-ffi", "sift-pg-runtime", "sift-pg-agg-exec", "sift-pg-agg-plan", "sift-pg-agg-abi", "sift-pg-sys", "sift-pg-base", "sift-pg-bm25", "sift-pg-col", "sift-pg-core", "sift-pg-table", "sift-pg-f1", "sift-pg-f2-storage", "sift-pg-f2-scope", "sift-pg-f2-agg", "sift-pg-f2-storage-maint", "sift-pg-f2-scope-maint", "sift-pg-agg-plan-cold", "sift-simd", "sift-shm", "sift-mariadb", "sift-sqlite", "sift-vulkan"})
PG_CRATES = ALLOWED_UNSAFE_CRATES - {"sift-simd", "sift-shm", "sift-mariadb", "sift-sqlite", "sift-vulkan"}
# Permanent anti-regression ratchet ceilings (never raise; only lower).
THREAD_LOCAL_CEILING = 31
PG_PANIC_CEILING = 1
INLINE_40_CEILING = 37
INLINE_ATTR_RE = re.compile(r"^#\s*\[\s*inline(?:\s*\([^)]*\))?\s*\]$")
FFI_CRATE = "rust/crates/sift-ffi/"
SELF_FFI_CRATES = (FFI_CRATE, "rust/crates/sift-pg-runtime/", "rust/crates/sift-pg-core/", "rust/crates/sift-pg-col/", "rust/crates/sift-pg-table/", "rust/crates/sift-pg-f1/", "rust/crates/sift-pg-f2-storage/", "rust/crates/sift-pg-f2-scope/", "rust/crates/sift-pg-f2-agg/", "rust/crates/sift-pg-agg-exec/", "rust/crates/sift-pg-agg-abi/", "rust/crates/sift-pg-agg-plan/", "rust/crates/sift-pg-f2-storage-maint/", "rust/crates/sift-pg-f2-scope-maint/", "rust/crates/sift-pg-agg-plan-cold/")
# In-flight consolidation wave directories owned by concurrent workers; follow-up removes self-FFI imports.
INFLIGHT_SELF_FFI_PREFIXES = tuple(f"{FFI_CRATE}src/{d}/" for d in ("agg_core", "f1"))

KEYWORDS = """as async await break const continue crate dyn else enum extern false fn for if impl
in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe
use where while""".split()
OPERATORS = "..= <<= >>= ... -> => :: == != <= >= && || += -= *= /= %= &= |= ^= << >> ..".split()
CODE = {word: chr(0x100 + i) for i, word in enumerate(KEYWORDS + OPERATORS)}
KW_FN = CODE["fn"]

TOKEN = re.compile(
    r"""(?P<lc>//[^\n]*)|(?P<bc>/\*)|(?P<attr>\#!?[ \t]*\[)
    |(?P<rs>(?<![A-Za-z0-9_])[bc]?r(?P<h>\#*)"(?s:.*?)"(?P=h))
    |(?P<s>(?<![A-Za-z0-9_])[bc]?"(?:[^"\\]|\\.)*")
    |(?P<q>(?<![A-Za-z0-9_])b?'(?:[^'\\\n]|\\(?:.|x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}))')
    |(?P<lt>'[A-Za-z_]\w*)|(?P<i>[A-Za-z_]\w*)|(?P<n>\d(?:[eE][+-]|[\w.])*)
    |(?P<o>\.\.=|<<=|>>=|\.\.\.|->|=>|::|==|!=|<=|>=|&&|\|\||[+\-*/%&|^]=|<<|>>|\.\.)
    |(?P<nl>\n)|(?P<ws>[ \t\r]+)|(?P<x>\S)""",
    re.S | re.X,
)
STR_INNER = re.compile(r'"(?:[^"\\]|\\.)*"', re.S)
CFG_TEST_RE = re.compile(r"^#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]$")
FORBID_UNSAFE_RE = re.compile(r"^#!\s*\[\s*forbid\s*\(\s*unsafe_code\s*\)\s*\]$")
REPR_C_RE = re.compile(r"^#\s*\[\s*repr\s*\(\s*C\b")
NO_MANGLE_RE = re.compile(r"^#\s*\[\s*(?:unsafe\s*\(\s*)?no_mangle\s*\)?\s*\]$")
EXPORT_NAME_RE = re.compile(r'^#\s*\[\s*(?:unsafe\s*\(\s*)?export_name\s*=\s*"([^"]+)"\s*\)?\s*\]$')
ZERO_EXTENDED_RE = re.compile(r"\bas i(?:16|32)\)* as u(?:16|32)\)* as (?:u64|usize|Datum)\b")
IGNORED_RES = (
    (re.compile(r"\blet _ = (?:unsafe \{\s*)?(?:\w+::)*si_(?:append|pad)\(|\bsi_(?:append|pad)\([^;]*\)\.(?:ok|is_ok|is_err)\(\);"), "the bytes are lost when the buffer is full or memory is short: return the error of the append to the caller"),
    (re.compile(r"\blet _ = (?:unsafe \{\s*)?(?:\w+::)*\w*check_interrupts(?:_try)?\(|\bcheck_interrupts(?:_try)?\([^;]*\)\.(?:ok|is_ok|is_err)\(\);"), "the cancel is taken and lost, and the statement goes on: return the error of the interrupt check to the caller"),
)
DROP_RE = re.compile(r"^impl(?:<[^>]*>)? (?:[\w:]+::)?Drop for (\w+)", re.M)
IMPL_RE = re.compile(r"^impl(?:<[^>]*>)? (?:[\w:<>']+ for )?(\w+)", re.M)
EAGER_RE = re.compile(r"\bthen_some\((\w+)\b")
BAD_FILENAME_RE = re.compile(
    r'(?:_[0-9]+|part[0-9]+|_(?:a|b|c|d|ext|extra|rest|aux|misc|util|utils|common|rs))\.rs$'
)


LOADER_CALL_RE = re.compile(r"#\[unsafe\(link_section = [^\]]*\)\]\s*(?:pub )?static \w+: [^=;]*= (\w+);")

def temporary_output(words, i):
    if words[i:i + 2] != ["&", "mut"]:
        return False
    i += 2
    if words[i:i + 2] == ["opt_ptr", "("]:
        return True
    while i + 2 < len(words) and words[i + 1] == ".":
        i += 2
        if words[i] == "cast":
            while i < len(words) and words[i] not in ("(", ")", ";", ",", "}"):
                i += 1
            return words[i:i + 2] == ["(", ")"] and words[i + 2:i + 3] != ["."]
    return False


class Source:
    """Normalized Rust token stream, line anchors, and inline hygiene findings for one src/ file."""

    def __init__(self, path, text):
        self.callbacks = {
            (table, slot): function
            for table, body in re.findall(r"pub static (sift_vtbl_\w+):[^;]+?\(\[(.*?)\]\);", text, re.S)
            for slot, function in enumerate(re.findall(r"(\w+)\s+as\s+\*const", body))
        }
        self._words = []
        self._words_packed = None
        self._lines = []
        self.path, norm, self.anchors, self.anchor_lines = path, [], [], []
        self.nlines, self.cfg_test_lines, self.has_forbid_unsafe = len(text.splitlines()), [], False
        self.indexed_slots = []
        self.temporary_outputs = []
        self.zero_extended = [text.count("\n", 0, m.start()) + 1 for m in ZERO_EXTENDED_RE.finditer(text)]
        self.ignored = [(text.count("\n", 0, m.start()) + 1, why) for pattern, why in IGNORED_RES for m in pattern.finditer(text)]
        self.drop_types, self.eager = set(DROP_RE.findall(text)), []
        for m in EAGER_RE.finditer(text):
            impls = IMPL_RE.findall(text, 0, m.start())
            name = impls[-1] if m[1] == "Self" and impls else m[1]
            self.eager.append((text.count("\n", 0, m.start()) + 1, name))
        self.abi_pub_consts, self.abi_pub_structs = set(), set()
        self.local_consts, self.local_repr_c_structs = [], []
        self.ffi_exports, self.extern_c_imports = set(), []
        self.loader_calls = set(LOADER_CALL_RE.findall(text))
        self.c_functions = {}
        self.pg_entries = set(PG_ENTRY_RE.findall(text))
        self.private_c_functions = {}
        self.unverified_exports = {}
        self.value_uses = set()
        self.aliases = []
        self.retired_dispatchers = []
        self.thread_local_count = 0
        self.pg_panic_count = 0
        self.inline_fn_tokens = set()
        is_abi = path.startswith("rust/crates/sift-abi/src/")
        is_ffi = path.startswith(tuple(f"rust/crates/sift-{c}/src/" for c in ("ffi", "pg-agg-exec", "pg-agg-plan", "pg-agg-plan-cold", "pg-sys", "pg-base", "pg-bm25", "pg-col", "pg-core", "pg-table", "pg-f1", "pg-f2-storage", "pg-f2-storage-maint", "pg-f2-scope", "pg-f2-scope-maint", "pg-f2-agg")))
        tok_attrs = {}
        line, pos, n = 1, 0, len(text)
        pending_repr_c, pending_no_mangle, pending_export, pending_inline = False, False, None, False
        while pos < n:
            m = TOKEN.match(text, pos)
            kind, word, pos = m.lastgroup, m.group(), m.end()
            if kind == "nl":
                line += 1
            elif kind in ("ws", "lc"):
                pass
            elif kind == "bc":
                depth = 1
                while pos < n and depth:
                    if text.startswith("/*", pos):
                        depth, pos = depth + 1, pos + 2
                    elif text.startswith("*/", pos):
                        depth, pos = depth - 1, pos + 2
                    else:
                        line += text[pos] == "\n"
                        pos += 1
            elif kind == "attr":
                start_line, start_pos, depth = line, m.start(), 1
                while pos < n and depth:
                    c = text[pos]
                    if c == '"' and (sm := STR_INNER.match(text, pos)):
                        line, pos = line + sm.group().count("\n"), sm.end()
                        continue
                    depth += (c == "[") - (c == "]")
                    line += c == "\n"
                    pos += 1
                attr = text[start_pos:pos]
                if CFG_TEST_RE.match(attr):
                    self.cfg_test_lines.append(start_line)
                elif FORBID_UNSAFE_RE.match(attr):
                    self.has_forbid_unsafe = True
                elif REPR_C_RE.match(attr):
                    pending_repr_c = True
                elif NO_MANGLE_RE.match(attr):
                    pending_no_mangle = True
                elif (em := EXPORT_NAME_RE.match(attr)):
                    pending_export = em.group(1)
                elif INLINE_ATTR_RE.match(attr):
                    pending_inline = True
            else:
                if not self._lines or self._lines[-1] != line:
                    self.anchors.append(len(norm))
                    self.anchor_lines.append(line)
                if pending_repr_c or pending_no_mangle or pending_export is not None or pending_inline:
                    tok_attrs[len(norm)] = (pending_repr_c, pending_no_mangle, pending_export, pending_inline)
                    pending_repr_c, pending_no_mangle, pending_export, pending_inline = False, False, None, False
                tok = (CODE.get(word, "i") if kind == "i" else CODE[word] if kind == "o" else
                       "s" if kind in ("s", "rs") else "'" if kind == "lt" else
                       kind if kind in ("q", "n") else word)
                norm.append(tok)
                self._lines.append(line)
                self._words.append(word)
                if kind in ("s", "rs"):
                    line += word.count("\n")
        self.inline_40_count = 0
        self.norm = "".join(norm)
        self._scan_abi_and_ffi(tok_attrs, is_abi, is_ffi)
        self.macro_functions = set(macro_c_functions(text))
        self._funcs = []
        for name, start, end, fn_tok in self._functions_with_tok():
            self._funcs.append((name, start, end))
            if fn_tok in self.inline_fn_tokens:
                lo, hi = self.span(start, end)
                if hi - lo + 1 >= 40:
                    self.inline_40_count += 1
        self._nested_funcs = self._functions_with_tok(nested=True)
        self._scan_value_uses()
        self.pg_ptr_u64_lines = [
            self._lines[i] for i, w in enumerate(self._words)
            if w == "struct" and self._words[i + 1:i + 3] == ["PgPtr", "("] and "u64" in self._words[i + 3:i + 5]
        ]
        self.pointer_cast_lines = list(pointer_casts(self))
        self.pointer_use_sites = list(pointer_uses(self))
        bodies = iter(self._funcs)
        body = next(bodies, None)
        ba = array("I")
        for a in self.anchors:
            while body and body[2] < a + WINDOW:
                body = next(bodies, None)
            if body and body[1] < a:
                ba.append(a)
        self.body_anchors = ba

    @property
    def lines(self):
        if self._lines is None:
            out = []
            anchors, alines, n = self.anchors, self.anchor_lines, len(self.norm)
            for idx, a in enumerate(anchors):
                end = anchors[idx + 1] if idx + 1 < len(anchors) else n
                out.extend([alines[idx]] * (end - a))
            self._lines = out
        return self._lines

    @property
    def words(self):
        if self._words is None:
            packed = self._words_packed
            if isinstance(packed, bytes):
                self._words = zlib.decompress(packed).decode("utf-8").split("\0") if packed else []
            else:
                self._words = list(packed)
        return self._words

    def to_cached(self):
        words = self._words
        if not words:
            wpack = b""
        elif any("\0" in w for w in words):
            wpack = tuple(words)
        else:
            wpack = zlib.compress("\0".join(words).encode("utf-8"), 1)
        al_type = "H" if self.nlines < 65535 else "I"
        return (
            self.path, self.callbacks, self.norm,
            array("I", self.anchors), array(al_type, self.anchor_lines), self.body_anchors,
            self.nlines, self.cfg_test_lines, self.has_forbid_unsafe,
            self.indexed_slots, self.temporary_outputs, self.zero_extended, self.ignored, self.drop_types, self.eager,
            self.abi_pub_consts, self.abi_pub_structs,
            self.local_consts, self.local_repr_c_structs,
            self.ffi_exports, self.extern_c_imports,
            self.c_functions, self.pg_entries, self.loader_calls,
            self.private_c_functions, self.unverified_exports, self.macro_functions,
            self.value_uses, self.aliases, self.retired_dispatchers,
            self.thread_local_count, self.pg_panic_count, self.inline_40_count,
            self._funcs, self._nested_funcs,
            self.pg_ptr_u64_lines, self.pointer_cast_lines, self.pointer_use_sites,
            wpack,
        )

    @classmethod
    def from_cached(cls, rec):
        self = cls.__new__(cls)
        (
            self.path, self.callbacks, self.norm,
            self.anchors, self.anchor_lines, self.body_anchors,
            self.nlines, self.cfg_test_lines, self.has_forbid_unsafe,
            self.indexed_slots, self.temporary_outputs, self.zero_extended, self.ignored, self.drop_types, self.eager,
            self.abi_pub_consts, self.abi_pub_structs,
            self.local_consts, self.local_repr_c_structs,
            self.ffi_exports, self.extern_c_imports,
            self.c_functions, self.pg_entries, self.loader_calls,
            self.private_c_functions, self.unverified_exports, self.macro_functions,
            self.value_uses, self.aliases, self.retired_dispatchers,
            self.thread_local_count, self.pg_panic_count, self.inline_40_count,
            self._funcs, self._nested_funcs,
            self.pg_ptr_u64_lines, self.pointer_cast_lines, self.pointer_use_sites,
            self._words_packed,
        ) = rec
        self._words = None
        self._lines = None
        return self

    def _scan_abi_and_ffi(self, tok_attrs, is_abi, is_ffi):
        words, lines, n = self.words, self.lines, len(self.words)
        depth, extern_c_depth = 0, None
        repr_c, no_mangle, export_name, has_inline = False, False, None, False
        crate = self.path.split("/")[2] if len(self.path.split("/")) >= 3 else ""
        planner = crate in ("sift-pg-agg-plan", "sift-pg-agg-plan-cold", "sift-planner", "sift-plan-ir")
        publishes = self.path.endswith("/plan/host/pg/publish.rs")
        is_pg = crate in PG_CRATES
        i = 0
        while i < n:
            if i in tok_attrs:
                rc, nm, en, inl = tok_attrs[i]
                repr_c = repr_c or rc
                no_mangle = no_mangle or nm
                has_inline = has_inline or inl
                if en is not None:
                    export_name = en
            w = words[i]
            if planner and not publishes and w in ("add_path", "add_partial_path", "sift_ap_add_path", "sift_ap_add_partial_path"):
                self.ignored.append((lines[i], "Build a PathCandidate and consume it with publish() so PostgreSQL cannot free a borrowed path."))
            if w == "thread_local" and i + 2 < n and words[i + 1] == "!" and words[i + 2] == "{":
                self.thread_local_count += 1
            if is_pg:
                if w == "." and i + 2 < n and words[i + 1] in ("unwrap", "expect") and words[i + 2] == "(":
                    self.pg_panic_count += 1
                elif w in ("panic", "unreachable") and i + 2 < n and words[i + 1] == "!" and words[i + 2] in ("(", "[", "{"):
                    self.pg_panic_count += 1
            if w == "&" and temporary_output(words, i):
                self.temporary_outputs.append(lines[i])
            if w == "." and self.norm.startswith(".i[n]", i) and words[i + 1] in {"p", "u", "i", "b", "w", "s"}:
                self.indexed_slots.append(lines[i])
            if w == "extern" and i + 2 < n and words[i + 1] == '"C"' and words[i + 2] == "{":
                depth += 1
                extern_c_depth = depth
                repr_c, no_mangle, export_name, has_inline = False, False, None, False
                i += 3
                continue
            if w == "{":
                depth += 1
                repr_c, no_mangle, export_name, has_inline = False, False, None, False
            elif w == "}":
                depth = max(0, depth - 1)
                if extern_c_depth is not None and depth < extern_c_depth:
                    extern_c_depth = None
                repr_c, no_mangle, export_name, has_inline = False, False, None, False
            elif w == ";":
                repr_c, no_mangle, export_name, has_inline = False, False, None, False
            elif w == "const" and i + 2 < n and self.norm[i + 1] == "i" and words[i + 2] == ":":
                name = words[i + 1]
                is_pub_top = depth == 0 and i >= 1 and words[i - 1] == "pub"
                if is_abi and is_pub_top:
                    self.abi_pub_consts.add(name)
                elif not is_abi:
                    self.local_consts.append((lines[i + 1], name))
                repr_c, no_mangle, export_name, has_inline = False, False, None, False
            elif w == "struct" and i + 1 < n and self.norm[i + 1] == "i" and repr_c:
                name = words[i + 1]
                is_pub_top = depth == 0 and i >= 1 and words[i - 1] == "pub"
                if is_abi and is_pub_top:
                    self.abi_pub_structs.add(name)
                elif not is_abi:
                    self.local_repr_c_structs.append((lines[i + 1], name))
                repr_c, no_mangle, export_name, has_inline = False, False, None, False
            elif w == "fn" and i + 1 < n and self.norm[i + 1] == "i":
                name = words[i + 1]
                if has_inline:
                    self.inline_fn_tokens.add(i)
                if words[i - 2:i] == ["extern", '"C"']:
                    self.c_functions[name] = lines[i + 1]
                    if no_mangle and export_name is None:
                        self.unverified_exports[name] = lines[i + 1]
                    elif export_name is None:
                        self.private_c_functions[name] = lines[i + 1]
                if name in RETIRED_DISPATCHERS:
                    self.retired_dispatchers.append((lines[i + 1], name))
                if extern_c_depth is not None and depth == extern_c_depth:
                    self.extern_c_imports.append((lines[i + 1], name))
                elif is_ffi and (no_mangle or export_name is not None):
                    self.ffi_exports.add(export_name or name)
                repr_c, no_mangle, export_name, has_inline = False, False, None, False
            i += 1

    def _scan_value_uses(self):
        """Names used other than by a call, a definition or an import, and the (name, alias) pairs of imports."""
        words, importing = self.words, False
        for i, word in enumerate(words):
            if word in ("use", ";"):
                importing = word == "use"
            elif self.norm[i] == "i":
                following = words[i + 1] if i + 1 < len(words) else ""
                if importing:
                    if following == "as" and i + 2 < len(words):
                        self.aliases.append((word, words[i + 2]))
                elif following != "(" and words[i - 1] != "fn":
                    self.value_uses.add(word)

    def span(self, start, end):
        lo = self.anchor_lines[bisect_right(self.anchors, start) - 1]
        hi = self.anchor_lines[bisect_right(self.anchors, end - 1) - 1]
        return lo, hi

    def line_count(self, start, end):
        lo = bisect_right(self.anchors, start) - 1
        hi = bisect_right(self.anchors, end - 1)
        return len(set(self.anchor_lines[lo:hi]))

    def functions(self):
        """Non-overlapping (name, first token, end token) of each Rust fn body `{ ... }`."""
        return self._funcs

    def _functions_with_tok(self, nested=False):
        if nested and hasattr(self, "_nested_funcs"):
            return self._nested_funcs
        found, n, i = [], len(self.norm), 0
        while i < n:
            if self.norm[i] != KW_FN or i + 1 >= n or self.norm[i + 1] != "i":
                i += 1
                continue
            fn_tok, name, j, saw_params, paren, angle = i, self.words[i + 1], i + 2, False, 0, 0
            while j < n:
                c = self.norm[j]
                if c in "()":
                    paren += 1 if c == "(" else -1
                    if paren == 0 and angle == 0 and c == ")":
                        saw_params = True
                elif c == "<" and paren == 0:
                    angle += 1
                elif c == ">" and paren == 0 and angle > 0:
                    angle -= 1
                elif c == ";" and paren == 0 and angle == 0:
                    break
                elif c == "{" and paren == 0 and angle == 0 and saw_params:
                    depth, k = 1, j + 1
                    while k < n and depth:
                        depth += (self.norm[k] == "{") - (self.norm[k] == "}")
                        k += 1
                    found.append((name, j, k, fn_tok))
                    i = i + 2 if nested else k
                    break
                j += 1
            else:
                i += 1
                continue
            if not (j < n and self.norm[j] == "{" and saw_params):
                i = j + 1
        return found


def parse_src_bytes(path, raw_bytes):
    return Source(path, raw_bytes.decode("utf-8", errors="replace")).to_cached()


def list_rust_files(tree):
    out = subprocess.run(
        ["git", "-C", str(tree), "ls-files", "-co", "--exclude-standard", "--", "rust/crates/*.rs"],
        check=True, capture_output=True, text=True,
    ).stdout.split()
    return sorted(p for p in set(out) if (tree / p).is_file())


def is_src_file(path):
    parts = path.split("/")
    return len(parts) >= 4 and parts[0] == "rust" and parts[1] == "crates" and parts[3] == "src"


def src_sources(tree, paths):
    items = [(p, tree / p) for p in paths if is_src_file(p)]
    return [Source.from_cached(rec) for rec in map_files("rust-hygiene-src", TOOL_FILES, items, parse_src_bytes)]


def periodic(window):
    """A window that mostly repeats at a short lag: lookup table, enum, or match arm list."""
    return any(sum(x == y for x, y in zip(window, window[p:])) >= PERIODIC * (len(window) - p)
               for p in range(1, MAX_PERIOD + 1))


def clone_groups(files):
    seen, dups = {}, {}
    for fi, src in enumerate(files):
        norm = src.norm
        for a in src.body_anchors:
            w = norm[a : a + WINDOW]
            prev = seen.get(w)
            if prev is None:
                seen[w] = (fi, a)
            else:
                occ = dups.get(w)
                if occ is None:
                    dups[w] = [prev, (fi, a)]
                else:
                    occ.append((fi, a))
    return [occ for window, occ in dups.items() if not periodic(window)]


class Clones:
    """Duplicated regions per file: merged overlapping clone windows spanning >= MIN_LINES lines."""

    def __init__(self, files):
        self.files, self.groups, self.regions = files, clone_groups(files), {}
        hits = defaultdict(list)
        for gi, occ in enumerate(self.groups):
            for fi, a in occ:
                hits[fi].append((a, gi))
        for fi, starts in hits.items():
            run = None
            for a, gi in sorted(starts):
                if run and a < run[1]:
                    run[1] = a + WINDOW
                    run[2].append(gi)
                else:
                    run = [a, a + WINDOW, [gi]]
                    self.regions.setdefault(fi, []).append(run)
            self.regions[fi] = [r for r in self.regions[fi] if self.lines(fi, r) >= MIN_LINES]

    def lines(self, fi, r): return self.files[fi].line_count(r[0], r[1])
    def where_lines(self, fi, r): return "%d-%d" % self.files[fi].span(r[0], r[1])
    def where(self, fi, a): return next((r for r in self.regions.get(fi, ()) if r[0] <= a < r[1]), None)

    def counts(self):
        return {self.files[fi].path: sum(self.lines(fi, r) for r in rs)
                for fi, rs in self.regions.items() if rs}

    def partner(self, fi, r):
        for gi in r[2]:
            for fj, b in self.groups[gi]:
                if not (fj == fi and r[0] <= b < r[1]) and self.where(fj, b):
                    lo, hi = self.files[fj].span(b, b + WINDOW)
                    return f"{self.files[fj].path}:{lo}-{hi}"
        return "?"

    def families(self):
        parent, windows, shared = {}, defaultdict(int), defaultdict(int)

        def find(x):
            while parent.setdefault(x, x) != x:
                parent[x] = parent[parent[x]]
                x = parent[x]
            return x

        for occ in self.groups:
            keys = sorted({(fi, r[0]) for fi, a in occ if (r := self.where(fi, a))})
            for k in keys:
                windows[k] += 1
            for i, k in enumerate(keys):
                for m in keys[i + 1 :]:
                    shared[(k, m)] += 1
        for (k, m), n in shared.items():
            if 2 * n >= min(windows[k], windows[m]):
                parent[find(m)] = find(k)
        members = defaultdict(list)
        for fi, rs in self.regions.items():
            for r in rs:
                members[find((fi, r[0]))].append((fi, r))
        out = [
            (sum(self.lines(fi, r) for fi, r in g) - max(self.lines(fi, r) for fi, r in g),
             sorted(g, key=lambda m: (self.files[m[0]].path, m[1][0])))
            for g in members.values() if len(g) > 1
        ]
        return sorted(out, key=lambda f: (-f[0], self.files[f[1][0][0]].path))


def substitutions(a, sa, b, sb, n=None, limit=8):
    while n is None and sa and sb and a.norm[sa - 1] == b.norm[sb - 1]:
        sa, sb = sa - 1, sb - 1
    diff, end = {}, sa + (n or len(a.norm))
    while sa < min(end, len(a.norm)) and sb < len(b.norm) and a.norm[sa] == b.norm[sb]:
        if a.words[sa] != b.words[sb]:
            diff[(a.words[sa], b.words[sb])] = diff.get((a.words[sa], b.words[sb]), 0) + 1
        sa, sb = sa + 1, sb + 1
    return sorted(diff, key=lambda k: -diff[k])[:limit]


def differs(diff):
    return "differs: " + (", ".join(f"`{x}`/`{y}`" for x, y in diff) or "nothing (identical text)")


def report(clones, out, top=60):
    files, rows = clones.files, []
    for saved, group in clones.families()[:top]:
        paths = {files[fi].path for fi, _ in group}
        crates = ", ".join(sorted({p.split("/")[2] for p in paths}))
        rows.append(f"### {saved} lines: {len(group)} copies in {len(paths)} files ({crates})\n")
        rows += [f"- `{files[fi].path}:{clones.where_lines(fi, r)}` ({clones.lines(fi, r)} lines)" for fi, r in group]
        (fa, sa), (fb, sb) = clones.groups[group[0][1][2][0]][:2]
        rows.append(f"- {differs(substitutions(files[fa], sa, files[fb], sb))}\n")
    rows.append("## Whole functions that are the same once identifiers are normalized\n")
    bodies = defaultdict(list)
    for src in files:
        for name, start, end in src.functions():
            if end - start >= FUNC_MIN:
                bodies[src.norm[start:end]].append((src, name, start, end))
    for group in sorted([b for b in bodies.values() if len(b) > 1],
                        key=lambda b: (-(len(b) - 1) * (b[0][3] - b[0][2]), b[0][0].path))[:top]:
        src, _name, start, end = group[0]
        lo, hi = src.span(start, end)
        names = ", ".join(f"`{s.path}:{n}`" for s, n, _, _ in group[:8]) + (" ..." if len(group) > 8 else "")
        rows.append(f"- {len(group)} x {hi - lo + 1} lines: {names} "
                    + differs(substitutions(src, start, group[1][0], group[1][2], end - start)))
    out.write_text("# Rust clone families by lines saved\n\n" + "\n".join(rows) + "\n", encoding="utf-8")


def read_baseline(path, version=BASELINE_VERSION):
    lines = path.read_text(encoding="utf-8").splitlines()
    if lines[:1] != [version] or lines[1:] != sorted(set(lines[1:])):
        raise ValueError(f"{path}: expected a version 1 baseline with sorted, unique rows")
    rows = {}
    for row in lines[1:]:
        fields = row.split("\t")
        if len(fields) != 2 or not fields[1].isdigit() or int(fields[1]) == 0:
            raise ValueError(f"{path}: invalid row {row!r}: PATH<tab>LINES, LINES over 0")
        rows[fields[0]] = int(fields[1])
    return rows


def pointer_casts(src):
    words = src.words
    for i, word in enumerate(words):
        if word in ("p2u", "u2p", "pg_ptr", "ptr_u") or (
            word == "as" and words[i+1:i+4] == ["usize", "as", "u64"]
        ):
            yield src.lines[i]


def check_pointers(tree, sources, update):
    path = tree / POINTER_BASELINE
    baseline = read_baseline(path, POINTER_VERSION)
    counts = {}
    ok = True
    for src in sources:
        lines = src.pointer_cast_lines
        if lines:
            counts[src.path] = len(lines)
        limit = baseline.get(src.path, 0)
        if len(lines) > limit:
            print(f"{src.path}:{lines[limit]}: pointer encoding count grew from {limit} to {len(lines)}. "
                  "Pass typed handles through the owning API and remove the integer conversion.", file=sys.stderr)
            ok = False
    if ok and update:
        rows = sorted(f"{p}\t{n}" for p, n in counts.items())
        path.write_text("\n".join([POINTER_VERSION, *rows]) + "\n", encoding="utf-8")
    elif ok and baseline != counts:
        print("Lower the pointer encoding baseline with --update-baseline.", file=sys.stderr)
        ok = False
    return ok


PRODUCTION_C = ("postgres", "include", "sqlite", "mariadb", "tools")


def _scan_c_sym_file(path, data):
    if b"\0" in data:
        return b""
    suffix = Path(path).suffix
    is_c = suffix in (".c", ".h", ".cc", ".cpp", ".hpp", ".inc")
    text = data.decode(errors="replace")
    if is_c or suffix == ".rs":
        text = C_SYM_COMMENT_RE.sub("", text)
    names = set(C_SYM_WORD_RE.findall(text))
    return (b"\0" + "\0".join(names).encode("utf-8") + b"\0") if names else b""


def c_symbols(tree, need_external=None):
    """(names production C uses, names anything outside the Rust sources uses), comments left out.

    When `need_external` is a set of names, only checks those names against non-production files
    instead of decoding every identifier in test/ into a giant set.
    """
    paths = subprocess.check_output([
        "git", "-C", str(tree), "ls-files", "-co", "--exclude-standard", "-z", "--",
        "*.c", "*.h", "*.cc", "*.cpp", "*.hpp", "*.inc", "*.sql", "test/", "tools/", "rust/crates/*/tests/*.rs",
    ]).decode().split("\0")
    prod_items, ext_items = [], []
    for path in sorted(set(paths) - {""}):
        file = tree / path
        if not file.is_file() or file.suffix in (".out", ".md"):
            continue
        is_c = file.suffix in (".c", ".h", ".cc", ".cpp", ".hpp", ".inc")
        if is_c and path.split("/")[0] in PRODUCTION_C and not path.startswith("postgres/test/"):
            prod_items.append((path, file))
        else:
            ext_items.append((path, file))
    production = set()
    for packed in map_files("rust-hygiene-csyms", TOOL_FILES, prod_items, _scan_c_sym_file):
        if packed:
            production.update(packed[1:-1].decode("utf-8").split("\0"))
    if need_external is not None:
        remaining = {name: (b"\0" + name.encode("utf-8") + b"\0") for name in need_external if name not in production}
        found = set(production)
        if remaining:
            for packed in map_files("rust-hygiene-csyms", TOOL_FILES, ext_items, _scan_c_sym_file):
                if not packed:
                    continue
                for name, needle in list(remaining.items()):
                    if needle in packed:
                        found.add(name)
                        del remaining[name]
                if not remaining:
                    break
        return production, found
    every = set(production)
    for packed in map_files("rust-hygiene-csyms", TOOL_FILES, ext_items, _scan_c_sym_file):
        if packed:
            every.update(packed[1:-1].decode("utf-8").split("\0"))
    return production, every


def pointer_uses(src):
    words = src.words
    for name, start, end, fn in src._functions_with_tok(nested=True):
        if words[fn-1:fn] == ["unsafe"] or words[fn-3:fn-1] == ["unsafe", "extern"]:
            continue
        params = {words[i-1] for i in range(fn + 2, start - 2)
                  if words[i:i+2] == [":", "*"] and words[i+2] in ("mut", "const")}
        if not params or "unsafe" not in words[start:end]:
            continue
        aliases = set(params)
        depth, block = 0, None
        calls = []
        for i in range(start, end):
            word = words[i]
            if word == "{":
                depth += 1
                if words[i-1] == "unsafe" and block is None:
                    block = depth
            elif word == "}":
                if depth == block:
                    block = None
                depth -= 1
            elif word == "(":
                calls.append(src.norm[i-1] == "i" or words[i-1] in (")", ">", "!", "]"))
            elif word == ")" and calls:
                calls.pop()
            elif word == "=" and words[i+1] in aliases and words[i+2:i+4] != [".", "is_null"]:
                lhs = i - 1
                while lhs > start and words[lhs] not in ("let", ";", "{", "}"):
                    lhs -= 1
                if words[lhs] == "let":
                    aliases.add(words[lhs + 1 + (words[lhs+1] == "mut")])
                else:
                    aliases.add(words[i-1])
            elif block and word in aliases:
                method = words[i+2] if words[i+1] == "." else ""
                if method in ("is_null", "addr", "expose_provenance"):
                    continue
                deref = words[i-1] == "*" or words[i-2:i] == ["*", "("]
                if deref or any(calls) or method:
                    yield name, src.lines[i]
                    break


def boundary_sites(sources, production):
    """crate -> ([av] safe functions that dereference a raw pointer parameter, [ax] extern C functions no production C names)"""
    sites = defaultdict(lambda: ([], []))
    for src in sources:
        raw, unnamed = sites[src.path.split("/")[2]]
        raw += [f"{src.path}:{line}: [av] {name}" for name, line in src.pointer_use_sites]
        unnamed += [f"{src.path}:{line}: [ax] {name}" for name, line in src.c_functions.items() if name not in production and name not in src.loader_calls]
    return {crate: pair for crate, pair in sites.items() if any(pair)}


def check_boundaries(tree, sources, used, update):
    need_ext = {name for src in sources for name in src.unverified_exports if name not in used}
    production, external = c_symbols(tree, need_external=need_ext)
    path, ok = tree / BOUNDARY_BASELINE, True
    limits = {crate: (int(raw), int(unnamed)) for crate, raw, unnamed in
              (row.split("\t") for row in path.read_text().splitlines() if not row.startswith("#"))}
    sites = boundary_sites(sources, production)
    for column, fix in enumerate((
            "[av] safe functions that dereference a raw pointer parameter: take a reference or slice, or require an unsafe caller",
            "[ax] extern C functions that no production C names: use the Rust ABI and Rust types in the table or callback")):
        counts = {crate: len(pair[column]) for crate, pair in sites.items()}
        for crate, limit, n in over(counts, {crate: row[column] for crate, row in limits.items()}):
            print(f"{crate}: {n} (baseline {limit}) {fix}. List them with --boundaries {crate}", file=sys.stderr)
            ok = False
    for src in sources:
        for name, line in src.unverified_exports.items():
            if name not in used and name not in external:
                print(f"{src.path}:{line}: [aw] {name}: remove no_mangle and use the Rust ABI for a Rust-only call",
                      file=sys.stderr)
                ok = False
    if ok and update:
        path.write_text("".join([BOUNDARY_HEADER, *(f"{crate}\t{len(raw)}\t{len(unnamed)}\n" for crate, (raw, unnamed) in sorted(sites.items()))]))
    return ok


def check_hygiene(tree, paths, sources, update):
    ok = True
    for p in paths:
        parts = p.split("/")
        base = parts[-1]
        if BAD_FILENAME_RE.search(base):
            print(f"{p}: naming: arbitrary/chunk filename suffix; use a semantic name or subfolder", file=sys.stderr)
            ok = False
        if len(parts) >= 6 and parts[-2] not in ("src", "tests", "benches") and base[:-3].startswith(parts[-2] + "_"):
            print(f"{p}: naming: filename repeats parent directory prefix `{parts[-2]}_`; drop the duplicate prefix", file=sys.stderr)
            ok = False
        if not is_src_file(p) and not p.startswith(GENERATED_BINDINGS):
            nlines = len((tree / p).read_text(encoding="utf-8", errors="replace").splitlines())
            if nlines > LOC_LIMIT:
                print(f"{p}: {nlines} lines (limit {LOC_LIMIT}): split into smaller files", file=sys.stderr)
                ok = False
    abi_consts, abi_structs, ffi_exports = set(), set(), set()
    for src in sources:
        abi_consts |= src.abi_pub_consts
        abi_structs |= src.abi_pub_structs
        ffi_exports |= src.ffi_exports
    drop_types = set().union(*(src.drop_types for src in sources))
    for src in sources:
        for ln, name in src.eager:
            if name in drop_types:
                print(f"{src.path}:{ln}: then_some builds `{name}` when the condition is false too, and its drop releases what it never took: use then(|| ..)", file=sys.stderr)
                ok = False
        if src.nlines > LOC_LIMIT:
            print(f"{src.path}: {src.nlines} lines (limit {LOC_LIMIT}): split into submodules", file=sys.stderr)
            ok = False
        for ln in src.pg_ptr_u64_lines:
            print(f"{src.path}:{ln}: store the opaque PostgreSQL node pointer directly in PgPtr.",
                  file=sys.stderr)
            ok = False
        for ln, name in src.retired_dispatchers:
            print(f"{src.path}:{ln}: retired planner dispatch `{name}`. "
                  "Use a named typed operation for the field.", file=sys.stderr)
            ok = False
        for ln in src.temporary_outputs:
            print(f"{src.path}:{ln}: output points to a temporary pointer. Store the returned handle in its owner.",
                  file=sys.stderr)
            ok = False
        for ln in src.indexed_slots:
            print(f"{src.path}:{ln}: indexed request slot: define a named, typed request field", file=sys.stderr)
            ok = False
        for ln in src.zero_extended:
            print(f"{src.path}:{ln}: a negative int2 or int4 loses its sign in the word: build a Datum with sift_abi::datum, widen another word with u64::from", file=sys.stderr)
            ok = False
        for ln, why in src.ignored:
            print(f"{src.path}:{ln}: {why}", file=sys.stderr)
            ok = False
        for ln in src.cfg_test_lines:
            print(f"{src.path}:{ln}: inline #[cfg(test)] in src/; move tests to crate tests/", file=sys.stderr)
            ok = False
        parts = src.path.split("/")
        if len(parts) == 5 and parts[4] == "lib.rs" and parts[2] not in ALLOWED_UNSAFE_CRATES and not src.has_forbid_unsafe:
            print(f"{src.path}: crate '{parts[2]}' must declare #![forbid(unsafe_code)]", file=sys.stderr)
            ok = False
        for ln, name in src.local_consts:
            if name in abi_consts:
                print(f"{src.path}:{ln}: no-sift-abi-redecl: local const `{name}` redeclares `sift-abi` export; import from `sift_abi`", file=sys.stderr)
                ok = False
        for ln, name in src.local_repr_c_structs:
            if name in abi_structs:
                print(f"{src.path}:{ln}: no-sift-abi-redecl: local #[repr(C)] struct `{name}` redeclares `sift-abi` export; import from `sift_abi::ffi`", file=sys.stderr)
                ok = False
        for ln, name in src.extern_c_imports:
            if name in ffi_exports and src.path.startswith(SELF_FFI_CRATES) and not src.path.startswith(INFLIGHT_SELF_FFI_PREFIXES):
                print(f"{src.path}:{ln}: no-self-ffi: extern \"C\" imports `{name}` which the workspace exports; call it directly via Rust module path", file=sys.stderr)
                ok = False
    used = set().union(*(src.value_uses for src in sources))
    aliases = [pair for src in sources for pair in src.aliases]
    while more := {name for name, alias in aliases if alias in used} - used:
        used |= more
    ok = check_boundaries(tree, sources, used, update) and ok
    for src in sources:
        for name, line in sorted(src.private_c_functions.items()):
            if name not in used:
                print(f"{src.path}:{line}: use the Rust ABI for {name} unless it is exported or passed as a callback", file=sys.stderr)
                ok = False
    callbacks = {key: fn for src in sources for key, fn in src.callbacks.items()}
    def crate_family(name):
        return name.removesuffix("-maint").removesuffix("-cold")
    c_functions = {(crate_family(src.path.split("/")[2]), fn) for src in sources for fn in {*src.c_functions, *src.pg_entries, *src.macro_functions}}
    for src in sources:
        for (table, slot), function in src.callbacks.items():
            if (crate_family(src.path.split("/")[2]), function) not in c_functions:
                print(f"{src.path}: {table}[{slot}] requires an extern C function for {function}", file=sys.stderr)
                ok = False
    used = set()
    for header in (p for base in ("postgres", "include", "test/common") for p in (tree / base).rglob("*.[ch]")):
        for line, text in enumerate(header.read_text().splitlines(), 1):
            match = re.match(r"#define (\w+) .* (sift_vtbl_\w+)\[(\d+)\]", text)
            if match:
                function, table, slot = match.groups()
                used.add((table, int(slot)))
                if callbacks.get((table, int(slot))) != function:
                    print(f"{header.relative_to(tree)}:{line}: reconcile {function} with its Rust callback table {table}", file=sys.stderr)
                    ok = False
    for table, slot in sorted(callbacks.keys() - used):
        print(f"{table}[{slot}]: remove unused callback {callbacks[table, slot]} and align the C table", file=sys.stderr)
        ok = False
    bad_suffix_re = re.compile(r"(?:_[0-9]+|(?:^|_)(?:part|chunk)_?[0-9]+|_ext|_aux)\.(?:c|h|rs)$")
    for root_dir in ("postgres", "include", "rust/crates"):
        base = tree / root_dir
        if base.is_dir():
            for fp in sorted(base.rglob("*")):
                if fp.is_file() and bad_suffix_re.search(fp.name):
                    rel = fp.relative_to(tree).as_posix()
                    print(f"{rel}: no-numbered-suffix: use semantic subfolders instead of numbered/suffixed splits", file=sys.stderr)
                    ok = False
    tl_total = sum(s.thread_local_count for s in sources)
    if tl_total > THREAD_LOCAL_CEILING:
        print(f"rust-hygiene: thread_local! block count grew to {tl_total} (ceiling {THREAD_LOCAL_CEILING}); use PgBackendCell for backend-only state", file=sys.stderr)
        ok = False
    pg_panic_total = sum(s.pg_panic_count for s in sources)
    if pg_panic_total > PG_PANIC_CEILING:
        print(f"rust-hygiene: PG crate unwrap/expect/panic/unreachable count grew to {pg_panic_total} (ceiling {PG_PANIC_CEILING}); propagate errors cleanly", file=sys.stderr)
        ok = False
    inline_40_total = sum(s.inline_40_count for s in sources)
    if inline_40_total > INLINE_40_CEILING:
        print(f"rust-hygiene: >=40L #[inline] function count grew to {inline_40_total} (ceiling {INLINE_40_CEILING}); remove #[inline] from large functions", file=sys.stderr)
        ok = False
    return ok


def check(tree, update=False):
    t0 = time.monotonic()
    paths = list_rust_files(tree)
    files = src_sources(tree, paths)
    hygiene_ok = check_hygiene(tree, paths, files, update)
    hygiene_ok = check_pointers(tree, files, update) and hygiene_ok
    clones = Clones(files)
    counts, path = clones.counts(), tree / BASELINE
    baseline = read_baseline(path)
    over = {p: n for p, n in counts.items() if n > baseline.get(p, 0)}
    under = {p: n for p, n in baseline.items() if counts.get(p, 0) < n}
    index = {src.path: fi for fi, src in enumerate(clones.files)}
    for p, n in sorted(over.items()):
        fi = index[p]
        copies = "; ".join(f"lines {clones.where_lines(fi, r)} match {clones.partner(fi, r)}" for r in clones.regions[fi])
        print(f"{p}: {n} duplicated lines, baseline allows {baseline.get(p, 0)} ({copies}). "
              "Extract the copied code into a shared helper; never raise the baseline.", file=sys.stderr)
    if over or not hygiene_ok:
        return False
    if update:
        path.write_text("\n".join([BASELINE_VERSION, *sorted(f"{p}\t{n}" for p, n in counts.items())]) + "\n", encoding="utf-8")
        print(f"rust-hygiene baseline lowered for {len(under)} files")
        return True
    for p in sorted(under):
        print(f"{p}: {counts.get(p, 0)} duplicated lines, under its row of {baseline[p]}: lower it "
              "(python3 -I scripts/check/rust-hygiene.py --update-baseline)", file=sys.stderr)
    if under:
        return False
    tl_total = sum(s.thread_local_count for s in files)
    pg_panic_total = sum(s.pg_panic_count for s in files)
    inline_40_total = sum(s.inline_40_count for s in files)
    print(f"rust-hygiene ok: {len(paths)} files <= {LOC_LIMIT} LOC, 0 inline #[cfg(test)], "
          f"unsafe isolated, 0 sift-abi redecls, 0 self-FFI, "
          f"tl={tl_total}/{THREAD_LOCAL_CEILING}, pg_panics={pg_panic_total}/{PG_PANIC_CEILING}, "
          f"inline40={inline_40_total}/{INLINE_40_CEILING}, "
          f"{sum(counts.values())} duplicated lines in {len(counts)} files ({time.monotonic() - t0:.1f}s)")
    return True


def selftest():
    from rust_hygiene_selftest import run_selftest
    run_selftest(sys.modules[__name__])


def main():
    apply_nice(10)
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("tree", nargs="?", type=Path, default=Path(__file__).resolve().parents[2])
    m = p.add_mutually_exclusive_group()
    m.add_argument("--selftest", action="store_true")
    m.add_argument("--update-baseline", action="store_true")
    m.add_argument("--report", type=Path)
    m.add_argument("--boundaries", metavar="CRATE")
    args = p.parse_args()
    try:
        if args.selftest:
            selftest()
            return 0
        tree = args.tree.resolve()
        if args.boundaries:
            sites = boundary_sites(src_sources(tree, list_rust_files(tree)), c_symbols(tree, need_external=set())[0])
            print("\n".join(site for found in sites.get(args.boundaries, ()) for site in found))
            return 0
        if args.report:
            report(Clones(src_sources(tree, list_rust_files(tree))), args.report)
            return 0
        return 0 if check(tree, args.update_baseline) else 1
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"rust-hygiene: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
