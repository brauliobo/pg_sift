"""C side of rust-abi.py: compiles small programs that print the constants, sizes and field places of the C headers."""
import hashlib, json, os, subprocess, tempfile
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

from lint_file_cache import cache_enabled
from rust_abi_includes import c_inc_args, include_contexts, scan_includes

PROBE_VERSION, CACHE_DIR_NAME = "9", "sift-rust-abi"
PROBE_FLAVOURS = ((), ("-DSIFT_TESTING",), ("-DSIFT_VULKAN",))
PG_HEADERS = (
    "postgres.h", "access/skey.h", "access/stratnum.h", "access/tableam.h", "access/toast_compression.h",
    "access/transam.h", "access/xact.h", "catalog/pg_namespace_d.h", "catalog/pg_type_d.h",
    "commands/progress.h", "executor/executor.h", "nodes/lockoptions.h", "optimizer/optimizer.h", "storage/block.h",
    "storage/buf.h", "storage/bufpage.h", "storage/lockdefs.h", "storage/off.h", "utils/dsa.h", "utils/snapshot.h",
)
FLEXIBLE = set()  # C fields without a size, by name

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

def compile_probe(src_code, src_dir, pg_inc, pg_cpp, extra_flags=()):
    with tempfile.NamedTemporaryFile(suffix=".c", mode="w", encoding="utf-8", delete=False, dir=tempfile.gettempdir()) as f:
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

def probe_c_ground_truth(src_dir, header_items, pg_syms, header_bytes, use_cache=True, testing=False):
    pg_inc = subprocess.check_output(["pg_config", "--includedir-server"], text=True).strip()
    pg_cpp = subprocess.check_output(["pg_config", "--cppflags"], text=True).strip().split()
    pg_ver = subprocess.check_output(["pg_config", "--version"], text=True).strip()
    cc_ver = subprocess.check_output(["cc", "--version"], text=True).splitlines()[0].strip()
    h = hashlib.sha256(f"{PROBE_VERSION}\0{cc_ver}\0{pg_ver}\0{pg_inc}\0".encode())
    if testing:
        pg_cpp.append("-DSIFT_TESTING")
        h.update(b"testing\0")
    for hdr, raw in sorted(header_bytes.items()): h.update(hdr.encode() + b"\0" + hashlib.sha256(raw).digest())
    users = scan_includes(src_dir)
    h.update(json.dumps([header_items, pg_syms, users], sort_keys=True).encode())
    use_cache = use_cache and cache_enabled()
    c_root = os.environ.get("SIFT_LINT_CACHE")
    base = (Path(c_root) / CACHE_DIR_NAME) if c_root else (Path(os.environ.get("XDG_CACHE_HOME") or (Path.home() / ".cache")) / CACHE_DIR_NAME)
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
    with ThreadPoolExecutor(max_workers=min(os.cpu_count() or 1, 4)) as ex:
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
