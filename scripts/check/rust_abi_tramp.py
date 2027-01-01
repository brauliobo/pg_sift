"""Trampoline signature checks of rust-abi.py.

Rust calls C functions through `tfn(sig, fn, &[args])` / `try_fn` / `tf!`, and C casts `fn` to the type of `case sig:` in a
`*_try_fn*` switch of postgres/*.c; no compiler sees the two sides together. Every call must name a literal signature whose
parameter count, classes, widths and return match the target, and pass that many arguments, a float never by an integer cast.

Targets: a named function (src, a Rust `extern "C" fn`, a PostgreSQL header), `fd_get(_, FD_*)` (the ap_fds[] struct field),
a local bound to one of those, or a line of rust-abi.targets for a pointer only C knows.
"""

import bisect, re, subprocess
from collections import defaultdict
from pathlib import Path

from lint_file_cache import map_files

_HERE = Path(__file__).resolve().parent
TOOL_FILES = (_HERE / "rust_abi_tramp.py", _HERE / "rust-abi.py")
RS_STRIP_RE = re.compile(r'r(#*)"(?s:.*?)"\1|"(?:\\.|[^"\\])*"|//[^\n]*|/\*(?:[^*]|\*(?!/))*\*/')
RS_PRIM_ABI_TRAMP = {
    "()": "void", "c_void": "void", "!": "void", "bool": "bool", "c_char": "c_char",
    "i8": "i8", "c_schar": "i8", "u8": "u8", "c_uchar": "u8", "i16": "i16", "c_short": "i16",
    "u16": "u16", "c_ushort": "u16", "i32": "i32", "c_int": "i32", "u32": "u32", "c_uint": "u32",
    "i64": "i64", "c_long": "i64", "c_longlong": "i64", "u64": "u64", "c_ulong": "u64", "c_ulonglong": "u64",
    "isize": "isize", "usize": "usize", "f32": "f32", "c_float": "f32", "f64": "f64", "c_double": "f64",
    "SiftStatus": "SiftStatus", "FullTransactionId": "u64", "CFullTransactionId": "u64",
}

TARGETS_FILE = "scripts/check/rust-abi.targets"
ABI_CLASS = {
    **dict.fromkeys(("i32", "u32", "enum", "SiftStatus"), "int32"), **dict.fromkeys(("i64", "u64", "isize", "usize", "ptr"), "int64"),
    **dict.fromkeys(("i16", "u16"), "int16"), **dict.fromkeys(("i8", "u8", "c_char"), "int8"),
    "bool": "bool", "f32": "float", "f64": "double", "void": "void",
}
RS_POINTER = ("*const ", "*mut ", "&", "extern ", "unsafe extern ", "fn(", "Option<", "NonNull<")
FN_PTR = r"\(\s*\*\s*{}\s*\)\s*\("
CALL_RE = re.compile(r"(?<![\w.])(tfn|try_fn|tf!|sift_ap_try_fn)\s*\(")
CAST_HEAD_RE = re.compile(r"\(([A-Za-z0-9_ \*]+?)\s*\(\*\)\s*\(")
ARG_RE = re.compile(r"\bAP_P\((\d+)\)|\ba\[(\d+)\]")

def _run_pg_cpp(meta, code_bytes):
    pg_inc, cpp_str = meta.split("\0", 1)
    cpp = cpp_str.split("\x1f") if cpp_str else []
    out = subprocess.run(["cc", "-E", "-P", "-w", f"-I{pg_inc}", *cpp, "-x", "c", "-"], input=code_bytes.decode("utf-8"), capture_output=True, text=True, check=True).stdout
    return re.sub(r"__attribute__\s*\(\((?:[^()]|\((?:[^()]|\([^()]*\))*\))*\)\)", "", out.replace("[[nodiscard]]", ""))


def pg_declarations(src_dir, use_cache=True):
    """The PostgreSQL headers the sources include, preprocessed into one text."""
    pg_inc = subprocess.check_output(["pg_config", "--includedir-server"], text=True).strip()
    cpp = subprocess.check_output(["pg_config", "--cppflags"], text=True).split()
    names = {m for p in src_dir.rglob("*.[ch]") for m in re.findall(r'^#[ \t]*include[ \t]+["<]([\w/]+\.h)[">]', p.read_text(errors="ignore"), re.M)}
    headers = ["postgres.h"] + sorted(n for n in names - {"postgres.h"} if "/" in n or n in ("fmgr.h", "miscadmin.h", "pgstat.h", "varatt.h", "funcapi.h"))
    code = "".join(f'#include "{h}"\n' for h in headers if Path(pg_inc, h).is_file())
    meta = pg_inc + "\0" + "\x1f".join(cpp)
    return map_files("rust-abi-pgdecls", TOOL_FILES, [(meta, code.encode("utf-8"))], _run_pg_cpp, use_cache=use_cache, pool_min=100)[0]

def scan_cases(src_dir, h):
    """sig -> (file, line, ret, params, arity, float slots); ret/params are None for a case that never calls `fn`."""
    cases, dups = {}, []
    for path in sorted((src_dir.parent / "postgres").rglob("*.c")):
        text = h.strip_c(path.read_text(errors="ignore"))
        for fm in re.finditer(r"^(\w*try_fn\w*)\(uint32 sig, void \*fn, const uint64 \*a[^)]*\)\s*\{", text, re.M):
            body = text[fm.end() - 1:h.find_balanced(text, fm.end() - 1)]
            marks = list(re.finditer(r"\b(?:case (\d+)|default):", body))
            for m, nxt in zip(marks, marks[1:] + [None]):
                if m.group(1) is None: continue
                seg = body[m.end():nxt.start() if nxt else len(body)]
                sig, ret, params = int(m.group(1)), None, None
                if (cm := CAST_HEAD_RE.search(seg)):
                    close = h.find_balanced(seg, cm.end() - 1, "(", ")")
                    if re.match(r"\s*\)\s*fn\b", seg[close + 1:]): ret, params = cm.group(1), seg[cm.end():close]
                slots = [int(a or b) for a, b in ARG_RE.findall(seg)]
                floats = {int(i) for i in re.findall(r"ap_u64_f64\(a\[(\d+)\]\)", seg)}
                line = text[:fm.end() - 1 + m.start()].count("\n") + 1
                rel = str(path.relative_to(src_dir.parent))
                if sig in cases: dups.append((rel, line, sig))
                cases[sig] = (rel, line, ret, params, max(slots, default=-1) + 1, floats)
    return cases, dups

def field_table(src_dir, h):
    """FD_* index -> (struct, field) from the ap_fds[] initializer, taking the first branch of each #if."""
    for path in sorted((src_dir.parent / "postgres").rglob("*.c")):
        text = h.strip_c(path.read_text(errors="ignore"))
        if not (m := re.search(r"\bap_fds\[\]\s*=\s*\{", text)): continue
        body = text[m.end():h.find_balanced(text, m.end() - 1)]
        body = re.sub(r'(?m)^#include "([^"]+\.inc)"$', lambda m: h.strip_c((src_dir / m[1]).read_text()), body)
        body = re.sub(r"(?ms)^#else.*?^#endif[^\n]*$", "", body)
        body = re.sub(r"(?m)^#[^\n]*$", "", body)
        return [tuple(p.strip() for p in (e[e.index("(") + 1:-1].split(",", 1))) if "(" in e else None for e in h.split_top(body)]
    return []

def function_types(src_dir, h, extra):
    """Function pointer typedefs, struct fields and parameters: name, `Struct.field` or `function.param` -> (ret, params)."""
    texts = [h.strip_c(p.read_text(errors="ignore")) for p in sorted(src_dir.rglob("*.[ch]"))] + [extra]
    types = {}

    def pointer(decl, name=r"(\w+)"):
        if "{" in decl or not (m := re.search(FN_PTR.format(name), decl)): return None
        close = h.find_balanced(decl, m.end() - 1, "(", ")")
        return m.group(1), (decl[:m.start()].strip(), decl[m.end():close])

    for text in texts:
        for m in re.finditer(r"^[ \t]*typedef\s+([^;{}]+);", text, re.M):
            if (p := pointer(m.group(1))): types.setdefault(p[0], p[1])
            elif (p := re.match(r"(.+?)\s+(\w+)\s*\(([^;]*)\)\s*$", m.group(1), re.S)): types.setdefault(p[2], (p[1], p[3]))
    for text in texts:
        for sm in h.C_STRUCT_RE.finditer(text):
            if (close := h.find_balanced(text, sm.end() - 1)) < 0: continue
            tail = h.C_TAIL_RE.match(text[close + 1:close + 200])
            names = {n for n in (sm.group(3), tail.group(1) if sm.group(1) and tail else None) if n}
            for decl in h.split_top(re.sub(r"(?m)^[ \t]*#[^\n]*", "", text[sm.end():close]), ";"):
                if (p := pointer(decl)): found = p
                elif (p := re.match(r"(?:const\s+)?(\w+)\s+(\w+)$", decl.strip())) and p[1] in types: found = (p[2], types[p[1]])
                else: continue
                for n in names: types.setdefault(f"{n}.{found[0]}", found[1])
    for text in texts:
        for m in re.finditer(r"\b(sift_\w+)\s*\(", text):
            for decl in h.split_top(text[m.end():h.find_balanced(text, m.end() - 1, "(", ")")]):
                if (p := pointer(decl)): types.setdefault(f"{m[1]}.{p[0]}", p[1])
                elif (p := re.match(r"(?:const\s+)?(\w+)\s+(\w+)$", decl.strip())) and p[1] in types: types.setdefault(f"{m[1]}.{p[2]}", types[p[1]])
    return types

def rust_functions(texts):
    """name -> signatures of the Rust `extern "C" fn` definitions, pointers and primitives only."""
    out = defaultdict(list)
    for text, h in texts:
        for m in re.finditer(r'extern\s+"C(?:-unwind)?"\s+fn\s+(\w+)\s*\(', text):
            close = h.find_balanced(text, m.end() - 1, "(", ")")
            ret = re.match(r"\s*->\s*([^{;]+)", text[close + 1:])

            def classify(t, h=h):
                t = t.strip()
                if t.startswith(RS_POINTER): return "ptr"
                return h.RS_PRIM_ABI.get(t.split("::")[-1], f"unknown:{t}")

            params = [classify(p.split(":", 1)[1]) for p in h.split_top(text[m.end():close]) if ":" in p]
            out[m.group(1)].append((classify(ret.group(1) if ret else "()"), params))
    return out

def load_targets(path):
    if not path.is_file(): return {}
    rows = (line.split("\t") for line in path.read_text().splitlines() if line.strip() and not line.startswith("#"))
    return {(r[0], r[1], r[2]): r[3].split(",") for r in rows}

def _find_balanced_tramp(text, open_idx, op="{", cl="}"):
    depth, i, n = 0, open_idx, len(text)
    while i < n:
        c = text[i]
        if c == op:
            depth += 1
        elif c == cl:
            depth -= 1
            if depth == 0:
                return i
        elif c == '"':
            i += 1
            while i < n and text[i] != '"':
                i += 2 if text[i] == "\\" else 1
        i += 1
    return -1


def _split_top_tramp(s, sep=","):
    parts, cur, dp, db, da = [], [], 0, 0, 0
    for i, ch in enumerate(s):
        if ch in "([":
            dp += ch == "("; db += ch == "["
        elif ch in ")]":
            dp -= ch == ")"; db -= ch == "]"
        elif ch == "<":
            da += 1
        elif ch == ">" and not (i > 0 and s[i - 1] == "-"):
            da = max(0, da - 1)
        elif ch == sep and dp == db == da == 0:
            parts.append("".join(cur).strip()); cur = []; continue
        cur.append(ch)
    if "".join(cur).strip():
        parts.append("".join(cur).strip())
    return parts


def _scan_tramp_rs_file(rel, raw_bytes):
    raw = raw_bytes.decode("utf-8", errors="ignore")
    text = RS_STRIP_RE.sub(lambda m: "\n" * m.group(0).count("\n") if m.group(0)[0] == "/" else m.group(0), raw)
    rust_fns = []
    if 'extern "C' in text:
        def classify(t):
            t = t.strip()
            if t.startswith(RS_POINTER):
                return "ptr"
            return RS_PRIM_ABI_TRAMP.get(t.split("::")[-1], f"unknown:{t}")
        for m in re.finditer(r'extern\s+"C(?:-unwind)?"\s+fn\s+(\w+)\s*\(', text):
            close = _find_balanced_tramp(text, m.end() - 1, "(", ")")
            ret = re.match(r"\s*->\s*([^{;]+)", text[close + 1:])
            params = [classify(p.split(":", 1)[1]) for p in _split_top_tramp(text[m.end():close]) if ":" in p]
            rust_fns.append((m.group(1), classify(ret.group(1) if ret else "()"), params))
    field_ids = [(m[1], int(m[2])) for m in re.finditer(r"\bconst (FD_\w+): u16 = (\d+);", text)] if "FD_" in text else []
    renamed, calls = [], []
    if "tfn" in text or "try_fn" in text or "tf!" in text:
        nls = [i for i, ch in enumerate(text) if ch == "\n"]
        for m in re.finditer(r"\b(?:tfn|try_fn) as \w+", text):
            renamed.append((bisect.bisect_right(nls, m.start()) + 1, m[0]))
        fns = [m.start() for m in re.finditer(r"\bfn\s+\w+|\bmacro_rules!\s*\w+", text)]
        for m in CALL_RE.finditer(text):
            if re.search(r"\bfn\s+$", text[max(0, m.start() - 8):m.start()]):
                continue
            pos = m.start()
            parts = split_args(text[m.end():_find_balanced_tramp(text, m.end() - 1, "(", ")")])
            args = parts[2:] if m[1] == "tf!" else None
            start = fns[bisect.bisect_right(fns, pos) - 1] if fns and fns[0] < pos else 0
            scope = text[start:pos]
            forwards = (parts[0] == "sig" and re.match(r"fn (?:tfn|try_fn)\b", scope)) or (parts[0] == "$sig" and scope.startswith("macro_rules! tf"))
            if forwards:
                continue
            calls.append((bisect.bisect_right(nls, pos) + 1, scope, parts, args))
    return rel, rust_fns, field_ids, renamed, calls


class Resolver:
    def __init__(self, root, h, rust_fns, field_ids, use_cache=True):
        self.h, self.src = h, root / "src"
        self.cases, self.dups = scan_cases(self.src, h)
        pg = pg_declarations(self.src, use_cache=use_cache)
        self.fields, self.types = field_table(self.src, h), function_types(self.src, h, pg)
        decls = [f"{ret} __tramp_{sig}({params});" for sig, (_, _, ret, params, _, _) in self.cases.items() if ret is not None]
        self.aliases = {name: f"__type_{i}" for i, name in enumerate(self.types)}
        decls += [f"{ret} {self.aliases[name]}({params});" for name, (ret, params) in self.types.items()]
        self.sigs = h.scan_c_sigs(self.src, {}, [("pg.c", pg), ("tramp.h", "\n".join(decls))], use_cache=use_cache)
        self.rust = rust_fns
        self.targets, self.used_targets = load_targets(root / TARGETS_FILE), set()
        self.field_ids = field_ids

    def signatures(self, alias):
        return [(ret, params) for _, ret, params in self.sigs.get(alias, ())]

    def named(self, name):
        if (found := self.sigs.get(name)): return [(ret, params) for _, ret, params in found]
        return self.rust.get(name, [])

    def field(self, fd):
        struct, field = self.fields[self.field_ids[fd]]
        return f"{struct}.{field}", self.signatures(self.aliases.get(f"{struct}.{field}"))

    def declared(self, name):
        """A line of rust-abi.targets: a function, a function pointer typedef or a `Struct.field`."""
        if name == "null": return None
        return self.signatures(self.aliases[name]) if name in self.aliases else self.named(name)

    def targets_of(self, rel, sig, expr, scope, seen=()):
        """[(label, candidate signatures)] for each function `expr` may hold; None stands for a null pointer."""
        key = re.sub(r"\s+", " ", expr).strip()
        if (rel, sig, key) in self.targets:
            self.used_targets.add((rel, sig, key))
            return [(t, self.declared(t)) for t in self.targets[(rel, sig, key)]]
        e = re.sub(r"\s*\bas \*(?:const|mut) (?:\(\)|c_void|_)|\.cast(?:_mut|_const)?\(\)", "", key).strip()
        if (m := re.fullmatch(r"(?:\w+::)*null(?:_mut)?\(\)", e)): return [("null", None)]
        if (m := re.fullmatch(r"u2p\(\s*(.*?),?\s*\)", e, re.S)): return self.targets_of(rel, sig, m[1], scope, seen)
        if (m := re.fullmatch(r"unsafe \{(.*)\}", e)): return self.targets_of(rel, sig, m[1].strip(), scope, seen)
        if (m := re.fullmatch(r"if .*?\{(.*)\} else \{(.*)\}", e)):
            branches = [b.strip() for b in m.groups() if b.strip() not in ("0", "ptr::null_mut()")]
            return [t for b in branches for t in self.targets_of(rel, sig, b, scope, seen)]
        if e.startswith("fd_get(") and (ids := re.findall(r"\b(FD_\w+)", e)): return [self.field(ids[-1])]
        if not (m := re.fullmatch(r"(?:\w+::)*(\w+)", e)): return [(key, [])]
        for names, ids in re.findall(r"\blet \[([^\]]*)\]\s*=\s*fd_batch\([^;]*?\[([^\]]*)\]", scope):
            if m[1] in (bound := [n.strip() for n in names.split(",")]):
                return [self.field(re.findall(r"\bFD_\w+", ids)[bound.index(m[1])])]
        lets = re.findall(rf"\blet (?:mut )?{m[1]}(?:\s*:[^=;]+)?\s*=\s*([^;]+);", scope)
        if lets and m[1] not in seen: return self.targets_of(rel, sig, lets[-1], scope, (*seen, m[1]))
        return [(m[1], self.named(m[1]))]

def mismatch(tramp, target):
    (tret, tparams), (ret, params) = tramp, target
    if len(tparams) != len(params): return f"arity {len(tparams)} != {len(params)}"
    same = lambda a, b: ABI_CLASS.get(a, a) == ABI_CLASS.get(b, b)
    bad = [f"arg{i} {a} != {b}" for i, (a, b) in enumerate(zip(tparams, params)) if not same(a, b)]
    if not same(tret, ret): bad.append(f"ret {tret} != {ret}")
    return "; ".join(bad)

def call_sites(h, text):
    for m in CALL_RE.finditer(text):
        if re.search(r"\bfn\s+$", text[max(0, m.start() - 8):m.start()]): continue
        parts = split_args(text[m.end():h.find_balanced(text, m.end() - 1, "(", ")")])
        yield m.start(), parts, parts[2:] if m[1] == "tf!" else None

def split_args(text):
    """Top-level commas of an expression list, where `<` compares rather than opening a generic."""
    parts, depth, last = [], 0, 0
    for i, c in enumerate(text):
        if c in "([{": depth += 1
        elif c in ")]}": depth -= 1
        elif c == "," and not depth: parts.append(text[last:i]); last = i + 1
    return [p.strip() for p in [*parts, text[last:]] if p.strip()]

def array_items(expr, scope):
    """The elements of `&[..]`, directly or through a local `let name = [..];`."""
    if expr.startswith("&["): return split_args(expr[2:-1])
    lets = re.findall(rf"\blet (?:mut )?{expr.lstrip('&')}(?:\s*:[^=]+)?\s*=\s*\[([^;]*)\];", scope) if re.fullmatch(r"&\w+", expr) else []
    return split_args(lets[-1]) if lets else None

def check_call(res, rel, scope, parts, args):
    """(symbol, expected, found) of each problem of one call."""
    sig, expr = parts[0], parts[1]
    if not sig.isdigit() or int(sig) not in res.cases: return [(expr, "a literal signature of a `case` in *_try_fn*", sig)]
    _, _, cret, _, arity, floats = res.cases[int(sig)]
    out, args = [], args if args is not None else array_items(parts[2], scope)
    if args is None: out.append((f"sig {sig}", "an inline `&[..]` argument list", parts[2] if len(parts) > 2 else "none"))
    elif len(args) != arity: out.append((f"sig {sig} {expr}", f"{arity} arguments", f"{len(args)}"))
    else:
        out += [(f"sig {sig} {expr}", f"arg{i} a float as to_bits()", args[i]) for i in sorted(floats) if re.search(r"\bas [ui](?:32|64|size)$", args[i])]
    for label, sigs in res.targets_of(rel, sig, expr, scope):
        if sigs is None:
            if cret is not None and int(sig) != 244: out.append((f"sig {sig}", "a function pointer", "null"))
        elif cret is None: out.append((f"sig {sig} {label}", "a null pointer: the case never calls it", label))
        elif not sigs: out.append((f"sig {sig} {label}", f"a known signature (or a line in {TARGETS_FILE})", "unresolved"))
        else:
            tramp = res.signatures(f"__tramp_{sig}")[0]
            errs = [mismatch(tramp, t) for t in sigs]
            if all(errs): out.append((f"sig {sig} {label}", errs[0], f"{sigs[0][0]} ({', '.join(sigs[0][1])})"))
    return out

def check_trampolines(root, h, use_cache=True):
    """Findings and the number of checked calls; `h` is the rust-abi.py parsing toolbox."""
    crates = [root / "rust/crates" / name / "src" for name in ("sift-ffi", "sift-pg-runtime", "sift-pg-col", "sift-pg-f2-storage", "sift-pg-agg-exec", "sift-pg-agg-plan", "sift-pg-agg-abi")]
    if not any(crate.is_dir() for crate in crates): return [], 0
    items = [(p.relative_to(root).as_posix(), p) for crate in crates for p in sorted(crate.rglob("*.rs"))]
    parsed = map_files("rust-abi-tramp-rs", TOOL_FILES, items, _scan_tramp_rs_file, use_cache=use_cache)
    rust_fns = defaultdict(list)
    field_ids = {}
    for _rel, f_fns, f_ids, _ren, _calls in parsed:
        for fn_name, ret, params in f_fns:
            rust_fns[fn_name].append((ret, params))
        for k, v in f_ids:
            field_ids[k] = v
    res = Resolver(root, h, rust_fns, field_ids, use_cache=use_cache)
    findings, checked = [], 0

    def rec(fl, line, sym, rv, cv):
        findings.append({"kind": "tramp", "file": fl, "line": line, "symbol": sym, "rust": cv, "c": rv, "header": "postgres/*try_fn*"})

    for fl, line, sig in res.dups: rec(fl, line, f"case {sig}", "one case per signature", "duplicate")
    for rel, _f_fns, _f_ids, renamed, calls in parsed:
        for ln, txt in renamed:
            rec(rel, ln, txt, "no renamed trampoline", txt)
        for ln, scope, parts, args in calls:
            checked += 1
            for sym, want, got in check_call(res, rel, scope, parts, args):
                rec(rel, ln, sym, want, got)
    for stale in sorted(set(res.targets) - res.used_targets): rec(TARGETS_FILE, 0, " ".join(stale), "a call that needs it", "stale entry")
    return findings, checked

def leaf_imports(clean, rel, crate, line_of):
    """Expand the signatures declared by pg_leaf_calls! for the normal C import checks."""
    for block in re.finditer(r"\bpg_leaf_calls!\s*\{(\s*slots\b[^{}]*)\}", clean):
        body = block[1]
        types = {slot.strip(): ty.strip()
                 for ty, names in re.findall(r"slots\s+\w+\s*:\s*([^=]+)=\s*\[([^]]+)\]", body)
                 for slot in names.split(",")}
        for call in re.finditer(r"=>\s*(\w+)\s*\(([^)]*)\)", body):
            args = []
            for arg in filter(str.strip, call[2].split(",")):
                slot, *mode = arg.split()
                args.append(("&mut " if mode else "") + types[slot])
            args.append("*mut SiftErrBuf")
            yield "import", rel, crate, line_of(block.start(1) + call.start()), call[1], ", ".join(args), "SiftStatus"
