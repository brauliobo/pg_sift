"""Selftest for rust-hygiene.py."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory


def run_selftest(mod):
    old_cache = os.environ.get("SIFT_LINT_CACHE")
    with TemporaryDirectory() as cache_tmp:
        os.environ["SIFT_LINT_CACHE"] = cache_tmp
        try:
            _run(mod)
        finally:
            if old_cache is None:
                os.environ.pop("SIFT_LINT_CACHE", None)
            else:
                os.environ["SIFT_LINT_CACHE"] = old_cache


def _run(mod):
    body = (
        "\npub fn {name}(v: &[{ty}], lo: {ty}) -> usize {{\n    let mut found: usize = 0;\n"
        "    for &x in v {{\n        if x < lo {{\n            continue;\n        }}\n"
        "        if x == lo + {k} {{\n            found += 2;\n        }} else {{\n            found += 1;\n        }}\n"
        "    }}\n    let half = v.len() / 2;\n    if found > half {{ found }} else {{ half - found }}\n}}\n"
    )
    table = "pub fn tbl() -> [u32; 60] {\n    [\n" + "".join(f"        {i}, {i + 1}, {i + 2},\n" for i in range(20)) + "    ]\n}\n"
    short = "pub fn f(a: u32) -> u32 {\n    a + 1\n}\n"
    with TemporaryDirectory() as tmp:
        tree = Path(tmp)
        for d in ("rust/crates/demo-safe/src", "rust/crates/sift-abi/src", "rust/crates/sift-ffi/src", "scripts/check", "tools"):
            (tree / d).mkdir(parents=True)
        subprocess.run(["git", "init", "-q", str(tree)], check=True)
        (tree / "scripts/check/rust-planner-helpers.baseline").write_text("# rust planner conversions baseline v1\n")
        (tree / mod.POINTER_BASELINE).write_text(mod.POINTER_VERSION + "\n", encoding="utf-8")
        baseline = tree / mod.BASELINE
        baseline.write_text(mod.BASELINE_VERSION + "\n", encoding="utf-8")
        w = lambda rel, txt: (tree / rel).write_text(txt, encoding="utf-8")
        a, b = "rust/crates/demo-safe/src/a.rs", "rust/crates/demo-safe/src/b.rs"
        w("rust/crates/sift-abi/src/lib.rs", "#![forbid(unsafe_code)]\npub const SIFT_DEMO_CONST: u32 = 7;\n#[repr(C)]\npub struct CDemoPair { pub a: u32, pub b: u32 }\nimpl CDemoPair { pub const EMPTY: Self = Self { a: 0, b: 0 }; }\n")
        w("rust/crates/demo-safe/src/lib.rs", "#![forbid(unsafe_code)]\npub mod a;\npub mod b;\n")
        w("rust/crates/sift-ffi/src/lib.rs", "// allowed unsafe crate\n#[unsafe(no_mangle)]\npub extern \"C\" fn sift_demo_export() {}\n")
        w(mod.BOUNDARY_BASELINE, mod.BOUNDARY_HEADER + "demo-safe\t0\t2\n")
        w("tools/demo.c", "void sift_demo_export(void);")
        w(a, body.format(name="count_u32", ty="u32", k=1) + table + short)
        w(b, short + table)

        def run(update=False):
            err, out = StringIO(), StringIO()
            with redirect_stdout(out), redirect_stderr(err):
                return mod.check(tree, update=update), err.getvalue()

        ok, err = run()
        assert ok, f"selftest clean tree failed: {err}"
        planner = "rust/crates/sift-pg-agg-plan/src/lib.rs"
        (tree / planner).parent.mkdir(parents=True)
        w(planner, 'use crate::pg::node_ptr as convert; // p2u\n')
        ok, err = run()
        assert not ok and "node_ptr grew from 0 to 1" in err and "p2u grew" not in err, err
        (tree / planner).unlink()
        (tree / "postgres/callbacks").mkdir(parents=True)
        (tree / "include").mkdir()
        for name in ("postgres/read_01.c", "postgres/read_aux.c", "include/part1.h", "rust/crates/demo-safe/src/chunk2.rs"):
            w(name, "")
            ok, err = run()
            assert not ok and f"{name}: no-numbered-suffix" in err, err
            (tree / name).unlink()
        w("postgres/pg19.c", "")
        w("include/bm25.h", "")
        w("rust/crates/demo-safe/src/f2.rs", "")
        for expr in ("*p", "*(p.cast())", "p.read()", "read_ptr(p.cast())", "copy(q)"):
            w(b, "fn private(p: *const u8) { let q = p; unsafe { " + expr + " }; }")
            ok, err = run()
            assert not ok and "demo-safe: 1 (baseline 0) [av]" in err, err
        w(b, "fn outer() { fn nested(p: *mut i32) { let q: *mut i32 = p; unsafe { *q = 0; } } }")
        ok, err = run()
        assert not ok and "[av]" in err, err
        w(b, 'pub static T: Table = Table([one as *const u8, two as *const u8, three as *const u8]);\n'
             'extern "C" fn one() {} extern "C" fn two() {} extern "C" fn three() {}')
        ok, err = run()
        assert not ok and "demo-safe: 3 (baseline 2) [ax]" in err, err
        w("tools/named.c", "/* one */ static void f(void) { three(); }")
        assert run()[0]
        w("tools/named.c", "/* one */")
        assert not run()[0]
        (tree / "tools/named.c").unlink()
        w(b, "unsafe fn read(p: *const u8) { unsafe { *p }; } "
             "fn check(p: *const u8) { unsafe { other(); p.is_null(); p.addr(); }; }")
        ok, err = run()
        assert ok, err
        made = ('macro_rules! reads {\n    ($($name:ident => $eval:ident;)*) => {$(\n'
                '        pub unsafe extern "C" fn $name(q: f64) -> f64 { $eval(q) }\n    )*};\n}\n'
                'reads! {\n    sift_tdigest_quantile => eval_quantile;\n    sift_tdigest_disc => eval_disc;\n}\n')
        found = mod.Source(b, made).macro_functions
        assert found == {"sift_tdigest_quantile", "sift_tdigest_disc"}, found
        found = mod.Source(b, made.replace('extern "C" ', "")).macro_functions
        assert not found, found
        callback = "pub static sift_vtbl_demo: FnTable<1> = FnTable([demo as *const ::core::ffi::c_void]);\n"
        w(b, 'mod inner { pub(crate) unsafe extern "C" fn helper() {} }\n'
             'use inner::helper; fn call() { unsafe { helper() } }')
        ok, err = run()
        assert not ok and "use the Rust ABI for helper" in err, err
        w(b, 'pub unsafe extern "C" fn helper() {}\nmod inner { use super::helper as run; fn call() { unsafe { run() } } }')
        ok, err = run()
        assert not ok and "use the Rust ABI for helper" in err, err
        for reach in ("helper as *const u8", "register!(cx, helper)", "Ops { drop: Some(helper) }"):
            w(b, 'pub extern "C" fn helper() {}\nfn bind() { let _ = ' + reach + "; }")
            ok, err = run()
            assert ok, err
        w(b, '#[unsafe(no_mangle)] extern "C" fn exported() {}\n'
             '#[unsafe(export_name = "symbol")] unsafe extern "C" fn named() {}')
        w("postgres/callbacks/demo.h", "/* exported */")
        ok, err = run()
        assert not ok and "[aw] exported" in err and "[aw] named" not in err, err
        for path in ("test/unit/demo.c", "test/fuzz/demo.c", "tools/demo.py", "rust/crates/sift-ffi/tests/demo.rs"):
            (tree / path).parent.mkdir(parents=True, exist_ok=True)
            w(path, "exported()")
            ok, err = run()
            assert ok, err
            (tree / path).unlink()
        w("postgres/callbacks/demo.h", "void exported(void);")
        ok, err = run()
        assert ok, err
        w("postgres/callbacks/demo.h", "#define demo ((void (*)(void)) sift_vtbl_demo[1])\n")
        w(b, "pub fn demo() {}\n" + callback)
        ok, err = run()
        assert not ok and "reconcile demo" in err and "remove unused callback demo" in err, err
        assert "requires an extern C function" in err, err
        w("postgres/callbacks/demo.h", "#define demo ((void (*)(void)) sift_vtbl_demo[0])\n")
        by_macro = 'macro_rules! made { ($($name:ident;)*) => {$( extern "C" fn $name() {} )*}; }\nmade! { demo; }\n'
        w(b, by_macro.replace('extern "C" ', "") + callback)
        ok, err = run()
        assert not ok and "requires an extern C function" in err, err
        for entry in ('extern "C" fn demo() {}\n', "#[pg_entry]\npub fn demo() -> Result<(), E> { Ok(()) }\n", by_macro):
            w(b, entry + callback)
            ok, err = run()
            assert ok, err
        (tree / "postgres/callbacks/demo.h").unlink()
        w(b, "pub struct PgPtr(pub u64);")
        ok, err = run()
        assert not ok and "opaque PostgreSQL node pointer" in err, err
        planner = "rust/crates/sift-pg-agg-plan/src/plan/tail/order_paths.rs"
        for call in ("pg::add_path(rel, path)", "sys::add_partial_path(rel, path)", "use pg::add_path as send"):
            assert mod.Source(planner, call).ignored, call
        assert not mod.Source(planner, 'candidate.publish()?; // add_path').ignored
        for name in ("node_get", "jpg4", "sift_rs_pl_cte_call"):
            w(b, f"fn {name}(op: u32) {{}}")
            ok, err = run()
            assert not ok and "retired planner dispatch" in err, err
        for expr in ("pg_ptr(n)", "ptr_u(node)", "p2u(ptr)", "u2p::<List>(n)", "ptr as usize /* comment */ as\nu64"):
            w(b, f"fn encode() {{ {expr}; }}")
            ok, err = run(update=True)
            assert not ok and "pointer encoding count grew" in err, err
        w(b, '// p2u(ptr)\nfn text() { let _ = "u2p(n) as usize as u64"; }')
        ok, err = run()
        assert ok, err
        w(b, "pub struct Local; impl Local { pub const EMPTY: Self = Self; }\n" + short + table)
        ok, err = run()
        assert ok, f"selftest associated EMPTY failed: {err}"
        w(b, "const SIFT_DEMO_CONST: u32 = 7;\n" + short + table)
        ok, err = run()
        assert not ok and "no-sift-abi-redecl" in err and "SIFT_DEMO_CONST" in err, f"selftest abi const: {err}"
        w(b, "#[repr(C)]\nstruct CDemoPair { a: u32, b: u32 }\n" + short + table)
        ok, err = run()
        assert not ok and "no-sift-abi-redecl" in err and "CDemoPair" in err, f"selftest abi struct: {err}"
        w(b, short + table)
        w("rust/crates/sift-ffi/src/caller.rs", "unsafe extern \"C\" { fn sift_demo_export(); }\n")
        ok, err = run()
        assert not ok and "no-self-ffi" in err and "sift_demo_export" in err, f"selftest self-ffi: {err}"
        (tree / "rust/crates/sift-ffi/src/caller.rs").unlink()
        w("rust/crates/demo-safe/src/foo_2.rs", short)
        ok, err = run()
        assert not ok and "naming: arbitrary/chunk filename suffix" in err, f"selftest bad suffix: {err}"
        (tree / "rust/crates/demo-safe/src/foo_2.rs").unlink()
        (tree / "rust/crates/demo-safe/src/sub").mkdir(parents=True)
        w("rust/crates/demo-safe/src/sub/sub_item.rs", short)
        ok, err = run()
        assert not ok and "repeats parent directory prefix" in err, f"selftest dup prefix: {err}"
        (tree / "rust/crates/demo-safe/src/sub/sub_item.rs").unlink()
        (tree / "rust/crates/demo-safe/src/sub").rmdir()
        w("rust/crates/demo-safe/src/big.rs", "// line\n" * (mod.LOC_LIMIT + 1))
        ok, err = run()
        assert not ok and f"limit {mod.LOC_LIMIT}" in err, f"selftest LOC limit: {err}"
        (tree / "rust/crates/demo-safe/src/big.rs").unlink()
        for expr in ("opt_ptr(scan.qual).cast()", "raw.cast()", "scan.raw.cast::<T>()"):
            w(b, short + "fn bind(scan: Scan) { open(&mut " + expr + "); }\n")
            ok, err = run()
            assert not ok and "temporary pointer" in err, f"selftest temporary output: {err}"
        w(b, short + "fn bind(scan: Scan) { open(&mut scan.raw.cast::<T>().as_mut().value); }\n")
        ok, err = run()
        assert ok, f"selftest borrowed field: {err}"
        w(b, short + "fn read(req: Request) { consume(req.p[1]); }\n")
        ok, err = run()
        assert not ok and "indexed request slot" in err, f"selftest indexed request: {err}"
        w(b, short + "fn key(v: i64) -> u64 { (v as i32 as u32) as u64 }\n")
        ok, err = run()
        assert not ok and "loses its sign" in err, f"selftest zero-extended Datum: {err}"
        w(b, "fn put(out: *mut Buf) { let _ = unsafe { si_append(out, b\"x\") }; }")
        ok, err = run()
        assert not ok and "the bytes are lost" in err, f"selftest ignored append: {err}"
        w(b, "fn wait() { let _ = unsafe { host::sift_f2_pg_check_interrupts_try(&mut eb) }; }")
        ok, err = run()
        assert not ok and "the cancel is taken and lost" in err, f"selftest ignored cancel: {err}"
        guard = "struct PageLock;\nimpl Drop for PageLock {\n    fn drop(&mut self) {}\n}\n"
        w(b, guard + "impl PageLock {\n    fn hold(got: bool) -> Option<Self> {\n        got.then_some(Self)\n    }\n}\n")
        ok, err = run()
        assert not ok and "builds `PageLock` when the condition is false" in err, f"selftest eager guard: {err}"
        w(b, short + "#[cfg(test)]\nmod tests {}\n")
        ok, err = run()
        assert not ok and "#[cfg(test)]" in err, f"selftest cfg(test): {err}"
        w(b, short + table)
        w("rust/crates/demo-safe/src/lib.rs", "pub mod a;\npub mod b;\n")
        ok, err = run()
        assert not ok and "forbid(unsafe_code)" in err, f"selftest unsafe_code: {err}"
        w("rust/crates/demo-safe/src/lib.rs", "#![forbid(unsafe_code)]\npub mod a;\npub mod b;\n")
        w(b, body.format(name="count_u64", ty="u64", k=2) + short + table)
        ok, err = run()
        assert not ok and f"{b}: 13 duplicated lines" in err and f"match {a}:" in err, f"selftest clone: {err}"
        assert not run(update=True)[0], "selftest --update-baseline raised a row"
        baseline.write_text(f"{mod.BASELINE_VERSION}\n{a}\t13\n{b}\t13\n", encoding="utf-8")
        assert run()[0], "selftest exact baseline failed"
        w(b, short)
        ok, err = run()
        assert not ok and "lower it" in err, f"selftest under-baseline: {err}"
        assert run(update=True)[0] and baseline.read_text(encoding="utf-8") == mod.BASELINE_VERSION + "\n"
    assert mod.periodic("ab" * 28) and not mod.periodic("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ123")
    print("rust-hygiene selftest ok")
