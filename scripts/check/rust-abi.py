#!/usr/bin/env python3
"""Automated C<->Rust ABI, Constant & Function Signature Drift Verifier.

Checks C<->Rust ABI invariants across rust/crates/**/src/**/*.rs against C ground
truth compiled from src/**/*.h, src/**/*.c, and PostgreSQL server headers:

  1. Constants & enums: numeric/bool Rust `const NAME: TY = EXPR;` matching a C
     `#define`, C `enum` enumerator, or PostgreSQL server constant.
  2. #[repr(C)] structs/unions: mirrors of C structs verified against C `sizeof`,
     `_Alignof`, and `offsetof` and `sizeof` of matching fields (prefix mirrors and views verify the fields only).
  3. Explicit layout assertions: `size_of`, `align_of`, `offset_of!` checked vs C.
  4. `extern "C"` function signatures (C<->Rust imports & exports): parameter count,
     return type, and parameter ABI class/width/signedness/pointer/struct-size.
  5. Trampoline calls (`tfn`/`try_fn`/`tf!`) vs the C `case` that casts the pointer (rust_abi_tramp.py).
  6. Structs by value inside a `#[repr(C)]` struct: each has a `repr` of its own (rust_abi_layout.py).

A header that does not compile alone is probed after the includes that precede it in the
files that include it. A C-named constant or struct that still yields no value is a finding.

Usage:
  rust-abi.py [--sigs] [--report|--json] [--no-cache] [--selftest]
"""

import argparse, ast, bisect, hashlib, json, math, os, re, subprocess, sys, tempfile, time
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from rust_abi_layout import check_layout
from rust_abi_includes import callback_prototypes, c_header_bases, c_inc_args, include_contexts, scan_c_source_files, scan_includes
from pg_leaves import c_leaves, rust_leaves
from rust_abi_selftest import run_selftest
from rust_abi_tramp import check_trampolines, leaf_imports

PROBE_VERSION, ALLOW_FILE, CACHE_DIR_NAME = "9", "scripts/check/rust-abi.allow", "sift-rust-abi"
SKIP_CFG_FEATURES = frozenset({"testing", "sb-shift-3"})
PROBE_FLAVOURS = ((), ("-DSIFT_TESTING",), ("-DSIFT_VULKAN",))
PG_HEADERS = (
    "postgres.h", "access/skey.h", "access/stratnum.h", "access/tableam.h", "access/toast_compression.h",
    "access/transam.h", "access/xact.h", "catalog/pg_namespace_d.h", "catalog/pg_type_d.h",
    "commands/progress.h", "executor/executor.h", "nodes/lockoptions.h", "optimizer/optimizer.h", "storage/block.h",
    "storage/buf.h", "storage/bufpage.h", "storage/lockdefs.h", "storage/off.h", "utils/dsa.h", "utils/snapshot.h",
)
PG_ALIASES = dict(p.split("=") for p in (
    "INVALID_BLOCK_NUMBER=InvalidBlockNumber INVALID_OID=InvalidOid INVALID_BUFFER=InvalidBuffer "
    "INVALID_OFFSET_NUMBER=InvalidOffsetNumber INVALID_DSA_POINTER=InvalidDsaPointer "
    "INVALID_XID=InvalidTransactionId INVALID_TXID=InvalidTransactionId INVALID_SUBXID=InvalidTransactionId "
    "FIRST_NORMAL_TRANSACTION_ID=FirstNormalTransactionId FIRST_NORMAL_XID=FirstNormalTransactionId "
    "FIRST_NORMAL_TXID=FirstNormalTransactionId FIRST_NORMAL_OID=FirstNormalObjectId "
    "BTLESS_STRAT=BTLessStrategyNumber BTLESS_STRATEGY_NUMBER=BTLessStrategyNumber "
    "BTLESS_EQUAL_STRAT=BTLessEqualStrategyNumber BTLESSEQUAL_STRATEGY_NUMBER=BTLessEqualStrategyNumber "
    "BTEQUAL_STRAT=BTEqualStrategyNumber BTEQUAL_STRATEGY_NUMBER=BTEqualStrategyNumber "
    "BTGREATER_EQUAL_STRAT=BTGreaterEqualStrategyNumber BTGREATEREQUAL_STRATEGY_NUMBER=BTGreaterEqualStrategyNumber "
    "BTGREATER_STRAT=BTGreaterStrategyNumber BTGREATER_STRATEGY_NUMBER=BTGreaterStrategyNumber "
    "ACCESS_SHARE_LOCK=AccessShareLock PG_ACCESS_SHARE_LOCK=AccessShareLock "
    "ROW_SHARE_LOCK=RowShareLock PG_ROW_SHARE_LOCK=RowShareLock "
    "ROW_EXCLUSIVE_LOCK=RowExclusiveLock PG_ROW_EXCLUSIVE_LOCK=RowExclusiveLock "
    "SHARE_UPDATE_EXCLUSIVE_LOCK=ShareUpdateExclusiveLock SHARE_LOCK=ShareLock "
    "SHARE_ROW_EXCLUSIVE_LOCK=ShareRowExclusiveLock EXCLUSIVE_LOCK=ExclusiveLock PG_EXCLUSIVE_LOCK=ExclusiveLock "
    "ACCESS_EXCLUSIVE_LOCK=AccessExclusiveLock PG_ACCESS_EXCLUSIVE_LOCK=AccessExclusiveLock "
    "LOCK_TUPLE_KEY_SHARE=LockTupleKeyShare LOCK_TUPLE_SHARE=LockTupleShare "
    "LOCK_TUPLE_NO_KEY_EXCLUSIVE=LockTupleNoKeyExclusive LOCK_TUPLE_EXCLUSIVE=LockTupleExclusive "
    "LOCK_WAIT_BLOCK=LockWaitBlock LOCK_WAIT_SKIP=LockWaitSkip LOCK_WAIT_ERROR=LockWaitError "
    "PG_TM_OK=TM_Ok PG_TM_INVISIBLE=TM_Invisible PG_TM_SELF_MODIFIED=TM_SelfModified "
    "PG_TM_UPDATED=TM_Updated PG_TM_DELETED=TM_Deleted PG_TM_BEING_MODIFIED=TM_BeingModified "
    "DATE_OID=DATEOID TIMESTAMP_OID=TIMESTAMPOID TIMESTAMPTZ_OID=TIMESTAMPTZOID PG_MAX_ALLOC_SIZE=MaxAllocSize"
).split())
PG_DIRECT_RE = re.compile(
    r"^(?:SK_|PVC_|EXEC_FLAG_|SUBXACT_EVENT_|XACT_EVENT_|PROGRESS_|TOAST_|TUPLE_LOCK_FLAG_|SNAPSHOT_|"
    r"(?:BOOL|BYTEA|CHAR|NAME|INT[248]|REGPROC|TEXT|OID|TID|XID|CID|JSON|XML|POINT|LSEG|PATH|BOX|POLYGON|LINE|"
    r"FLOAT[48]|CIRCLE|MONEY|CASH|MACADDR8?|INET|CIDR|BPCHAR|VARCHAR|DATE|TIME|TIMESTAMP|TIMESTAMPTZ|INTERVAL|"
    r"TIMETZ|BIT|VARBIT|NUMERIC|UUID|JSONB)OID$|BLCKSZ$|PG_CACHE_LINE_SIZE$|NAMEDATALEN$|VARHDRSZ$|"
    r"INDEX_MAX_KEYS$|PG_PAGE_LAYOUT_VERSION$|PG_UINT32_MAX$|PG_CATALOG_NAMESPACE$)"
)
_IB = (
    ("u8", 8, False), ("u16", 16, False), ("u32", 32, False), ("u64", 64, False), ("u128", 128, False), ("usize", 64, False),
    ("i8", 8, True), ("i16", 16, True), ("i32", 32, True), ("i64", 64, True), ("i128", 128, True), ("isize", 64, True),
    ("c_char", 8, True), ("c_schar", 8, True), ("c_uchar", 8, False), ("c_short", 16, True), ("c_ushort", 16, False),
    ("c_int", 32, True), ("c_uint", 32, False), ("c_long", 64, True), ("c_ulong", 64, False),
    ("c_longlong", 64, True), ("c_ulonglong", 64, False),
)
INT_BOUNDS = {
    k: ((-(1 << (b - 1)), (1 << (b - 1)) - 1, b, True) if s else (0, (1 << b) - 1, b, False))
    for k, b, s in _IB
}
FLOAT_TYPES = {"f32", "f64", "c_float", "c_double"}
NUMERIC_TYPES = set(INT_BOUNDS) | FLOAT_TYPES | {"bool"}
PRIMITIVE_LAYOUT = {
    **{k: (b // 8, b // 8) for k, b, _ in _IB},
    "bool": (1, 1), "f32": (4, 4), "c_float": (4, 4), "f64": (8, 8), "c_double": (8, 8),
    "AtomicBool": (1, 1), "AtomicU8": (1, 1), "AtomicI8": (1, 1), "AtomicU16": (2, 2), "AtomicI16": (2, 2),
    "AtomicU32": (4, 4), "AtomicI32": (4, 4), "AtomicU64": (8, 8), "AtomicI64": (8, 8),
    "AtomicUsize": (8, 8), "AtomicIsize": (8, 8),
}
_C_GROUPS = {
    "void": "void", "bool": "bool|_Bool", "c_char": "char",
    "i8": "signed char|int8|int8_t", "u8": "unsigned char|uint8|uint8_t|bits8",
    "i16": "short|short int|signed short|int16|int16_t|AttrNumber",
    "u16": "unsigned short|unsigned short int|uint16|uint16_t|bits16|OffsetNumber|StrategyNumber",
    "i32": ("int|signed|signed int|int32|int32_t|Buffer|LOCKMODE|ForkNumber|LockAcquireResult|TM_Result|"
            "GucSource|LockTupleMode|LockWaitPolicy|SubXactEvent|XactEvent|AggStrategy|ScanDirection|CmdType|NodeTag|"
            "SortByDir|SortByNulls|LWLockMode|JsonPathItemType|ProcNumber|BackendId|DateADT"),
    "u32": ("unsigned|unsigned int|uint32|uint32_t|bits32|Oid|BlockNumber|TransactionId|CommandId|"
            "SubTransactionId|MultiXactId|MultiXactOffset|pg_crc32c|RegProcedure|regproc|AclMode|Index|"
            "uint|RelFileNumber|dsm_handle"),
    "i64": "long|long int|signed long|long long|long long int|int64|int64_t|off_t|TimestampTz|Timestamp|TimeOffset|TimeADT|pg_time_t",
    "isize": "intptr_t|ssize_t|ptrdiff_t",
    "u64": "unsigned long|unsigned long int|unsigned long long|unsigned long long int|uint64|uint64_t|Datum|XLogRecPtr|dsa_pointer|FullTransactionId",
    "usize": "size_t|Size|uintptr_t", "f32": "float|float4", "f64": "double|float8|Cost", "SiftStatus": "SiftStatus",
    "ptr": ("Relation|Snapshot|MemoryContext|TupleDesc|ScanKey|Page|Pointer|Item|StringInfo|IndexScanDesc|"
            "TableScanDesc|ResourceOwner|FunctionCallInfo|HeapTuple|IndexTuple|MinimalTuple|ItemPointer|"
            "BufferAccessStrategy|SMgrRelation|Block|SiftHostMemCtx|Form_pg_attribute|ParamListInfo|"
            "ParallelTableScanDesc|SortCoordinate|IndexBulkDeleteCallback|XactCallback"),
    "struct:LockRelId:8": "LockRelId", "struct:ItemPointerData:6": "ItemPointerData",
}
C_PRIM_ABI = {tok: abi for abi, toks in _C_GROUPS.items() for tok in toks.split("|")}
RS_PRIM_ABI = {
    "()": "void", "c_void": "void", "!": "void", "bool": "bool", "c_char": "c_char",
    "i8": "i8", "c_schar": "i8", "u8": "u8", "c_uchar": "u8", "i16": "i16", "c_short": "i16",
    "u16": "u16", "c_ushort": "u16", "i32": "i32", "c_int": "i32", "u32": "u32", "c_uint": "u32",
    "i64": "i64", "c_long": "i64", "c_longlong": "i64", "u64": "u64", "c_ulong": "u64", "c_ulonglong": "u64",
    "isize": "isize", "usize": "usize", "f32": "f32", "c_float": "f32", "f64": "f64", "c_double": "f64",
    "SiftStatus": "SiftStatus", "FullTransactionId": "u64", "CFullTransactionId": "u64",
}

C_COMMENT_RE = re.compile(r"/\*.*?\*/|//[^\n]*", re.S)
RS_STRIP_RE = re.compile(r'r(#*)"(?s:.*?)"\1|"(?:\\.|[^"\\])*"|//[^\n]*|/\*(?:[^*]|\*(?!/))*\*/')
C_DEFINE_RE = re.compile(r"^[ \t]*#[ \t]*define[ \t]+([A-Z][A-Z0-9_]*)(?=[ \t]+)(.*)$", re.M)
C_ENUM_RE = re.compile(r"\benum(?:\s+\w+)?\s*\{([^}]*)\}", re.S)
C_ATTR = (r"(?:__attribute__\s*\(\((?:[^()]|\([^()]*\))*\)\)\s*|pg_attribute_\w+\s*\((?:[^()]|\([^()]*\))*\)\s*"
          r"|_Alignas\s*\((?:[^()]|\([^()]*\))*\)\s*)*")
C_SIG_KW = re.compile(
    r"\b(?:__attribute__\s*\(\((?:[^()]|\([^()]*\))*\)\)|pg_attribute_\w+(?:\s*\((?:[^()]|\([^()]*\))*\))?"
    r"|pg_nodiscard|pg_noreturn|_Noreturn|PGDLLIMPORT|SIFT_COLD|SIFT_HOT|SIFT_INTERNAL"
    r"|extern|inline|__inline__|__restrict__|restrict|register)\b"
)
C_STRUCT_RE = re.compile(rf"\b(typedef\s+)?(struct|union)\s+{C_ATTR}(?:([A-Za-z_]\w*)\s+{C_ATTR})?\{{")
C_TAIL_RE = re.compile(rf"\s*{C_ATTR}([A-Za-z_]\w*)\s*;")
C_HDR_REF_RE = re.compile(r"`((?:src/)?[A-Za-z0-9_./-]+\.h)`")
RS_CONST_RE = re.compile(r"(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?const\s+([A-Z][A-Z0-9_]*)\s*:\s*([A-Za-z0-9_:]+)\s*=\s*([^;]+);")
RS_TYPE_ALIAS_RE = re.compile(r"(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?type\s+([A-Za-z_]\w*)\s*=\s*([^;]+);")
RS_ENUM_RE = re.compile(r"#\[repr\(\s*(u8|u16|u32|u64|i8|i16|i32|i64|usize|isize|C)\s*\)\](?:\s*#\[[^\]]*\])*\s*(?:pub(?:\([^)]*\))?\s+)?enum\s+([A-Za-z_]\w*)")
RS_STRUCT_RE = re.compile(r"(#\[repr\(((?:[^()]|\([^()]*\))+)\)\](?:\s*#\[[^\]]*\])*)\s*(pub(?:\([^)]*\))?\s+)?(struct|union)\s+([A-Za-z_]\w*)(\s*<[^>]*>)?\s*(\{|\()")
RS_ASSERT_SIZE_RE = re.compile(r"(?:assert!|assert_eq!)\s*\(\s*(?:(?:core|std)::mem::)?(size_of|align_of)::<([A-Za-z_]\w*)>\(\)\s*(?:==|,)\s*([^),]+)")
RS_ASSERT_OFF_RE = re.compile(r"(?:assert!|assert_eq!)\s*\(\s*(?:(?:core|std)::mem::)?offset_of!\(\s*([A-Za-z_]\w*)\s*,\s*([A-Za-z_#]\w*)\s*\)\s*(?:==|,)\s*([^),]+)")
RS_MIRROR_RE = re.compile(
    r"(?:C-ABI\s+mirror\s+of|ABI\s+mirror\s+of|mirror(?:s|ing)?\s+(?:of\s+)?(?:C\s+)?|"
    r"matching\s+(?:C\s+)?|C\s+layout\s+for)\s*`([A-Za-z_]\w*)`"
    r"|`([A-Za-z_]\w*)`\s*\(\s*`([^`]+\.h)`|\(\s*`([A-Za-z_]\w*)`\s+in\s+`([^`]+\.h)`", re.I,
)
RS_SUBMEMBER_RE = re.compile(
    r"\b(?:value\s+union|tail\s+union|sub-?struct|element\s+of|member\s+of|field\s+of|"
    r"embedded\s+union|immediate\s+union|nested\s+(?:struct|union)|measure\s+slot|anonymous\s+\w+\s+struct|view\s+of)\b", re.I,
)
RS_PREFIX_RE = re.compile(r"\b(?:prefix|header\s+of|header\s*\(|head\s+of)\b", re.I)
CFG_FEAT_RE = re.compile(r'#\[\s*cfg\s*\(\s*feature\s*=\s*"([^"]+)"\s*\)\s*\]')
CAST_PAT = re.compile(
    r"\bas\s+(u8|u16|u32|u64|u128|usize|i8|i16|i32|i64|i128|isize|f32|f64|"
    r"c_int|c_uint|c_long|c_ulong|c_char|c_uchar|c_short|c_ushort|c_float|c_double|bool)\b"
)
PREFIX_SUFFIXES = ("Prefix", "PrefixC", "Hdr", "HdrC", "Header", "HeaderC", "Head", "HeadC", "View")
PREFIX_RE = re.compile(f"(?:{'|'.join(PREFIX_SUFFIXES)})$")
align_up = lambda v, a: (v + a - 1) & ~(a - 1) if a > 1 else v
strip_c = lambda text: C_COMMENT_RE.sub(lambda m: "\n" * m.group(0).count("\n"), text)
strip_rs = lambda text: RS_STRIP_RE.sub(lambda m: "\n" * m.group(0).count("\n") if m.group(0)[0] == "/" else m.group(0), text)

def find_balanced(text, open_idx, op="{", cl="}"):
    depth, i, n = 0, open_idx, len(text)
    while i < n:
        c = text[i]
        if c == op: depth += 1
        elif c == cl:
            depth -= 1
            if depth == 0: return i
        elif c == '"':
            i += 1
            while i < n and text[i] != '"': i += 2 if text[i] == "\\" else 1
        i += 1
    return -1

def split_top(s, sep=","):
    parts, cur, dp, db, da = [], [], 0, 0, 0
    for i, ch in enumerate(s):
        if ch in "([": dp += ch == "("; db += ch == "["
        elif ch in ")]": dp -= ch == ")"; db -= ch == "]"
        elif ch == "<": da += 1
        elif ch == ">" and not (i > 0 and s[i - 1] == "-"): da = max(0, da - 1)
        elif ch == sep and dp == db == da == 0: parts.append("".join(cur).strip()); cur = []; continue
        cur.append(ch)
    if "".join(cur).strip(): parts.append("".join(cur).strip())
    return parts

def strip_c_blocks(text):
    out, depth, i, n = [], 0, 0, len(text)
    while i < n:
        c = text[i]
        if c == "{":
            depth += 1
            if depth == 1: out.append("{}")
        elif c == "}": depth = max(0, depth - 1)
        elif c in ('"', "'") and depth == 0:
            q = c; out.append(c); i += 1
            while i < n and text[i] != q: i += 2 if text[i] == "\\" else 1
            if i < n: out.append(text[i])
        elif depth == 0: out.append(c)
        i += 1
    return "".join(out)

def has_skipped_cfg(lines, line_1based):
    for idx in range(line_1based - 2, -1, -1):
        st = lines[idx].strip()
        if not st or st.startswith("//"): continue
        if st.startswith("#["):
            if (m := CFG_FEAT_RE.search(st)) and m.group(1) in SKIP_CFG_FEATURES: return True
            continue
        break
    return False

FLEXIBLE = set()  # C fields without a size, by name

def parse_c_struct_fields(body):
    fields, stmt, depth = [], [], 0
    for c in body:
        if c == "{": depth += 1; stmt.append(" ")
        elif c == "}": depth = max(0, depth - 1); stmt.append(" ")
        elif c == ";" and depth == 0:
            s = re.sub(C_ATTR, "", "".join(stmt).strip()); stmt = []
            if not s or s.startswith(("#", "_Static_assert", "StaticAssert")): continue
            for decl in s.split(","):
                decl = decl.split(":")[0].strip()
                if (fp := re.search(r"\(\s*\*\s*([A-Za-z_]\w*)\s*\)", decl)): fields.append(fp.group(1)); continue
                if (fm := re.search(r"([A-Za-z_]\w*)\s*\[\s*(?:FLEXIBLE_ARRAY_MEMBER)?\s*\]", decl)): FLEXIBLE.add(fm.group(1))
                if (m := re.search(r"([A-Za-z_]\w*)\s*$", re.sub(r"\[[^\]]*\]", "", decl).strip())): fields.append(m.group(1))
        elif depth == 0: stmt.append(c)
    return fields

def scan_c_headers(src_dir):
    macros, enums, structs, header_bytes = defaultdict(list), defaultdict(list), defaultdict(list), {}
    pg_inc_dir = src_dir.parent / "postgres" / "include"
    for base, rel_base in c_header_bases(src_dir):
     for path in sorted(base.rglob("*.h")):
        if base == src_dir.parent / "postgres" and pg_inc_dir in path.parents: continue
        raw = path.read_bytes(); rel = path.relative_to(rel_base).as_posix(); header_bytes[rel] = raw
        text = raw.decode("utf-8", errors="ignore")
        for m in C_DEFINE_RE.finditer(re.sub(r"\\\r?\n", " ", text)):
            name, rhs = m.group(1), strip_c(m.group(2)).strip()
            if (not rhs or rhs.startswith(('"', "'", 'L"', "{", "extern ", "static ", "typedef ", "struct ", "union ", "enum "))
                    or any(tok in rhs for tok in ("{", ";", "->"))): continue
            if rel not in macros[name]: macros[name].append(rel)
        clean = strip_c(text)
        for em in C_ENUM_RE.finditer(clean):
            for item in em.group(1).split(","):
                if (im := re.match(r"\s*([A-Z][A-Z0-9_]*)\b", item)) and rel not in enums[im.group(1)]: enums[im.group(1)].append(rel)
        for sm in C_STRUCT_RE.finditer(clean):
            is_td, kind, tag = bool(sm.group(1)), sm.group(2), sm.group(3)
            if (close := find_balanced(clean, sm.end() - 1)) < 0: continue
            fields = parse_c_struct_fields(clean[sm.end():close])
            tail_m = C_TAIL_RE.match(clean[close + 1:close + 200])
            td_name = tail_m.group(1) if (is_td and tail_m) else None
            if td_name: structs[td_name].append((rel, True, kind == "union", fields))
            if tag and tag != td_name: structs[tag].append((rel, False, kind == "union", fields))
    return macros, enums, structs, header_bytes

def parse_rs_fields(body):
    fields = []
    for part in split_top(body):
        if any(m.group(1) in SKIP_CFG_FEATURES for m in CFG_FEAT_RE.finditer(part)): continue
        part = re.sub(r"#\[(?:[^\[\]]|\[[^\]]*\])*\]", "", part).strip()
        if (m := re.match(r"(?:pub(?:\([^)]*\))?\s+)?(r#[A-Za-z_]\w*|[A-Za-z_]\w*)\s*:\s*(.+)$", part, re.S)):
            fields.append((m.group(1).removeprefix("r#"), re.sub(r"\s+", " ", m.group(2).strip())))
    return fields

def scan_rs_extern_fns(clean, rel, crate, nls):
    items, line_of = [], lambda pos: bisect.bisect_right(nls, pos) + 1
    items.extend(leaf_imports(clean, rel, crate, line_of))
    for m in re.finditer(r'\b(?:unsafe\s+)?extern\s+"C(?:-unwind)?"\s*\{', clean):
        if (end := find_balanced(clean, m.end() - 1)) < 0: continue
        body, pos = clean[m.end():end], 0
        for fm in re.finditer(r'((?:#\[(?:[^\[\]]|\[[^\]]*\])*\]\s*)*)(?:pub(?:\([^)]*\))?\s+)?(?:(?:unsafe|safe)\s+)?fn\s+([A-Za-z_]\w*)\s*\(', body):
            if fm.start() < pos or (cp := find_balanced(body, fm.end() - 1, "(", ")")) < 0 or (semi := body.find(";", cp)) < 0: continue
            tail = body[cp + 1:semi].strip()
            lm = re.search(r'link_name\s*=\s*"([^"]+)"', fm.group(1))
            items.append(("import", rel, crate, line_of(m.end() + fm.start()), lm.group(1) if lm else fm.group(2), body[fm.end():cp], tail[2:].strip() if tail.startswith("->") else "()"))
            pos = semi + 1
    for fm in re.finditer(r'((?:#\[(?:[^\[\]]|\[[^\]]*\])*\]\s*)*)(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?extern\s+"C(?:-unwind)?"\s+fn\s+([A-Za-z_]\w*)\s*\(', clean):
        attrs = fm.group(1)
        if (cp := find_balanced(clean, fm.end() - 1, "(", ")")) < 0 or (br := clean.find("{", cp)) < 0: continue
        tail = clean[cp + 1:br].strip()
        em = re.search(r'export_name\s*=\s*"([^"]+)"', attrs)
        kind = "export" if "no_mangle" in attrs or em else "callback"
        items.append((kind, rel, crate, line_of(fm.start()), em.group(1) if em else fm.group(2), clean[fm.end():cp], tail[2:].strip() if tail.startswith("->") else "()"))
    return items

def scan_rust_workspace(rust_dir):
    consts, aliases, structs, enums, asserts, sigs = [], [], [], [], [], []
    crates_dir = rust_dir / "crates"
    if not crates_dir.is_dir(): return consts, aliases, structs, enums, asserts, sigs
    for rs_path in sorted(crates_dir.rglob("*.rs")):
        rel = rs_path.relative_to(rust_dir.parent).as_posix()
        parts = rs_path.relative_to(crates_dir).parts
        if len(parts) < 2: continue
        crate, in_src = parts[0], parts[1] == "src"
        raw = rs_path.read_text(encoding="utf-8", errors="ignore"); clean = strip_rs(raw)
        nls = [i for i, ch in enumerate(clean) if ch == "\n"]
        line_of, lines = lambda pos: bisect.bisect_right(nls, pos) + 1, raw.splitlines()
        skip_spans = [(c.start(), eb) for c in re.finditer(r'#\[\s*cfg\s*\(\s*feature\s*=\s*"([^"]+)"\s*\)\s*\]\s*const\s+_\s*:\s*\(\)\s*=\s*\{', clean)
                      if c.group(1) in SKIP_CFG_FEATURES and (eb := find_balanced(clean, c.end() - 1)) > 0]
        in_skip = lambda pos, line: has_skipped_cfg(lines, line) or any(s <= pos <= e for s, e in skip_spans)
        for am in RS_ASSERT_SIZE_RE.finditer(clean):
            ln = line_of(am.start())
            if not in_skip(am.start(), ln): asserts.append((am.group(1), rel, crate, ln, am.group(2), None, am.group(3).strip()))
        for am in RS_ASSERT_OFF_RE.finditer(clean):
            ln = line_of(am.start())
            if not in_skip(am.start(), ln): asserts.append(("offset_of", rel, crate, ln, am.group(1), am.group(2).removeprefix("r#"), am.group(3).strip()))
        if not in_src: continue
        expanded = rust_leaves(clean)
        sigs.extend(scan_rs_extern_fns(expanded, rel, crate, [m.start() for m in re.finditer("\n", expanded)] if expanded is not clean else nls))
        file_refs = [h.removeprefix("src/") for h in C_HDR_REF_RE.findall(raw[:4000])]
        impls = [(im.end() - 1, cl, im.group(1)) for im in re.finditer(r"\bimpl(?:<[^>]*>)?\s+(?:[A-Za-z_]\w*::)*([A-Za-z_]\w*)(?:<[^>]*>)?\s*\{", clean) if (cl := find_balanced(clean, im.end() - 1)) > 0]
        for cm in RS_CONST_RE.finditer(clean):
            name, ty, expr = cm.group(1), cm.group(2).split("::")[-1], cm.group(3).strip()
            if ty not in NUMERIC_TYPES or has_skipped_cfg(lines, line := line_of(cm.start())): continue
            owner = next((ow for s, e, ow in impls if s < cm.start() < e), None)
            near_refs = [h.removeprefix("src/") for h in C_HDR_REF_RE.findall("\n".join(lines[max(0, line - 9):line]))]
            consts.append((rel, crate, line, owner, name, ty, re.sub(r"\s+", " ", expr), near_refs + file_refs))
        for tm in RS_TYPE_ALIAS_RE.finditer(clean): aliases.append((crate, rel, tm.group(1), re.sub(r"\s+", " ", tm.group(2).strip())))
        for em in RS_ENUM_RE.finditer(clean): enums.append((crate, rel, em.group(2), em.group(1)))
        for sm in RS_STRUCT_RE.finditer(clean):
            rargs, vis, kind, name, gen, opener = sm.group(2), bool(sm.group(3)), sm.group(4), sm.group(5), bool(sm.group(6)), sm.group(7)
            is_c, is_tr = bool(re.search(r"\bC\b", rargs)), bool(re.search(r"\btransparent\b", rargs))
            if not (is_c or is_tr) or has_skipped_cfg(lines, line := line_of(sm.start())): continue
            am, pm = re.search(r"\balign\s*\(\s*(\d+)\s*\)", rargs), re.search(r"\bpacked(?:\s*\(\s*(\d+)\s*\))?", rargs)
            doc_lines, idx = [], line - 2
            while idx >= 0 and len(doc_lines) < 10:
                st = lines[idx].strip()
                if st.startswith("///"): doc_lines.append(st); idx -= 1
                elif st.startswith("#["): idx -= 1
                else: break
            doc = "\n".join(reversed(doc_lines))
            is_sub, is_pre, c_name, c_hdr = bool(RS_SUBMEMBER_RE.search(doc)), bool(RS_PREFIX_RE.search(doc)), None, None
            if not is_sub:
                if (mm := RS_MIRROR_RE.search(doc)): c_name, c_hdr = mm.group(1) or mm.group(2) or mm.group(4), mm.group(3) or mm.group(5)
                if c_hdr is None and (hm := C_HDR_REF_RE.search(doc)): c_hdr = hm.group(1)
                if c_hdr: c_hdr = c_hdr.removeprefix("src/")
            fields = []
            if opener == "{":
                if (close := find_balanced(clean, sm.end() - 1)) > 0: fields = parse_rs_fields(clean[sm.end():close])
            elif (close := clean.find(")", sm.end())) > 0:
                inner = re.sub(r"^(?:pub(?:\([^)]*\))?\s+)", "", clean[sm.end():close].strip()).rstrip(",")
                if inner: fields = [("0", re.sub(r"\s+", " ", inner))]
            structs.append({
                "file": rel, "crate": crate, "line": line, "name": name, "vis": vis, "kind": kind,
                "is_transparent": is_tr, "explicit_align": int(am.group(1)) if am else None,
                "packed": int(pm.group(1)) if (pm and pm.group(1)) else (1 if pm else None),
                "generic": gen, "fields": fields, "c_name": c_name, "c_hdr": c_hdr,
                "is_prefix": is_pre, "is_submember": is_sub, "hdr_refs": file_refs,
            })
    return consts, aliases, structs, enums, asserts, sigs

def cast_value(val, ty):
    if ty in FLOAT_TYPES: return float(val)
    if ty == "bool": return 1 if val else 0
    if ty not in INT_BOUNDS: return None
    _, _, bits, signed = INT_BOUNDS[ty]
    iv = int(val) & ((1 << bits) - 1)
    return iv - (1 << bits) if (signed and iv >= (1 << (bits - 1))) else iv

def find_lhs_start(s, end_idx):
    j = end_idx - 1
    while j >= 0 and s[j].isspace(): j -= 1
    if j < 0: return -1
    if s[j] == ")":
        d, k = 1, j - 1
        while k >= 0 and d: d += (s[k] == ")") - (s[k] == "("); k -= 1
        return k + 1
    k = j
    while k >= 0 and (s[k].isalnum() or s[k] in "_."): k -= 1
    return k + 1

def normalize_rust_expr(expr, lookup_const, lookup_layout):
    s = expr.strip()
    if not s or "if " in s or "match " in s or "{" in s: return None
    s = re.sub(r'\b(u16|u32|u64|i32|i64)::from_(le|be)_bytes\(\s*\*?b"([^"]+)"\s*\)',
               lambda m: str(int.from_bytes(m.group(3).encode("latin1"), "little" if m.group(2) == "le" else "big")), s)
    s = re.sub(r"(?:(?:core|std)::mem::)?(size_of|align_of)::<([A-Za-z0-9_:]+)>\(\)",
               lambda m: ("__U__" if (lay := lookup_layout(m.group(2).split("::")[-1])) is None else str(lay[0 if m.group(1) == "size_of" else 1])), s)
    s = re.sub(r"\b([ui](?:8|16|32|64|128|size))::(MIN|MAX)\b", lambda m: f"({INT_BOUNDS[m.group(1)][0 if m.group(2) == 'MIN' else 1]})", s)
    def repl_path(m):
        p = m.group(0).split("::")
        v = lookup_const(p[1], owner=p[0]) if (len(p) == 2 and p[0][0].isupper()) else None
        if v is None: v = lookup_const(p[-1])
        return f"({v!r})" if v is not None else "__U__"
    s = re.sub(r"\b(?:[A-Za-z_]\w*::)+[A-Z][A-Z0-9_]*\b", repl_path, s)
    for meth, tok in (("div_ceil", "__DIV_CEIL__("), ("wrapping_add", "__WADD__("), ("wrapping_sub", "__WSUB__("),
                      ("wrapping_mul", "__WMUL__("), ("wrapping_shl", "__WSHL__("), ("wrapping_shr", "__WSHR__("),
                      ("saturating_sub", "__SSUB__("), ("pow", "__POW__(")):
        if f".{meth}" not in s: continue
        s = re.sub(rf"\.{meth}\s*\(", tok, s)
        while tok in s:
            idx = s.index(tok)
            if (ls := find_lhs_start(s, idx)) < 0: return None
            op, d, k = idx + len(tok) - 1, 1, idx + len(tok)
            while k < len(s) and d: d += (s[k] == "(") - (s[k] == ")"); k += 1
            if d != 0: return None
            s = s[:ls] + f"{tok[2:-2]}({s[ls:idx].strip()}, {s[op + 1:k - 1]})" + s[k:]
    s = re.sub(r"\b(0[xX][0-9a-fA-F_]+|0[bB][01_]+|0[oO][0-7_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?[\d_]+)?)(?:_?(?:u8|u16|u32|u64|u128|usize|i8|i16|i32|i64|i128|isize|f32|f64))?\b",
               lambda m: m.group(1).replace("_", ""), s)
    while (cm := CAST_PAT.search(s)):
        if (ls := find_lhs_start(s, cm.start())) < 0: return None
        s = s[:ls] + f'CAST({s[ls:cm.start()].strip()}, "{cm.group(1)}")' + s[cm.end():]
    return re.sub(r"\bfalse\b", "False", re.sub(r"\btrue\b", "True", re.sub(r"!(?!=)", "~", s)))

def eval_rust_expr(expr, target_ty, lookup_const, lookup_layout):
    norm = normalize_rust_expr(expr, lookup_const, lookup_layout)
    if norm is None or "__U__" in norm: return None
    try: tree = ast.parse(norm, mode="eval")
    except SyntaxError: return None
    is_float = target_ty in FLOAT_TYPES

    def ev(n):
        if isinstance(n, ast.Constant):
            return (1 if n.value else 0) if isinstance(n.value, bool) else (n.value if isinstance(n.value, (int, float)) else None)
        if isinstance(n, ast.Name): return lookup_const(n.id)
        if isinstance(n, ast.UnaryOp):
            if (v := ev(n.operand)) is None: return None
            if isinstance(n.op, ast.UAdd): return +v
            if isinstance(n.op, ast.USub): return -v
            if isinstance(n.op, ast.Invert) and isinstance(v, int): return cast_value(~v, target_ty) if target_ty in INT_BOUNDS else ~v
            return None
        if isinstance(n, ast.BinOp):
            a, b, op = ev(n.left), ev(n.right), n.op
            if a is None or b is None: return None
            if type(op) in (ast.Add, ast.Sub, ast.Mult):
                return (a + b) if isinstance(op, ast.Add) else ((a - b) if isinstance(op, ast.Sub) else a * b)
            if isinstance(op, ast.Div) and b != 0:
                return a / b if (isinstance(a, float) or isinstance(b, float) or is_float) else (-(abs(a) // abs(b)) if (a < 0) ^ (b < 0) else abs(a) // abs(b))
            if isinstance(op, ast.Mod) and b != 0 and not (isinstance(a, float) or isinstance(b, float)):
                return -(abs(a) % abs(b)) if a < 0 else abs(a) % abs(b)
            if isinstance(a, int) and isinstance(b, int):
                if isinstance(op, ast.LShift) and 0 <= b <= 128: return a << b
                if isinstance(op, ast.RShift) and 0 <= b <= 128: return a >> b
                if isinstance(op, ast.BitOr): return a | b
                if isinstance(op, ast.BitAnd): return a & b
                if isinstance(op, ast.BitXor): return a ^ b
            return None
        if isinstance(n, ast.Call) and isinstance(n.func, ast.Name) and len(n.args) == 2:
            fn = n.func.id
            a, b = ev(n.args[0]), (n.args[1].value if fn == "CAST" else ev(n.args[1]))
            if a is None or b is None: return None
            ops = {"CAST": lambda: cast_value(a, b), "DIV_CEIL": lambda: (int(a) + int(b) - 1) // int(b) if b > 0 else None,
                   "WADD": lambda: cast_value(int(a) + int(b), target_ty), "WSUB": lambda: cast_value(int(a) - int(b), target_ty),
                   "WMUL": lambda: cast_value(int(a) * int(b), target_ty), "WSHL": lambda: cast_value(int(a) << (int(b) & 63), target_ty),
                   "WSHR": lambda: cast_value(int(a) >> (int(b) & 63), target_ty), "SSUB": lambda: max(0, int(a) - int(b)),
                   "POW": lambda: int(a) ** int(b) if 0 <= int(b) <= 64 else None}
            return ops[fn]() if fn in ops else None
        return None
    res = ev(tree.body)
    return None if res is None else cast_value(res, target_ty)

def resolve_all_rust(consts, aliases, structs, enums):
    c_file, c_crate, c_owner, c_glob = {}, defaultdict(dict), {}, defaultdict(set)
    a_file, a_crate, a_glob = {}, defaultdict(dict), defaultdict(set)
    e_file, e_crate, e_glob = {}, defaultdict(dict), defaultdict(set)
    er_file, er_crate, er_glob = {}, defaultdict(dict), defaultdict(set)
    l_file, l_crate, l_glob = {}, defaultdict(dict), defaultdict(set)
    for cr, fl, nm, tgt in aliases: a_file[(fl, nm)] = a_crate[cr][nm] = tgt; a_glob[nm].add(tgt)
    for cr, fl, nm, rty in enums:
        er_file[(fl, nm)] = er_crate[cr][nm] = rty; er_glob[nm].add(rty)
        if (lay := (4, 4) if rty == "C" else PRIMITIVE_LAYOUT.get(rty)):
            e_file[(fl, nm)] = e_crate[cr][nm] = lay; e_glob[nm].add(lay)

    def mk_const(cr, fl):
        def lk(nm, owner=None):
            if owner is not None:
                if (cr, owner, nm) in c_owner: return c_owner[(cr, owner, nm)]
                cands = {v for (_, ow, n), v in c_owner.items() if ow == owner and n == nm}
                if len(cands) == 1: return next(iter(cands))
            if (fl, nm) in c_file: return c_file[(fl, nm)]
            if nm in c_crate[cr]: return c_crate[cr][nm]
            vs = c_glob.get(nm)
            return next(iter(vs)) if vs and len(vs) == 1 else None
        return lk

    def mk_lay(cr, fl):
        def lk(nm):
            if (fl, nm) in l_file: return l_file[(fl, nm)][:2]
            if nm in l_crate[cr]: return l_crate[cr][nm][:2]
            vs = l_glob.get(nm)
            return next(iter(vs)) if vs and len(vs) == 1 else None
        return lk

    def type_lay(tstr, cr, fl, depth=0):
        t = tstr.strip()
        if not t or depth > 12: return None
        if t == "()": return (0, 1)
        if t.startswith("[") and t.endswith("]"):
            inner, db, dp, da, semi = t[1:-1], 0, 0, 0, -1
            for idx, ch in enumerate(inner):
                if ch in "[(<": db += ch == "["; dp += ch == "("; da += ch == "<"
                elif ch in "])": db -= ch == "]"; dp -= ch == ")"
                elif ch == ">" and not (idx > 0 and inner[idx - 1] == "-"): da = max(0, da - 1)
                elif ch == ";" and db == dp == da == 0: semi = idx
            if semi < 0: return None
            el = type_lay(inner[:semi], cr, fl, depth + 1)
            nv = eval_rust_expr(inner[semi + 1:], "usize", mk_const(cr, fl), mk_lay(cr, fl)) if el else None
            return (el[0] * nv, el[1]) if isinstance(nv, int) and nv >= 0 else None
        if t.startswith(("*const ", "*mut ", "&", "extern ", "unsafe extern ", "fn(", "fn (")): return (8, 8)
        if (gm := re.match(r"^(?:[A-Za-z_]\w*::)*([A-Za-z_]\w*)\s*<(.+)>$", t)):
            base, inner = gm.group(1), gm.group(2).strip()
            if base in ("NonNull", "AtomicPtr"): return (8, 8)
            if base == "PhantomData": return (0, 1)
            if base in ("Cell", "UnsafeCell", "MaybeUninit", "ManuallyDrop", "Wrapping"): return type_lay(inner, cr, fl, depth + 1)
            if base == "Option":
                if "fn(" in inner or "fn (" in inner or inner.startswith(("NonNull<", "&")): return (8, 8)
                al = a_file.get((fl, inner)) or a_crate[cr].get(inner) or (next(iter(a_glob[inner])) if len(a_glob.get(inner, ())) == 1 else None)
                return (8, 8) if (al and ("fn(" in al or "fn (" in al)) else None
            return None
        sh = t.split("::")[-1]
        if sh in PRIMITIVE_LAYOUT: return PRIMITIVE_LAYOUT[sh]
        for mp in (e_file, l_file):
            if (fl, sh) in mp: return mp[(fl, sh)][:2]
        for mp in (e_crate, l_crate):
            if sh in mp[cr]: return mp[cr][sh][:2]
        for mp in (e_glob, l_glob):
            if len(mp.get(sh, ())) == 1: return next(iter(mp[sh]))
        tgt = a_file.get((fl, sh)) or a_crate[cr].get(sh) or (next(iter(a_glob[sh])) if len(a_glob.get(sh, ())) == 1 else None)
        return type_lay(tgt, cr, fl, depth + 1) if (tgt and tgt != t) else None
    cvals, slays = {}, {}
    for _ in range(8):
        changed = False
        for i, (fl, cr, _, ow, nm, ty, expr, _) in enumerate(consts):
            if i not in cvals and (v := eval_rust_expr(expr, ty, mk_const(cr, fl), mk_lay(cr, fl))) is not None:
                cvals[i] = v; changed = True
                if ow: c_owner[(cr, ow, nm)] = v
                else: c_file[(fl, nm)] = c_crate[cr][nm] = v; c_glob[nm].add(v)
        for i, st in enumerate(structs):
            if i in slays or st["generic"]: continue
            if st["is_transparent"]:
                if len(st["fields"]) != 1 or (flay := type_lay(st["fields"][0][1], st["crate"], st["file"])) is None: continue
                lay = (flay[0], flay[1], {st["fields"][0][0]: 0})
            else:
                flays = [(fn, type_lay(ft, st["crate"], st["file"])) for fn, ft in st["fields"]]
                if any(fl is None for _, fl in flays): continue
                ba, pk, off, ma, offs = st["explicit_align"] or 1, st["packed"], 0, st["explicit_align"] or 1, {}
                for fn, (fs, fa) in flays:
                    ea = min(fa, pk) if pk else fa
                    if st["kind"] == "union": off, ma, offs[fn] = max(off, fs), max(ma, ea), (0, fs)
                    else: off = align_up(off, ea); offs[fn], off, ma = (off, fs), off + fs, max(ma, ea)
                lay = (align_up(off, ma), ma, offs)
            slays[i] = l_file[(st["file"], st["name"])] = l_crate[st["crate"]][st["name"]] = lay
            l_glob[st["name"]].add(lay[:2]); changed = True
        if not changed: break
    return cvals, slays, mk_const, mk_lay, (a_file, a_crate, a_glob, er_file, er_crate, er_glob, l_file, l_crate, l_glob)

# `#undef printf` restores libc printf after postgres.h redefines it to pg_printf.
C_PREAMBLE = (
    "#include <stddef.h>\n#include <stdint.h>\n#include <stdbool.h>\n#include <stdio.h>\n#undef printf\n"
    'static void _ei(const char *h,const char *n,long long v){printf("C\\t%s\\t%s\\ti\\t%lld\\n",h,n,v);}\n'
    'static void _eu(const char *h,const char *n,unsigned long long v){printf("C\\t%s\\t%s\\tu\\t%llu\\n",h,n,v);}\n'
    'static void _ef(const char *h,const char *n,double v){printf("C\\t%s\\t%s\\tf\\t%.17g\\n",h,n,v);}\n'
    'static void _es(const char *h,const char *n,size_t s,size_t a){printf("S\\t%s\\t%s\\t%zu\\t%zu\\n",h,n,s,a);}\n'
    'static void _eo(const char *h,const char *n,const char *f,size_t o,size_t s){printf("F\\t%s\\t%s\\t%s\\t%zu,%zu\\n",h,n,f,o,s);}\n'
    "#define _EMIT(H,N,X) _Generic((X),_Bool:_eu,char:_ei,signed char:_ei,unsigned char:_eu,short:_ei,"
    "unsigned short:_eu,int:_ei,unsigned int:_eu,long:_ei,unsigned long:_eu,long long:_ei,unsigned long long:_eu,"
    "float:_ef,double:_ef,long double:_ef)(H,N,(X))\n"
)
_scratch_dir = tempfile.gettempdir

def compile_probe(src_code, src_dir, pg_inc, pg_cpp, extra_flags=()):
    with tempfile.NamedTemporaryFile(suffix=".c", mode="w", encoding="utf-8", delete=False, dir=_scratch_dir()) as f:
        f.write(src_code); cpath = f.name
    exe = cpath + ".bin"
    try:
        cmd = ["cc", "-O0", "-w", "-std=gnu11", *c_inc_args(src_dir), f"-I{src_dir.parent}", f"-I{pg_inc}", *pg_cpp, *extra_flags, cpath, "-o", exe]
        if subprocess.run(cmd, capture_output=True, text=True, timeout=30).returncode != 0: return None
        run = subprocess.run([exe], capture_output=True, text=True, timeout=15)
        return run.stdout if run.returncode == 0 else None
    except (subprocess.TimeoutExpired, OSError): return None
    finally:
        for p in (cpath, exe):
            if os.path.exists(p): os.unlink(p)

def parse_probe(out):
    cv, cs = {}, {}
    for line in (out or "").splitlines():
        if len(p := line.split("\t")) != 5: continue
        if p[0] == "C": cv[(p[1], p[2])] = (p[3], float(p[4]) if p[3] == "f" else int(p[4]))
        elif p[0] == "S": cs.setdefault((p[1], p[2]), [int(p[3]), int(p[4]), {}])
        elif p[0] == "F" and (p[1], p[2]) in cs: cs[(p[1], p[2])][2][p[3]] = tuple(map(int, p[4].split(",")))
    return cv, {k: tuple(v) for k, v in cs.items()}

def probe_code(items, include_pg=True, context=()):
    ls = (['#include "postgres.h"'] if include_pg else []) + [C_PREAMBLE] + [f"#include {c}" for c in context]
    ls += [f'#include "{h}"' for h, _, _, _ in items] + ["int main(void){"]
    for hdr, ms, es, sts in items:
        ls.extend(f'#ifdef {s}\n_EMIT("{hdr}","{s}",({s}));\n#endif' for s in ms)
        ls.extend(f'_EMIT("{hdr}","{s}",({s}));' for s in es)
        for sn, is_td, is_u, flds in sts:
            ct = sn if is_td else (("union " if is_u else "struct ") + sn)
            ls.append(f'_es("{hdr}","{sn}",sizeof({ct}),_Alignof({ct}));')
            ls.extend(f'_eo("{hdr}","{sn}","{f}",offsetof({ct},{f}),{"0" if f in FLEXIBLE else f"sizeof((({ct} *) 0)->{f})"});' for f in flds)
    return "\n".join(ls + ["return 0;}"])

def probe_one_header(item, src_dir, pg_inc, pg_cpp, context=(), flags=()):
    hdr, ms, es, sts = item
    build = lambda it, inc_pg=True: compile_probe(probe_code([it], inc_pg, context), src_dir, pg_inc, pg_cpp, flags)
    for inc_pg in (True, False):
        if (o := build(item, inc_pg)) is not None: return parse_probe(o)
    if build((hdr, [], [], [])) is None: return {}, {}
    cv, cs = {}, {}
    def bisect_syms(syms, is_m):
        if not syms: return
        if (o := build((hdr, syms, [], []) if is_m else (hdr, [], syms, []))) is not None: cv.update(parse_probe(o)[0])
        elif len(syms) > 1: m = len(syms) // 2; bisect_syms(syms[:m], is_m); bisect_syms(syms[m:], is_m)
    bisect_syms(ms, True); bisect_syms(es, False)
    for st in sts:
        o = build((hdr, [], [], [st]))
        if o is None and st[3]: o = build((hdr, [], [], [(st[0], st[1], st[2], [])]))
        if o is not None: cs.update(parse_probe(o)[1])
    return cv, cs

def unprobed_part(item, c_vals, c_structs):
    hdr, ms, es, sts = item
    part = (hdr, [n for n in ms if (hdr, n) not in c_vals], [n for n in es if (hdr, n) not in c_vals],
            [st for st in sts if (hdr, st[0]) not in c_structs])
    return part if any(part[1:]) else None

def probe_header(item, batch_ok, known, users, src_dir, pg_inc, pg_cpp):
    c_vals, c_structs = known if batch_ok else probe_one_header(item, src_dir, pg_inc, pg_cpp)
    if part := unprobed_part(item, c_vals, c_structs):
        v, s = probe_in_context(part, users, src_dir, pg_inc, pg_cpp)
        c_vals, c_structs = {**c_vals, **v}, {**c_structs, **s}
    return c_vals, c_structs

def probe_in_context(item, users, src_dir, pg_inc, pg_cpp):
    """Whole-header probes over every include context and build flavour first, then symbol by symbol."""
    variants = [(c, f) for c in [(), *include_contexts(item[0], users)] for f in PROBE_FLAVOURS]
    c_vals, c_structs = {}, {}
    for context, flags in variants:
        if (o := compile_probe(probe_code([item], True, context), src_dir, pg_inc, pg_cpp, flags)) is None: continue
        v, s = parse_probe(o); c_vals.update(v); c_structs.update(s)
        if not (item := unprobed_part(item, c_vals, c_structs)): return c_vals, c_structs
    tried = set()
    for context, flags in variants:
        empty = probe_code([(item[0], [], [], [])], True, context)
        if flags in tried or compile_probe(empty, src_dir, pg_inc, pg_cpp, flags) is None: continue
        tried.add(flags)
        v, s = probe_one_header(item, src_dir, pg_inc, pg_cpp, context, flags)
        c_vals.update(v); c_structs.update(s)
        if not (item := unprobed_part(item, c_vals, c_structs)): break
    return c_vals, c_structs

def probe_pg(pg_syms, pg_inc, pg_cpp, src_dir):
    if not pg_syms: return {}
    def run_chunk(chunk):
        ls = [f'#include "{h}"' for h in PG_HEADERS] + [C_PREAMBLE, "int main(void){"]
        ls.extend(f'_EMIT("pg_server","{rn}",({cn}));' for rn, cn in chunk)
        if (o := compile_probe("\n".join(ls + ["return 0;}"]), src_dir, pg_inc, pg_cpp)) is not None: return parse_probe(o)[0]
        if len(chunk) <= 1: return {}
        m = len(chunk) // 2; res = run_chunk(chunk[:m]); res.update(run_chunk(chunk[m:])); return res
    return run_chunk(sorted(pg_syms.items()))

def probe_c_ground_truth(src_dir, header_items, pg_syms, header_bytes, use_cache=True):
    pg_inc = subprocess.check_output(["pg_config", "--includedir-server"], text=True).strip()
    pg_cpp = subprocess.check_output(["pg_config", "--cppflags"], text=True).strip().split()
    pg_ver = subprocess.check_output(["pg_config", "--version"], text=True).strip()
    cc_ver = subprocess.check_output(["cc", "--version"], text=True).splitlines()[0].strip()
    h = hashlib.sha256(f"{PROBE_VERSION}\0{cc_ver}\0{pg_ver}\0{pg_inc}\0".encode())
    for hdr, raw in sorted(header_bytes.items()): h.update(hdr.encode() + b"\0" + hashlib.sha256(raw).digest())
    users = scan_includes(src_dir)
    h.update(json.dumps([header_items, pg_syms, users], sort_keys=True).encode())
    base = Path(os.environ.get("XDG_CACHE_HOME") or (Path.home() / ".cache")) / CACHE_DIR_NAME
    try: base.mkdir(parents=True, exist_ok=True)
    except OSError: base = Path(tempfile.gettempdir()) / CACHE_DIR_NAME; base.mkdir(parents=True, exist_ok=True)
    cfile = base / f"{h.hexdigest()[:32]}.json"
    if use_cache and cfile.is_file():
        try:
            d = json.loads(cfile.read_text(encoding="utf-8"))
            return ({(a, b): tuple(v) for a, b, v in d["vals"]}, {(a, b): (sz, al, {f: tuple(v) for f, v in offs.items()}) for a, b, sz, al, offs in d["structs"]})
        except (OSError, ValueError, KeyError): pass
    batches, cur_b, cur_s = [], [], set()
    for item in header_items:
        syms = set(item[1]) | set(item[2]) | {s[0] for s in item[3]}
        if cur_b and (len(cur_b) >= 12 or (cur_s & syms)): batches.append(cur_b); cur_b, cur_s = [], set()
        cur_b.append(item); cur_s |= syms
    if cur_b: batches.append(cur_b)
    c_vals, c_structs = {}, {}
    with ThreadPoolExecutor(max_workers=min(max(os.cpu_count() or 4, 4), 24)) as ex:
        f_pg = ex.submit(probe_pg, pg_syms, pg_inc, pg_cpp, src_dir)
        futs = {ex.submit(compile_probe, probe_code(b, True), src_dir, pg_inc, pg_cpp): b for b in batches}
        headers = []
        for fut in as_completed(futs):
            out = fut.result()
            known = parse_probe(out)
            headers += [ex.submit(probe_header, it, out is not None, known, users, src_dir, pg_inc, pg_cpp) for it in futs[fut]]
        c_vals.update(f_pg.result())
        for fut in headers: v, s = fut.result(); c_vals.update(v); c_structs.update(s)
    if use_cache:
        try:
            tmp = cfile.with_suffix(f".{os.getpid()}.tmp")
            tmp.write_text(json.dumps({"vals": [[k[0], k[1], list(v)] for k, v in sorted(c_vals.items())],
                                       "structs": [[k[0], k[1], v[0], v[1], v[2]] for k, v in sorted(c_structs.items())]}), encoding="utf-8")
            os.replace(tmp, cfile)
        except OSError: pass
    return c_vals, c_structs

def scan_c_sigs(src_dir, c_struct_sizes, extra=()):
    c_typedefs, c_enums, c_structs_set, cleaned_files = {}, set(), set(), []
    sources = scan_c_source_files(src_dir)
    for rel, raw in [*sources, *extra]:
        raw = callback_prototypes(raw)
        clean = re.sub(r"(?m)^[ \t]*#[^\n]*", "", re.sub(r"\\\r?\n", " ", strip_c(raw)))
        for m in re.finditer(r"\btypedef\s+enum(?:\s+\w+)?\s*\{[^}]*\}\s*([A-Za-z_]\w*)\s*;", clean, re.S): c_enums.add(m.group(1))
        for m in re.finditer(r"\benum\s+([A-Za-z_]\w*)\s*\{", clean): c_enums.add(m.group(1))
        flat = strip_c_blocks(c_leaves(clean))
        for m in re.finditer(r"\btypedef\s+([^;{}]+?)(?:\s+|(?<=\*))([A-Za-z_]\w*)\s*;", flat):
            if "(" not in (rhs := re.sub(r"\s+", " ", m.group(1).strip())): c_typedefs[m.group(2)] = rhs
        for m in re.finditer(r"\btypedef\s+[^;{}]*\(\s*\*\s*([A-Za-z_]\w*)\s*\)\s*\([^;]*\)\s*;", flat): c_typedefs[m.group(1)] = "void *"
        for m in re.finditer(r"\btypedef\s+(struct|union)(?:\s+\w+)?\s*\{\}\s*([A-Za-z_]\w*)\s*;", flat): c_structs_set.add(m.group(2))
        cleaned_files.append((rel.endswith(".c"), rel, flat))

    c_struct_tag = lambda nm: f"struct:{nm}:{c_struct_sizes[nm]}" if nm in c_struct_sizes else f"struct:{nm}"

    def classify_c(raw_ty, is_param=False, depth=0):
        if depth > 8: return "unknown"
        t = re.sub(r"\s+", " ", re.sub(r"\b(?:const|volatile)\b", " ", C_SIG_KW.sub(" ", raw_ty))).strip()
        if not t: return "unknown"
        if t == "...": return "varargs"
        if t == "PG_FUNCTION_ARGS" or re.search(r"\(\s*\*", t) or (is_param and "[" in t) or "*" in t: return "ptr"
        if is_param:
            toks = t.split()
            if len(toks) >= 2 and t not in C_PRIM_ABI and not (len(toks) == 2 and toks[0] in ("struct", "union", "enum")):
                if toks[-1] not in ("int", "char", "short", "long", "signed", "unsigned", "double", "float", "void", "bool", "_Bool"):
                    t = " ".join(toks[:-1])
        if t in C_PRIM_ABI: return C_PRIM_ABI[t]
        if t.startswith("enum ") or t in c_enums: return "enum"
        if t.startswith(("struct ", "union ")): return c_struct_tag(t.split()[-1])
        if t in c_typedefs and c_typedefs[t] != t: return classify_c(c_typedefs[t], False, depth + 1)
        return c_struct_tag(t) if (t in c_structs_set or t in c_struct_sizes) else f"unknown:{t}"

    def parse_stmt(s, allow_def=False):
        s = re.sub(r"\s+", " ", s).strip()
        if not s or "(" not in s: return None
        is_def = s.endswith("{}")
        if is_def:
            if not allow_def: return None
            s = s[:-2].strip()
        s = re.sub(r"\s*(?:__attribute__\s*\(\((?:[^()]|\([^()]*\))*\)\)|pg_attribute_\w+(?:\s*\((?:[^()]|\([^()]*\))*\))?)\s*$", "", s).strip()
        if not s.endswith(")") or re.match(r"^(?:typedef|return|if|for|while|switch|else|do|case|goto)\b", s) or re.search(r"\bstatic\b", s): return None
        depth, end_p, start_p = 0, len(s) - 1, -1
        for idx in range(end_p, -1, -1):
            if s[idx] == ")": depth += 1
            elif s[idx] == "(":
                depth -= 1
                if depth == 0: start_p = idx; break
        if start_p <= 0 or not (m := re.match(r"^(.+?)\b([A-Za-z_]\w*)$", s[:start_p].strip())): return None
        ret_str, name = re.sub(r"\s+", " ", C_SIG_KW.sub(" ", m.group(1))).strip(), m.group(2)
        if not ret_str or (not is_def and "=" in ret_str) or name in ("if", "for", "while", "switch", "return", "sizeof", "StaticAssertDecl", "_Static_assert", "PG_FUNCTION_INFO_V1"): return None
        pstr = s[start_p + 1:end_p].strip()
        return name, classify_c(ret_str, False), ([] if pstr in ("", "void") else [classify_c(p, True) for p in split_top(pstr)])

    c_sigs = defaultdict(list)
    for is_c, rel, flat in cleaned_files:
        if not is_c:
            for stmt in flat.split(";"):
                if (r := parse_stmt(stmt, False)): c_sigs[r[0]].append((rel, r[1], r[2]))
        else:
            for piece in re.split(r"(?<=;)|(?<=\{\})", flat):
                piece = piece.strip()
                if piece.endswith(";") and re.match(r"^(?:extern|PGDLLIMPORT)\b", piece):
                    if (r := parse_stmt(piece[:-1], False)): c_sigs[r[0]].append((rel, r[1], r[2]))
                elif piece.endswith("{}"):
                    if (r := parse_stmt(piece, True)): c_sigs[r[0]].append((rel, r[1], r[2]))
    return c_sigs

def abi_types_compat(rt, ct):
    if rt == ct or rt.startswith("unknown:") or ct.startswith("unknown:"): return True
    if {rt, ct} <= {"c_char", "i8"} or {rt, ct} <= {"u64", "usize"} or {rt, ct} <= {"i64", "isize"}: return True
    if (ct == "enum" and rt in ("i32", "u32", "enum")) or (rt == "enum" and ct in ("i32", "u32", "enum")): return True
    if rt.startswith("struct:") and ct.startswith("struct:"):
        rp, cp = rt.split(":"), ct.split(":")
        return not (len(rp) >= 3 and len(cp) >= 3) or rp[2] == cp[2]
    return False

def check_signatures(src_dir, rs_sigs, rs_meta, c_structs, allow, used_allow):
    a_file, a_crate, a_glob, er_file, er_crate, er_glob, l_file, l_crate, l_glob = rs_meta
    c_st_sizes = {}
    for (_, sn), (sz, _, _) in c_structs.items(): c_st_sizes.setdefault(sn, sz)
    c_sigs = scan_c_sigs(src_dir, c_st_sizes)

    def classify_rs(tstr, cr, fl, depth=0):
        if depth > 8: return "unknown"
        t = re.sub(r"\s+", " ", tstr.strip())
        if not t or t == "()": return "void"
        if t == "...": return "varargs"
        if t.startswith(("*const ", "*mut ", "&", "extern ", "unsafe extern ", "fn(", "fn (")): return "ptr"
        if (gm := re.match(r"^(?:[A-Za-z_]\w*::)*([A-Za-z_]\w*)\s*<(.+)>$", t)):
            base, inner = gm.group(1), gm.group(2).strip()
            if base in ("NonNull", "AtomicPtr") or (base == "Option" and classify_rs(inner, cr, fl, depth + 1) == "ptr"): return "ptr"
            return f"unknown:{t}"
        sh = t.split("::")[-1]
        if sh in RS_PRIM_ABI: return RS_PRIM_ABI[sh]
        rty = er_file.get((fl, sh)) or er_crate[cr].get(sh) or (next(iter(er_glob[sh])) if len(er_glob.get(sh, ())) == 1 else None)
        if rty: return "enum" if rty == "C" else RS_PRIM_ABI.get(rty, "unknown")
        tgt = a_file.get((fl, sh)) or a_crate[cr].get(sh) or (next(iter(a_glob[sh])) if len(a_glob.get(sh, ())) == 1 else None)
        if tgt and tgt != t: return classify_rs(tgt, cr, fl, depth + 1)
        lay = l_file.get((fl, sh)) or l_crate[cr].get(sh) or (next(iter(l_glob[sh])) if len(l_glob.get(sh, ())) == 1 else None)
        return f"struct:{sh}:{lay[0]}" if lay is not None else f"unknown:{sh}"

    def parse_rs_params(pstr, cr, fl):
        out = []
        for pp in (split_top(pstr) if pstr.strip() else ()):
            pp = re.sub(r"#\[(?:[^\[\]]|\[[^\]]*\])*\]", "", pp).strip()
            if not pp: continue
            out.append("varargs" if pp == "..." else classify_rs(pp.split(":", 1)[1].strip() if ":" in pp else pp, cr, fl))
        return out

    def match_pair(rret, rparams, cret, cparams):
        if cparams and cparams[-1] == "varargs":
            fixed, rfix = cparams[:-1], rparams[:-1] if (rparams and rparams[-1] == "varargs") else rparams
            if len(rfix) < len(fixed): return ("sig_argc", f"{len(rparams)} ({', '.join(rparams)})", f">={len(fixed)} varargs")
            c_iter = fixed
        elif len(rparams) != len(cparams):
            return ("sig_argc", f"{len(rparams)} ({', '.join(rparams)})", f"{len(cparams)} ({', '.join(cparams)})")
        else: c_iter = cparams
        if not abi_types_compat(rret, cret): return ("sig_ret", rret, cret)
        return next((("sig_arg", f"arg{i}: {rp}", f"arg{i}: {cp}") for i, (rp, cp) in enumerate(zip(rparams, c_iter)) if not abi_types_compat(rp, cp)), None)

    rs_exports, parsed = defaultdict(list), []
    for kind, fl, cr, ln, sym, pstr, rstr in rs_sigs:
        rret, rparams = classify_rs(rstr, cr, fl), parse_rs_params(pstr, cr, fl)
        parsed.append((kind, fl, cr, ln, sym, rret, rparams))
        if kind == "export": rs_exports[sym].append((fl, rret, rparams))

    sig_findings, n_checked = [], 0
    for kind, fl, _, ln, sym, rret, rparams in parsed:
        targets = c_sigs.get(sym) or (rs_exports.get(sym) if kind == "import" else None)
        if not targets: continue
        n_checked += 1
        ok, best = False, None
        for hdr, cret, cparams in targets:
            if (err := match_pair(rret, rparams, cret, cparams)) is None: ok = True; break
            best = (*err, hdr)
        if not ok and best:
            ek, rv, cv, hdr = best
            if (ek, fl, sym) in allow: used_allow.add((ek, fl, sym)); continue
            sig_findings.append({"kind": ek, "file": fl, "line": ln, "symbol": f"{sym} ({kind})", "rust": rv, "c": cv, "header": hdr})
    return sig_findings, n_checked

def load_allowlist(path):
    if not (path and path.is_file()): return set()
    return {(p[0], p[1], p[2]) for raw in path.read_text(encoding="utf-8").splitlines()
            if (s := raw.strip()) and not s.startswith("#") and len(p := s.split("\t")) >= 3}

def values_match(rs_val, rs_ty, c_kind, c_val):
    if c_kind == "f" or rs_ty in FLOAT_TYPES:
        a, b = float(rs_val), float(c_val)
        return (math.isnan(a) and math.isnan(b)) or math.isclose(a, b, rel_tol=1e-6 if rs_ty in ("f32", "c_float") else 1e-12, abs_tol=1e-12)
    return int(rs_val) == int(c_val)

def pick_hdrs(cands, refs):
    if len(cands) == 1: return cands
    for ref in refs:
        for h in cands:
            if h == ref or h.endswith("/" + ref): return [h]
    return cands

def same_field(rust, c):
    """Offset and size agree; a flexible array has no size in C."""
    return rust[0] == c[0] and (rust[1] == c[1] or not c[1])

def run_check(root, allow_path=None, use_cache=True, check_sigs=False):
    src_dir, rust_dir, allow = root / "src", root / "rust", load_allowlist(allow_path)
    c_macros, c_enums, c_st_idx, hdr_bytes = scan_c_headers(src_dir)
    rs_consts, rs_aliases, rs_structs, rs_enums, rs_asserts, rs_sigs = scan_rust_workspace(rust_dir)
    cvals, slays, mk_const, mk_lay, rs_meta = resolve_all_rust(rs_consts, rs_aliases, rs_structs, rs_enums)
    need_m, need_e, need_s, pg_syms = defaultdict(set), defaultdict(set), defaultdict(dict), {}
    for i, (_, _, _, ow, nm, _, _, _) in enumerate(rs_consts):
        if i not in cvals or ow is not None: continue
        for h in c_macros.get(nm, ()): need_m[h].add(nm)
        for h in c_enums.get(nm, ()): need_e[h].add(nm)
        if nm not in c_macros and nm not in c_enums:
            if nm in PG_ALIASES: pg_syms[nm] = PG_ALIASES[nm]
            elif PG_DIRECT_RE.match(nm): pg_syms[nm] = nm

    matched = []
    for i, st in enumerate(rs_structs):
        if st["is_submember"]: continue
        cn = st["c_name"]
        if not cn and st["crate"] in ("sift-ffi", "sift-pg-runtime", "sift-pg-agg-exec", "sift-pg-agg-plan", "sift-pg-agg-abi", "sift-pg-sys", "sift-pg-base", "sift-pg-core", "sift-pg-bm25", "sift-pg-col", "sift-pg-table", "sift-pg-f1", "sift-pg-f2-storage", "sift-pg-f2-scope", "sift-pg-f2-agg", "sift-pg-f2-storage-maint", "sift-pg-f2-scope-maint", "sift-pg-agg-plan-cold", "sift-abi"):
            own = st["name"].removeprefix("C") if st["name"].startswith("CSift") else st["name"]
            cn = next((n for n in (own, PREFIX_RE.sub("", own), own.removesuffix("C")) if n.startswith("Sift") and n in c_st_idx), None)
        if not cn or cn not in c_st_idx: continue
        defs = c_st_idx[cn]
        if st["kind"] == "union" and all(not d[2] for d in defs): continue
        chosen_h = pick_hdrs([d[0] for d in defs], ([st["c_hdr"]] if st["c_hdr"] else []) + st["hdr_refs"])
        cdefs = [d for d in defs if d[0] in chosen_h]
        is_pre = st["is_prefix"] or (any(st["name"].endswith(x) for x in PREFIX_SUFFIXES) and not any(cn.endswith(x) for x in PREFIX_SUFFIXES))
        matched.append((i, st, cn, cdefs, is_pre))
        rs_fnames = {f[0] for f in st["fields"]}
        for hdr, is_td, is_u, cflds in cdefs:
            common = rs_fnames & set(cflds)
            if cn not in need_s[hdr]: need_s[hdr][cn] = [is_td, is_u, set(common)]
            else: need_s[hdr][cn][2].update(common)

    by_name = defaultdict(list)
    for item in matched: by_name[item[1]["name"]].append(item)
    for kind, _, _, _, stn, fld, _ in rs_asserts:
        if kind == "offset_of" and stn in by_name:
            for _, _, cn, cdefs, _ in by_name[stn]:
                for hdr, _, _, cflds in cdefs:
                    if fld in cflds: need_s[hdr][cn][2].add(fld)

    all_hdrs = sorted(set(need_m) | set(need_e) | set(need_s))
    hdr_items = [(h, sorted(need_m.get(h, ())), sorted(need_e.get(h, ())),
                  [(sn, info[0], info[1], sorted(info[2])) for sn, info in sorted(need_s.get(h, {}).items())])
                 for h in all_hdrs]
    c_vals, c_structs = probe_c_ground_truth(src_dir, hdr_items, pg_syms, hdr_bytes, use_cache=use_cache)
    findings, used_allow, n_consts, n_structs, n_fields = [], set(), 0, 0, 0

    def rec(kind, fl, line, sym, rv, cv, hdr):
        if (kind, fl, sym) in allow: used_allow.add((kind, fl, sym)); return
        findings.append({"kind": kind, "file": fl, "line": line, "symbol": sym, "rust": str(rv), "c": str(cv), "header": hdr})

    for i, (fl, _, line, ow, nm, ty, _, refs) in enumerate(rs_consts):
        if i not in cvals or ow is not None: continue
        rv, cands = cvals[i], []
        if nm in c_macros or nm in c_enums:
            hs = pick_hdrs(sorted(set(c_macros.get(nm, ())) | set(c_enums.get(nm, ()))), refs)
            cands = [(h, c_vals[(h, nm)]) for h in hs if (h, nm) in c_vals]
        elif ("pg_server", nm) in c_vals: cands = [("pg_server", c_vals[("pg_server", nm)])]
        if not cands:
            if nm in PG_ALIASES and nm in pg_syms: rec("unprobed", fl, line, nm, rv, "no value", "pg_server")
            elif nm in c_macros or nm in c_enums: rec("unprobed", fl, line, nm, rv, "no value", ",".join(f"src/{h}" for h in hs))
            continue
        n_consts += 1
        if any(values_match(rv, ty, ck, cv) for _, (ck, cv) in cands): continue
        hl = cands[0][0] if len(cands) == 1 else ",".join(h for h, _ in cands)
        cl = cands[0][1][1] if len(cands) == 1 else "/".join(str(v) for _, (_, v) in cands)
        rec("const", fl, line, nm, rv, cl, f"src/{hl}" if hl != "pg_server" else "pg_server")

    for i, st, cn, cdefs, is_pre in matched:
        if i not in slays: continue
        rs_sz, rs_al, rs_offs = slays[i]
        ccands = [(d[0], c_structs[(d[0], cn)]) for d in cdefs if (d[0], cn) in c_structs]
        if not ccands:
            rec("unprobed", st["file"], st["line"], st["name"], f"struct {cn}", "no value", ",".join(f"src/{d[0]}" for d in cdefs))
            continue
        n_structs += 1
        if any((is_pre or (rs_sz == csz and rs_al == cal)) and all(same_field(rs_offs[f], co) for f, co in cofs.items() if f in rs_offs)
               for _, (csz, cal, cofs) in ccands): n_fields += len(ccands[0][1][2]); continue
        hdr, (csz, cal, cofs) = ccands[0]
        if not is_pre:
            if rs_sz != csz: rec("struct_size", st["file"], st["line"], f"{st['name']} (C: {cn})", rs_sz, csz, f"src/{hdr}")
            if rs_al != cal: rec("struct_align", st["file"], st["line"], f"{st['name']} (C: {cn})", rs_al, cal, f"src/{hdr}")
        for fld, coff in sorted(cofs.items()):
            if fld in rs_offs:
                n_fields += 1
                if not same_field(rs_offs[fld], coff):
                    at = int(rs_offs[fld][0] == coff[0])
                    rec(("struct_offset", "field_size")[at], st["file"], st["line"], f"{st['name']}.{fld} (C: {cn}.{fld})", rs_offs[fld][at], coff[at], f"src/{hdr}")

    for kind, fl, cr, line, stn, fld, expr in rs_asserts:
        if stn not in by_name: continue
        ms = [m for m in by_name[stn] if m[1]["crate"] == cr] or by_name[stn]
        if len(ms) != 1: continue
        _, _, cn, cdefs, is_pre = ms[0]
        ccands = [(d[0], c_structs[(d[0], cn)]) for d in cdefs if (d[0], cn) in c_structs]
        if not ccands or (val := eval_rust_expr(expr, "usize", mk_const(cr, fl), mk_lay(cr, fl))) is None: continue
        hdr, (csz, cal, cofs) = ccands[0]
        if not is_pre and kind == "size_of" and val != csz: rec("assert_size", fl, line, f"{stn} (C: {cn})", val, csz, f"src/{hdr}")
        elif not is_pre and kind == "align_of" and val != cal: rec("assert_align", fl, line, f"{stn} (C: {cn})", val, cal, f"src/{hdr}")
        elif kind == "offset_of" and fld in cofs and val != cofs[fld][0]: rec("assert_offset", fl, line, f"{stn}.{fld} (C: {cn}.{fld})", val, cofs[fld][0], f"src/{hdr}")

    sig_findings, n_sigs = check_signatures(src_dir, rs_sigs, rs_meta, c_structs, allow, used_allow)
    if check_sigs: findings.extend(sig_findings)
    tramp_findings, n_tramps = check_trampolines(root, sys.modules[__name__])
    findings.extend(tramp_findings)
    findings.extend(check_layout(rust_dir))
    stale = sorted(k for k in (allow - used_allow) if check_sigs or not k[0].startswith("sig_"))
    return findings, stale, {"consts": n_consts, "structs": n_structs, "fields": n_fields, "headers": len(all_hdrs), "sigs": n_sigs, "sig_mismatches": len(sig_findings), "tramps": n_tramps}

def main():
    ap = argparse.ArgumentParser(description="Verify C<->Rust ABI constants, structs, and extern C signatures.")
    for fl, hlp in (("--selftest", "run self-test suite"), ("--no-cache", "ignore disk cache"),
                    ("--sigs", "enforce extern C signature checks"), ("--report", "Markdown table"), ("--json", "JSON output")):
        ap.add_argument(fl, action="store_true", help=hlp)
    ap.add_argument("--root", default=None, help="repository root")
    args = ap.parse_args()
    if args.selftest: return run_selftest(run_check, _scratch_dir())
    t0, root = time.monotonic(), Path(args.root).resolve() if args.root else Path(__file__).resolve().parents[2]
    findings, stale_allow, stats = run_check(root, allow_path=root / ALLOW_FILE, use_cache=not args.no_cache, check_sigs=args.sigs)
    elapsed = time.monotonic() - t0
    if args.json: print(json.dumps({"findings": findings, "stale_allow": stale_allow, "stats": stats, "elapsed": round(elapsed, 3)}, indent=2))
    elif args.report:
        print("| Kind | File:Line | Symbol | Rust | C | C Source |\n| --- | --- | --- | --- | --- | --- |")
        for x in findings: print(f"| {x['kind']} | `{x['file']}:{x['line']}` | `{x['symbol']}` | `{x['rust']}` | `{x['c']}` | `{x['header']}` |")
        print(f"\nrust-abi: {len(findings)} mismatch(es), {len(stale_allow)} stale allowlist ({stats['consts']} consts, {stats['structs']} structs, {stats['fields']} fields, {stats['sigs']} sigs [{stats['sig_mismatches']} drift], {stats['tramps']} trampoline calls, {stats['headers']} headers, {elapsed:.2f}s)")
    else:
        for x in findings: print(f"{x['file']}:{x['line']}: [{x['kind']}] {x['symbol']}: rust={x['rust']} != c={x['c']} ({x['header']})")
        for k, fl, sym in stale_allow: print(f"{ALLOW_FILE}: stale allowlist entry: {k}\t{fl}\t{sym}")
        sig_note = f"{stats['sigs']} sigs" if args.sigs else f"{stats['sigs']} sigs ({stats['sig_mismatches']} drift; pass --sigs)"
        print(f"rust-abi: {len(findings)} mismatch(es), {len(stale_allow)} stale allowlist ({stats['consts']} consts, {stats['structs']} structs, {stats['fields']} fields, {sig_note}, {stats['tramps']} trampoline calls, {stats['headers']} headers, {elapsed:.2f}s)")
    return 1 if (findings or stale_allow) else 0

if __name__ == "__main__":
    sys.exit(main())
