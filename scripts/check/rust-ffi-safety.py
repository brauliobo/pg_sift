#!/usr/bin/env python3
"""Static FFI-boundary memory-safety verifier and UB audit for Rust/C interop.

Hard ratchet gates (default mode exits 1 on any violation):
  (a)-(g) Zero transmute, raw read_at/write_at/offset helpers, &'static mut returns,
          Rust static mut, indexed bag[] slots, *c_void growth, and untyped PG FFI ints.
  (e1)-(e3) Zero unguarded from_raw_parts, ratcheted C hooks lacking SIFT_HOST_TRY/PG_TRY,
          zero unguarded #[unsafe(no_mangle)] extern "C" panics or slice indexing.
  (h)-(q) Zero mem::zeroed, literal .byte_add/.byte_offset, Vec::set_len, unaligned int/float
          cast derefs, Drop across PG diverge, get_unchecked, MaybeUninit::assume_init*,
          ptr::write_bytes, aligned ptr::read/write on .cast::<T>(), and raw slice::from_raw_parts.
  (r)-(v) Zero copy_nonoverlapping outside guard.rs, zero unguarded CStr::from_ptr,
          ratcheted raw mcxt_switch/MemoryContextSwitchTo, zero while lo < hi bsearch,
          and zero banned C string fns (sprintf/strcpy/strcat/gets) in postgres/.
  (w)-(z) Zero Box::from_raw outside guard.rs, zero inline opt_slice(.cast::<T>()),
          zero manual bms_next(_member), and zero lcall! macro invocations.
  (aa)-(ah) Zero Vec/String::from_raw_parts outside guard.rs, zero unwrap/expect/panic/unreachable
            in non-test src/, zero list_items self-recursion, zero pg_own_box/owned_drop mismatch,
            zero uninit VariableStatData->rel reads in stats hooks, per-crate unsafe block/fn ratchets,
            and #![forbid(unsafe_code)] crate floor.
  (ao)-(ap) Zero raw `* sizeof` in C palloc/repalloc/MemoryContextAlloc* calls and zero banned
            unsafe C APIs (alloca/scanf/sscanf/atoi/atol/strncpy/strncat/vsprintf) in postgres/ & include/.
  (aq)-(as) Zero Option<*ptr> .then_some(...) without is_null() guard, zero host_out/result_out
            closure auto-deref `<out>.cast()` on `&mut *mut T` initialized to NULL, and zero
            temporary CString::new/cstring_lossy/from_vec_unchecked(...).as_ptr() dangling pointers.
  (at) Ratcheted caught PostgreSQL errors dropped with `let _ =`, .is_ok()/.is_err(), .ok(), or .unwrap_or*().
  (au)-(av) Ratcheted calls of the old error guards (Rust and C), zero owning values made inside guard/guard_with.
  (aw) Zero unlocked state that hides behind a hand-made `Sync`.
  (ax) Zero opaque types whose references the compiler takes for memory that never changes.
            Only the spelled-out constructors are seen: a value that a called function returns is not.

Usage: python3 -I scripts/check/rust-ffi-safety.py [--audit|--json|--selftest|--errors-since REV]
       python3 -I scripts/check/rust-ffi-safety.py --update-{cvoid,opt-slice,unsafe,lost-error}-baseline
"""

import argparse
import json
import shutil
import subprocess
import os
import sys
import tempfile
import time
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from lint_file_cache import apply_nice, selftest as cache_selftest
from rust_ratchet import selftest as ratchet_selftest, write_rows
from rust_ffi_safety_lib import (
    CVOID_BASELINE_REL,
    OPT_SLICE_BASELINE_REL,
    RATCHET_CEILINGS,
    UNSAFE_BASELINE_REL,
    check_ratchets,
    scan_rust_safety,
    write_lost_error_baseline,
)


def print_audit(gates, audit, elapsed):
    print("=== rust-ffi-safety: Hard Ratchet Gates (a-d) ===")
    labels = [
        ("transmute", "(a) transmute / transmute_copy"),
        ("raw_read_write_at", "(b) raw pointer read_at / write_at"),
        ("dropped_pg_error", "(at) dropped PostgreSQL errors over crate baseline"),
        ("lost_error", "(au) error buffers written and never read, outside the baseline"),
        ("null_ref", "(av) null turned into a reference"),
        ("offset_helper", "(b2) raw offset helpers"),
        ("static_mut_ret", "(c) &'static mut returned by fn (FFI crates)"),
        ("rust_static_mut", "(d) Rust-owned static mut"),
        ("bag_slot", "(e) indexed bag[] slots"),
        ("opt_slice_ratchet", "opt_slice(_mut) calls per crate"),
        ("c_void_ratchet", "(f) *c_void ratchet baseline"),
        ("unsafe_ratchet", "(ag) per-crate unsafe block/fn ratchet baseline"),
        ("forbid_unsafe_floor", "(ah) #![forbid(unsafe_code)] crate floor"),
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
    for crate, count in audit["opt_slice_by_crate"].items():
        print(f"    {crate}: {count}")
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

    print("\n=== rust-ffi-safety: Memory-Safety Hardening Gates (h-z) ===")
    ms_labels = [
        ("mem_zeroed", "(h) mem::zeroed"),
        ("literal_byte_add", "(i) literal .byte_add/.byte_offset"),
        ("vec_set_len", "(j) Vec::set_len"),
        ("unaligned_int_cast_deref", "(k) unaligned int/float cast deref"),
        ("drop_across_diverge", "(l) Drop allocation across PG diverge"),
        ("get_unchecked", "(m) slice::get_unchecked"),
        ("assume_init", "(n) MaybeUninit::assume_init"),
        ("ptr_write_bytes", "(o) ptr::write_bytes"),
        ("aligned_ptr_rw_cast", "(p) aligned ptr::read/write on cast"),
        ("raw_from_raw_parts", "(q) raw slice::from_raw_parts in FFI crates"),
        ("raw_copy_nonoverlapping", "(r) raw ptr::copy_nonoverlapping outside guard.rs"),
        ("unguarded_cstr_from_ptr", "(s) unguarded CStr::from_ptr"),
        ("raw_mcxt_switch", "(t) raw mcxt_switch/MemoryContextSwitchTo outside mcxt.rs"),
        ("while_bsearch", "(u) hand-rolled while lo < hi bsearch"),
        ("banned_c_str_fn", "(v) banned C string fns in postgres/"),
        ("box_from_raw", "(w) raw Box::from_raw outside guard.rs"),
        ("opt_slice_cast_gt1", "(x) inline opt_slice(.cast::<T>()) with align > 1"),
        ("manual_bms_next", "(y) manual bms_next(_member) iteration"),
        ("lcall_macro", "(z) deleted lcall! macro"),
        ("vec_from_raw_parts", "(aa) Vec::from_raw_parts outside guard.rs"),
        ("string_from_raw_parts", "(ab) String::from_raw_parts outside guard.rs"),
        ("unwrap_expect_panic", "(ac) unwrap/expect/panic/unreachable in non-test src/"),
        ("list_items_self_recursion", "(ad) self-recursive list_items/slist_items helper"),
        ("pg_own_box_drop_mismatch", "(ae) pg_own_box mixed with owned_drop"),
        ("pg_hook_uninit_vardata_rel", "(af) uninit VariableStatData->rel read in stats hook"),
        ("try_status_macro", "(ai) deleted try_status! macro"),
        ("pg_op_dispatch", "(aj) integer-opcode pg_op/plan_op/cd_op/lock_op dispatch"),
        ("status_of_calls", "(ak) deleted status_of(...) ceremony"),
        ("while_idx_loop", "(al) C-style while i < n index loops"),
        ("req_macro", "(am) deprecated req! host request macro calls"),
        ("res_sift_status", "(an) internal Result<_, SiftStatus> instead of SiftError"),
        ("c_raw_mul_alloc", "(ao) raw * sizeof in C palloc/repalloc/MemoryContextAlloc"),
        ("c_banned_unsafe_api", "(ap) banned unsafe C APIs (alloca/scanf/atoi/strncpy/vsprintf)"),
        ("option_raw_ptr_some_null", "(aq) Option<*ptr> .then_some(...) without is_null() guard"),
        ("host_out_ptr_autoderef_cast", "(ar) host_out/result_out(null, |out| out.cast()) auto-deref"),
        ("cstring_as_ptr_dangling", "(as) temporary CString::new/cstring_lossy/from_vec_unchecked(...).as_ptr()"),
        ("dropped_pg_error", "(at) caught PostgreSQL error that never reaches the caller"),
        ("old_guard", "(au) call of an error guard that `guard` replaces"),
        ("guard_owned_local", "(av) owning value made inside guard/guard_with"),
        ("shared_cell", "(aw) unlocked state behind a hand-made `Sync`"),
        ("frozen_handle", "(ax) opaque type without `UnsafeCell`"),
        ("raw_record_bytes", "(ay) raw record bytes in a hash or comparison"),
    ]
    for key, label in ms_labels:
        items = audit[key]
        ceiling = RATCHET_CEILINGS.get(key, "per crate")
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
    cache_selftest()
    scratch = "/dev/shm" if os.path.isdir("/dev/shm") else None
    old_cache = os.environ.get("SIFT_LINT_CACHE")
    with tempfile.TemporaryDirectory(prefix="rust-ffi-safety-selftest-", dir=scratch) as td:
        root = Path(td)
        os.environ["SIFT_LINT_CACHE"] = str(root / ".cache")
        try:
            return _run_selftest_cases(root)
        finally:
            if old_cache is None:
                os.environ.pop("SIFT_LINT_CACHE", None)
            else:
                os.environ["SIFT_LINT_CACHE"] = old_cache


def report_new_errors(root, audit, base):
    """Lost errors and nulls made into references that the tree has and `base` does not, whatever the baseline says."""
    with tempfile.TemporaryDirectory() as tree:
        archive = subprocess.run(["git", "-C", str(root), "archive", base, "rust/crates", "postgres", "include"],
                                 check=True, capture_output=True).stdout
        subprocess.run(["tar", "-xf", "-", "-C", tree], check=True, input=archive)
        _, before = scan_rust_safety(Path(tree))
    new = []
    for kind in ("lost_error", "null_ref"):
        known = Counter((v["file"], v["fn"]) for v in before[kind])
        for v in audit[kind]:
            known[v["file"], v["fn"]] -= 1
            if known[v["file"], v["fn"]] < 0:
                new.append(f"{v['file']}:{v['line']}: [{kind}] {v['detail']}")
    print("\n".join([*new, f"rust-ffi-safety: {len(new)} new lost error(s) or null reference(s) since {base[:11]}"]))
    return int(bool(new))


def _error_and_null_cases(root):
    src = root / "rust/crates/sift-err/src"
    src.mkdir(parents=True)
    lib, c_file = src / "lib.rs", root / "postgres/err.c"

    def found(rust, c=""):
        lib.write_text(rust, encoding="utf-8")
        c_file.write_text(c, encoding="utf-8")
        gates, _ = scan_rust_safety(root)
        return [(key, Path(v["file"]).suffix, v["line"]) for key in ("lost_error", "null_ref") for v in gates[key]]

    lost = ("fn alloc(cx: Cx) -> *mut u8 {\n    let mut eb = SiftErrBuf::default();\n"
            "    unsafe { host_alloc(cx, &mut eb) }\n}\n")
    assert found(lost) == [("lost_error", ".rs", 2)], found(lost)
    temporary = "fn run() { let _ = unsafe { op.call(&mut SiftErrBuf::default()) }; }\n"
    assert found(temporary) == [("lost_error", ".rs", 1)], found(temporary)
    for read in ("fn a() -> R { let mut eb = SiftErrBuf::default(); let st = f(&mut eb); check(st, &eb) }",
                 "fn b() { let mut b = SiftErrBufUninit::new(); let e = b.as_mut_ptr(); run(e); report(&*e); }",
                 "fn c() { let mut buf = SiftErrBufUninit::new(); let st = f(&mut buf); settle(st, &mut buf) }",
                 "fn d() { let mut buf = SiftErrBuf::default(); let st = f(&mut buf); settle(frame, st, &mut buf) }"):
        assert not found(read), (read, found(read))
    write_lost_error_baseline(root, [{"file": "rust/crates/sift-err/src/lib.rs", "fn": "alloc"}])
    assert not found(lost)
    assert found(lost + lost.replace("alloc(cx: Cx)", "other(cx: Cx)")) == [("lost_error", ".rs", 6)]
    shutil.rmtree(root / "scripts")

    callee = ("unsafe fn create(rel: *mut Rel, n: u32) { unsafe { init(&*rel, n) } }\n"
              "fn on() { unsafe { create(ptr::null_mut(), 0) } }\n")
    assert found(callee) == [("null_ref", ".rs", 2)], found(callee)
    assert not found(callee.replace("init(&*rel, n)", "init(rel.as_ref(), n)"))
    closure = ("unsafe fn call(f: *mut Rel) { unsafe { init(&*f) } }\n"
               "fn on(o: Option<&Rel>) { call(move || o.map_or(ptr::null(), Rel::as_ptr)) }\n")
    assert not found(closure), found(closure)
    op = ("unsafe fn op(n: u32, p: *mut Rel) { match n { 1 => init(&*p), _ => {} } }\n"
          "fn on() { unsafe { op(2, ptr::null_mut()) } }\n")
    assert not found(op) and found(op.replace("op(2,", "op(1,")) == [("null_ref", ".rs", 2)]
    field = ("unsafe fn open(rel: *mut Rel) { unsafe { init(&mut *rel) } }\n"
             "fn on() { let io = Io { rel: ptr::null_mut() }; unsafe { open(io.rel) } }\n")
    assert found(field) == [("null_ref", ".rs", 2)], found(field)
    hook = '''pub type EventFn = unsafe extern "C" fn(*mut Rel, u32);
pub struct Stage { event: Option<EventFn> }
unsafe extern "C" fn on_event(r: *mut Rel, ev: u32) { unsafe { apply(&*r, ev) } }
unsafe fn tell(st: &Stage, rel: Option<&Rel>) -> Result<(), Error> {
    let call = st.event.ok_or_else(missing)?;
    guard(|| unsafe { call(rel.map_or(core::ptr::null_mut(), Rel::as_ptr), 1) })
}
'''
    assert found(hook) == [("null_ref", ".rs", 6)], found(hook)
    assert not found(hook.replace("apply(&*r, ev)", "apply(r.as_ref(), ev)"))
    entry = 'pub unsafe extern "C" fn sift_open(r: *mut Rel) { unsafe { apply(&*r) } }\n'
    assert found(entry, "void f(void) { sift_open(NULL); }\n") == [("null_ref", ".c", 1)]
    assert not found(entry, "void f(void *rel) { sift_open(rel); }\n")
    eager = ("struct Info { schema: *const Schema, name: CString }\n"
             "fn pick(o: Option<&Schema>, info: Info) { o.unwrap_or(&*info.schema); }\n")
    assert found(eager) == [("null_ref", ".rs", 2)], found(eager)
    assert not found(eager.replace("unwrap_or(&*info.schema)", "unwrap_or_else(|| &*info.schema)"))
    assert not found(eager.replace("&*info.schema", "&*info.name"))
    lib.unlink()
    c_file.unlink()


def _run_selftest_cases(root):
    if True:
        ratchet_selftest(root)
        (root / "rust/crates/sift-ffi/src").mkdir(parents=True)
        (root / "rust/crates/sift-core/src").mkdir(parents=True)
        (root / "postgres").mkdir(parents=True)
        _error_and_null_cases(root)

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

        (root / "scripts/check").mkdir(parents=True, exist_ok=True)
        slices = root / OPT_SLICE_BASELINE_REL
        storage = root / "rust/crates/sift-pg-f2-storage/src/lib.rs"
        storage.parent.mkdir(parents=True)
        storage.write_text("fn views() { raw_slice(p, n); raw_slice_mut(p, n); }", encoding="utf-8")
        slices.write_text("TOTAL 5\nsift-ffi 1\nsift-core 2\nsift-pg-f2-storage 2\n", encoding="utf-8")
        (root / "rust/crates/sift-ffi/src/lib.rs").write_text(
            '// opt_slice(p, n)\nconst MSG: &str = "opt_slice_mut(p, n)";\n'
            "fn views() { guard::opt_slice(p, n); opt_slice_mut::<u8>(p, n); x.raw_slice(); }\n",
            encoding="utf-8",
        )
        gates, audit = scan_rust_safety(root)
        assert audit["opt_slice_by_crate"] == {"sift-ffi": 2, "sift-pg-f2-storage": 2}, audit
        assert len(gates["opt_slice_ratchet"]) == 1, gates
        storage.unlink()
        slices.write_text("TOTAL 2\nsift-ffi 2\n", encoding="utf-8")
        assert not scan_rust_safety(root)[0]["opt_slice_ratchet"]
        slices.unlink()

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

        # (h)-(l) negative (allowed) cases
        (root / "rust/crates/sift-pg-sys/src").mkdir(parents=True)
        (root / "rust/crates/sift-pg-sys/src/host.rs").write_text(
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
            "    _r\n}\n"
            "pub fn safe_closure_confined() {\n"
            "    let rc = (|| { let v = Vec::<u8>::new(); v.len() as i32 })();\n"
            "    pg_result(rc);\n}\n"
            "pub fn safe_helper_confined() {\n"
            "    fn work() -> i32 { let v = vec![1u8, 2]; v.len() as i32 }\n"
            "    pg_result(work());\n}\n"
            "pub fn safe_alloc_only() -> Vec<u8> { Vec::with_capacity(8) }\n"
            "pub fn safe_diverge_only(rc: i32) { pg_result(rc); }\n"
            "#[cfg(test)]\nmod tests {\n"
            "    fn ignored_in_tests(p: *const u8, v: &mut Vec<u8>) {\n"
            "        let _: u32 = unsafe { core::mem::zeroed() };\n"
            "        let _ = unsafe { p.byte_add(12) };\n"
            "        unsafe { v.set_len(1) };\n"
            "        let _ = unsafe { *(p.cast::<u64>()) };\n"
            "        let _s = String::new(); pg_result(0);\n"
            "    }\n}\n",
            encoding="utf-8",
        )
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
            "    let _k5 = *p\n        .add(r)\n        .cast::<usize>();\n"
            "    _k1 as u64 + _k2 as u64 + _k3 as u64 + _k4 as u64 + _k5 as u64\n}\n"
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

        # (m)-(q) positive (caught) cases
        (root / "rust/crates/sift-ffi/src/lib.rs").write_text(
            "pub unsafe fn bad_mq(s: &[u8], p: *mut u8, mu: core::mem::MaybeUninit<u32>) {\n"
            "    let _ = (s.get_unchecked(0), mu.assume_init(), core::ptr::read(p.cast::<u32>()));\n"
            "    core::ptr::write_bytes(p, 0, 1); let _ = core::slice::from_raw_parts(p, 1);\n}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        for k in ("get_unchecked", "assume_init", "ptr_write_bytes", "aligned_ptr_rw_cast", "raw_from_raw_parts"):
            assert len(audit[k]) == 1, f"expected 1 {k}, got {audit[k]}"

        # (r)-(v) negative (allowed) cases
        (root / "rust/crates/sift-pg-base/src/pg").mkdir(parents=True)
        (root / "rust/crates/sift-pg-base/src/guard.rs").write_text(
            "pub unsafe fn safe_copy<T>(s: *const T, d: *mut T, n: usize) { core::ptr::copy_nonoverlapping(s, d, n); }\n",
            encoding="utf-8",
        )
        (root / "rust/crates/sift-pg-base/src/pg/mcxt.rs").write_text(
            "pub unsafe fn switch_ctx(c: *mut u8) { MemoryContextSwitchTo(c); mcxt_switch(c); }\n",
            encoding="utf-8",
        )
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "// copy_nonoverlapping(a, b, 1) CStr::from_ptr(p) mcxt_switch(c) while lo < hi\n"
            "pub unsafe fn allowed_ru(p: *const i8) {\n"
            "    if !p.is_null() { let _ = core::ffi::CStr::from_ptr(p); }\n"
            "    let buf = [0i8; 8]; let _ = core::ffi::CStr::from_ptr(buf.as_ptr());\n"
            '    let _ = if p.is_null() { c"" } else { core::ffi::CStr::from_ptr(p) };\n'
            "    let _ = [1, 2, 3].partition_point(|&x| x < 2);\n}\n"
            "#[cfg(test)]\nmod t {\n"
            "    unsafe fn test_only(p: *const i8, a: *const u8, b: *mut u8) {\n"
            "        core::ptr::copy_nonoverlapping(a, b, 1);\n"
            "        let _ = core::ffi::CStr::from_ptr(p);\n"
            "        mcxt_switch(b); let (mut lo, hi) = (0usize, 1usize); while lo < hi { lo += 1; }\n"
            "    }\n}\n",
            encoding="utf-8",
        )
        (root / "rust/crates/sift-ffi/src/lib.rs").write_text("", encoding="utf-8")
        (root / "postgres/host.c").write_text(
            "/* sprintf(buf, \"%d\", 1); strcpy(a, b); strcat(a, b); gets(a); */\n"
            "void ok_c(char *buf, size_t n) { snprintf(buf, n, \"strcpy(a, b)\"); }\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        for k in ("raw_copy_nonoverlapping", "unguarded_cstr_from_ptr", "raw_mcxt_switch", "while_bsearch", "banned_c_str_fn"):
            assert not audit[k], f"false positive in {k}: {audit[k]}"

        # (r)-(v) positive (caught) cases
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "pub unsafe fn bad_r_s_t_u(a: *const u8, b: *mut u8, p: *const i8) -> usize {\n"
            "    core::ptr::copy_nonoverlapping(a, b, 4);\n"
            "    let _ = core::ffi::CStr::from_ptr(p);\n"
            "    mcxt_switch(b);\n"
            "    MemoryContextSwitchTo(b);\n"
            "    let (mut lo, mut hi) = (0usize, 4usize);\n"
            "    while lo < hi { lo += 1; hi -= 0; }\n"
            "    lo\n}\n",
            encoding="utf-8",
        )
        (root / "postgres/host.c").write_text(
            "void bad_c(char *a, const char *b) {\n"
            "    sprintf(a, \"%s\", b);\n"
            "    strcpy(a, b);\n"
            "    strcat(a, b);\n"
            "    gets(a);\n}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        assert len(audit["raw_copy_nonoverlapping"]) == 1, f"expected 1 raw_copy_nonoverlapping, got {audit['raw_copy_nonoverlapping']}"
        assert len(audit["unguarded_cstr_from_ptr"]) == 1, f"expected 1 unguarded_cstr_from_ptr, got {audit['unguarded_cstr_from_ptr']}"
        assert len(audit["raw_mcxt_switch"]) == 2, f"expected 2 raw_mcxt_switch, got {audit['raw_mcxt_switch']}"
        assert len(audit["while_bsearch"]) == 1, f"expected 1 while_bsearch, got {audit['while_bsearch']}"
        assert len(audit["banned_c_str_fn"]) == 4, f"expected 4 banned_c_str_fn, got {audit['banned_c_str_fn']}"

        # (w)-(z) negative (allowed) and positive (caught) cases
        (root / "rust/crates/sift-pg-base/src/guard.rs").write_text(
            "pub unsafe fn take_box<T>(p: *mut T) -> Box<T> { Box::from_raw(p) }\n",
            encoding="utf-8",
        )
        (root / "rust/crates/sift-pg-base/src/pg/ast.rs").write_text(
            "pub unsafe fn iter_bms(b: *const u8) -> i32 { bms_next_member(b, -1) }\n",
            encoding="utf-8",
        )
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "pub unsafe fn allowed_wz(p: *const u8) {\n"
            "    let _ = opt_slice(p.cast::<u8>(), 4);\n"
            "    let _ = opt_slice(p.cast::<bool>(), 4);\n"
            "    let q: *const u32 = p.cast(); let _ = opt_slice(q, 1);\n"
            "    for x in opt_slice(q, 1) { let _ = x.cast::<u32>(); }\n"
            "}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        for k in ("box_from_raw", "opt_slice_cast_gt1", "manual_bms_next", "lcall_macro"):
            assert not audit[k], f"false positive in {k}: {audit[k]}"
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "pub unsafe fn bad_wz(p: *mut u8) {\n"
            "    let _ = Box::from_raw(p);\n"
            "    let _ = opt_slice(\n        p.cast::<u32>(),\n        2,\n    );\n"
            "    let _ = bms_next_member(p, -1);\n"
            "    let _ = lcall!(err, x);\n"
            "}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        for k in ("box_from_raw", "opt_slice_cast_gt1", "manual_bms_next", "lcall_macro"):
            assert len(audit[k]) == 1, f"expected 1 {k}, got {audit[k]}"

        # (aa)-(af) negative (allowed) and positive (caught) cases
        (root / "rust/crates/sift-pg-base/src/guard.rs").write_text(
            "pub unsafe fn take_v<T>(p: *mut T, n: usize) -> Vec<T> { Vec::from_raw_parts(p, n, n) }\n"
            "pub unsafe fn take_s(p: *mut u8, n: usize) -> String { String::from_raw_parts(p, n, n) }\n",
            encoding="utf-8",
        )
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "#![forbid(unsafe_code)]\n"
            "pub fn ok_list(l: u64) -> Vec<u64> { fn list_items(l: u64) -> Vec<u64> { vec![l] } list_items(l) }\n",
            encoding="utf-8",
        )
        (root / "postgres/host.c").write_text(
            "static bool ok_stats_hook(PlannerInfo *r, RangeTblEntry *e, AttrNumber a, VariableStatData *v) { return false; }\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        for k in ("vec_from_raw_parts", "string_from_raw_parts", "unwrap_expect_panic", "list_items_self_recursion", "pg_own_box_drop_mismatch", "pg_hook_uninit_vardata_rel"):
            assert not audit[k], f"false positive in {k}: {audit[k]}"
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "pub unsafe fn bad_aa_ae(p: *mut u8, x: Option<u32>) {\n"
            "    let _ = Vec::from_raw_parts(p, 1, 1);\n"
            "    let _ = String::from_raw_parts(p, 1, 1);\n"
            "    let _ = x.unwrap();\n"
            "    fn list_items(l: u64) -> Vec<u64> { list_items(l) }\n"
            "    let _ = pg_own_box(p, 1); owned_drop(p);\n"
            "}\n",
            encoding="utf-8",
        )
        (root / "postgres/host.c").write_text(
            "static bool bad_stats_hook(PlannerInfo *r, RangeTblEntry *e, AttrNumber a, VariableStatData *v) { return v->rel != NULL; }\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        for k in ("vec_from_raw_parts", "string_from_raw_parts", "unwrap_expect_panic", "list_items_self_recursion", "pg_own_box_drop_mismatch", "pg_hook_uninit_vardata_rel"):
            assert len(audit[k]) == 1, f"expected 1 {k}, got {audit[k]}"

        # (ai)-(an) positive (caught) cases
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "pub fn bad_ai_an(n: usize) -> Result<(), SiftStatus> {\n"
            "    try_status!(0);\n"
            "    pg_op(1);\n"
            "    let _ = status_of(0);\n"
            "    let mut i = 0; while i < n { i += 1; }\n"
            "    let _ = req!(Foo; a: 1);\n"
            "    Ok(())\n"
            "}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        for k in ("try_status_macro", "pg_op_dispatch", "status_of_calls", "while_idx_loop", "req_macro", "res_sift_status"):
            assert len(audit[k]) == 1, f"expected 1 {k}, got {audit[k]}"

        # (ao)-(ap) negative (allowed) and positive (caught) cases across postgres/ and include/
        (root / "include").mkdir(parents=True, exist_ok=True)
        (root / "postgres/host.c").write_text(
            "/* palloc(n * sizeof(int)); alloca(8); sscanf(s, \"%s\", b); atoi(s); strncpy(a, b, 4); vsprintf(a, b, ap); */\n"
            "void ok_c_mem(MemoryContext cx, void *p, int n, char *a, const char *b, va_list ap) {\n"
            "    int *x = palloc_array(int, n);\n"
            "    int *y = palloc0_array(int, n);\n"
            "    x = repalloc_array(x, int, n);\n"
            "    void *z = palloc(mul_size(n, sizeof(int)));\n"
            "    void *w = palloc_aligned(mul_size(n, sizeof(uint64)), 64, 0);\n"
            "    void *q = MemoryContextAlloc(cx, sizeof(*a));\n"
            "    const char *msg = \"palloc(n * sizeof(int)) alloca(1) atoi(s)\";\n"
            "    strlcpy(a, b, 8); vsnprintf(a, 8, b, ap); (void) pg_strtoint32(b);\n"
            "    (void) (p, y, z, w, q, msg);\n"
            "}\n",
            encoding="utf-8",
        )
        (root / "include/ok.h").write_text(
            "static inline void *ok_hdr(int n) { return palloc(mul_size(n, sizeof(int))); }\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        for k in ("c_raw_mul_alloc", "c_banned_unsafe_api"):
            assert not audit[k], f"false positive in {k}: {audit[k]}"
        (root / "postgres/host.c").write_text(
            "void bad_c_mem(MemoryContext cx, int *p, int n, char *a, const char *b, va_list ap) {\n"
            "    void *m1 = palloc(n * sizeof(int));\n"
            "    void *m2 = palloc0(sizeof(int) * n);\n"
            "    void *m3 = repalloc(p, n * sizeof(*p));\n"
            "    void *m4 = MemoryContextAllocAligned(cx, n * sizeof(uint64) + 8, 64, 0);\n"
            "    void *m5 = palloc_extended(sizeof(int) * n, 0);\n"
            "    void *u1 = alloca(64);\n"
            "    scanf(\"%s\", a); sscanf(b, \"%s\", a);\n"
            "    int u4 = atoi(b) + (int) atol(b);\n"
            "    vsprintf(a, b, ap);\n"
            "    (void) (m1, m2, m3, m4, m5, u1, u4);\n"
            "}\n",
            encoding="utf-8",
        )
        (root / "include/ok.h").write_text(
            "static inline void *bad_hdr(int n, char *a, const char *b) {\n"
            "    strncpy(a, b, 8);\n"
            "    return palloc_aligned(n * sizeof(uint64), 64, 0);\n"
            "}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        assert len(audit["c_raw_mul_alloc"]) == 6, f"expected 6 c_raw_mul_alloc, got {audit['c_raw_mul_alloc']}"
        assert len(audit["c_banned_unsafe_api"]) == 7, f"expected 7 c_banned_unsafe_api, got {audit['c_banned_unsafe_api']}"

        # (aq)-(ar) negative (allowed) and positive (caught) cases
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "pub unsafe fn ok_aq_1(ok: bool, p: *const u8) -> Option<*const u8> {\n"
            "    (ok && !p.is_null()).then_some(p)\n"
            "}\n"
            "pub unsafe fn ok_aq_2(ok: bool, p: *mut u8) -> Result<Option<*mut u8>, ()> {\n"
            "    if p.is_null() { return Ok(None); }\n"
            "    Ok(ok.then_some(p))\n"
            "}\n"
            "pub fn ok_aq_non_ptr(ok: bool, v: usize) -> Option<usize> { ok.then_some(v) }\n"
            "pub unsafe fn ok_ar(k: *mut u8) -> Result<*mut u8, ()> {\n"
            "    host_out(ptr::null_mut(), |out, eb| ffi_call(k.cast(), ptr::from_mut(out).cast(), eb))\n"
            "}\n"
            "pub unsafe fn ok_ar_res(rel: *mut u8, k: *mut u8) -> *const u8 {\n"
            "    result_out(rel, ptr::null(), |go| ffi_call2(k.cast(), core::ptr::from_mut(go).cast()))\n"
            "}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        for k in ("option_raw_ptr_some_null", "host_out_ptr_autoderef_cast"):
            assert not audit[k], f"false positive in {k}: {audit[k]}"
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "pub unsafe fn bad_aq_1(ok: bool, p: *const u8) -> Option<*const u8> {\n"
            "    ok.then_some(p)\n"
            "}\n"
            "pub unsafe fn bad_aq_2(ok: bool, p: *mut u8) -> Result<Option<*mut u8>, ()> {\n"
            "    Ok(ok.then_some(p.cast()))\n"
            "}\n"
            "pub unsafe fn bad_ar_1() -> Result<*mut u8, ()> {\n"
            "    host_out(ptr::null_mut(), |out, eb| ffi_call(out.cast(), eb))\n"
            "}\n"
            "pub unsafe fn bad_ar_2() -> *mut u8 {\n"
            "    result_out(ptr::null_mut(), |o| ffi_call2(o.cast::<u8>()))\n"
            "}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        assert len(audit["option_raw_ptr_some_null"]) == 2, f"expected 2 option_raw_ptr_some_null, got {audit['option_raw_ptr_some_null']}"
        assert len(audit["host_out_ptr_autoderef_cast"]) == 2, f"expected 2 host_out_ptr_autoderef_cast, got {audit['host_out_ptr_autoderef_cast']}"

        # (as) negative (allowed) and positive (caught) cases
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "pub unsafe fn ok_as(s: &str, v: Vec<u8>) {\n"
            "    let c1 = CString::new(s).ok();\n"
            "    if let Some(ref c) = c1 { ffi_use(c.as_ptr()); }\n"
            "    let c2 = cstring_lossy(s);\n"
            "    ffi_use(c2.as_ptr());\n"
            "    let c3 = CString::from_vec_unchecked(v);\n"
            "    ffi_use(c3.as_ptr());\n"
            "}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        assert not audit["cstring_as_ptr_dangling"], f"false positive in cstring_as_ptr_dangling: {audit['cstring_as_ptr_dangling']}"
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "pub unsafe fn bad_as(s: &str, v: Vec<u8>) -> Result<(), ()> {\n"
            "    let _p1 = CString::new(s).map_err(|_| ())?.as_ptr();\n"
            "    let _p2 = cstring_lossy(s).as_ptr();\n"
            "    let _p3 = CString::from_vec_unchecked(v).as_ptr();\n"
            "    let _p4 = CString::new(s)?.as_c_str().as_ptr();\n"
            "    Ok(())\n"
            "}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        assert len(audit["cstring_as_ptr_dangling"]) == 4, f"expected 4 cstring_as_ptr_dangling, got {audit['cstring_as_ptr_dangling']}"
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "fn pg_try(f: impl FnOnce()) -> Result<(), ()> { f(); Ok(()) }\n"
            "fn good(r: &mut Req) -> Result<bool, ()> {\n"
            "    pg_try(|eb| r.call(eb))?;\n"
            "    let _ = host_out(0, |o, eb| r.read(o, eb))?;\n"
            "    let closed = pg_try(|eb| r.close(eb));\n"
            "    closed.and(Ok(r.flag))\n"
            "}\n"
            "fn good_prop(r: &mut Req, err: *mut SiftErrBuf) -> Result<(), SiftError> {\n"
            "    let res = pg_try(|eb| r.call(eb));\n"
            "    if res.is_ok() { r.note(); }\n"
            "    let m = pg_try(|eb| r.open(eb));\n"
            "    if !matches!(m, Ok(())) { return m; }\n"
            "    let _ = pg_try(|eb| r.check(eb)).unwrap_or_else(|e| { write_error(err, &e); });\n"
            "    let mut saved = None;\n"
            "    let _ = pg_try(|eb| r.save(eb)).unwrap_or_else(|e| { saved = Some(e); });\n"
            "    let Ok(()) = pg_try(|eb| r.conv(eb)) else { return Err(SiftError::oom()); };\n"
            "    res\n"
            "}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        assert not audit["dropped_pg_error"], f"false positive in dropped_pg_error: {audit['dropped_pg_error']}"
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "fn pg_try(f: F) -> Result<(), SiftError> { todo!() }\n"
            "fn call_host(f: F) -> Result<(), SiftError> { todo!() }\n"
            "fn host_out(n: u32, f: F) -> Result<u32, SiftError> { todo!() }\n"
            "fn call_eb(f: F) -> Result<bool, PgError> { todo!() }\n"
            "fn bad(r: &mut Req) -> bool {\n"
            "    let _ = pg_try(|eb| r.call(eb));\n"
            "    let _ = crate::guard::call_host(|eb| {\n        r.close(eb)\n    });\n"
            "    if pg_try(|eb| r.open(eb)).is_err() { return false; }\n"
            "    let n = host_out(0, |o, eb| r.read(o, eb))\n        .unwrap_or(0);\n"
            "    call_eb(|eb| r.test(eb)).is_ok() && n > 0\n"
            "}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        assert len(audit["dropped_pg_error"]) == 5, f"expected 5 dropped_pg_error, got {audit['dropped_pg_error']}"
        assert len(audit["old_guard"]) == 5, f"expected 5 old_guard, got {audit['old_guard']}"
        lib = root / "rust/crates/sift-core/src/lib.rs"
        helper = lib.with_name("helper.rs")
        helper.write_text("fn metadata() -> Result<Option<u32>, sift_host::SiftError> { todo!() }")
        lib.write_text("""fn other() -> Result<u32, ParseError> { todo!() }
fn example() {
    if let Ok(Some(x)) = metadata() {}
    let Ok(x) = unsafe { metadata() } else { return };
    metadata().ok();
    metadata().unwrap_or(None);
    metadata().unwrap_or_else(|_| None);
    metadata().unwrap_or_default();
    matches!(metadata(), Ok(Some(_)));
    let _ = metadata();
    match metadata() { Ok(v) => v, Err(_) => None };
    let _ = metadata()?;
    let _ = other();
    if let Ok(x) = other() {}
    match metadata() { Ok(v) => v, Err(e) => return Err(e) };
    metadata()?.unwrap_or_default();
    let _ = metadata().map_err(convert)?;
    let _ = metadata().inspect_err(report)?;
    // metadata().ok();
    let saved = metadata();
    if let Ok(value) = saved {}
    let _ = File::open(path);
    let _ = v.iter().next().unwrap_or(0);
    let Ok(value) = unrelated() else { return };
    fn unrelated() -> Result<Result<u8, SiftError>, Other> { todo!() }
    fn open() -> Result<File, SiftError> { todo!() }
}
""")
        gates, audit = scan_rust_safety(root)
        assert [v["line"] for v in audit["dropped_pg_error"]] == [*range(3, 12), 20], audit["dropped_pg_error"]
        baseline = root / "scripts/check/rust-dropped-pg-error.baseline"
        baseline.parent.mkdir(parents=True, exist_ok=True)
        baseline.write_text("sift-core\t10\n")
        assert not scan_rust_safety(root)[0]["dropped_pg_error"]
        baseline.write_text("sift-core\t9\n")
        assert "?" in scan_rust_safety(root)[0]["dropped_pg_error"][0]["detail"]
        crit = root / "rust/crates/sift-pg-table/src/leaf/lock_ops.rs"
        crit.parent.mkdir(parents=True, exist_ok=True)
        crit.write_text("fn get_xid() -> Result<u64, SiftError> { todo!() }\nfn bad() -> u64 { get_xid().unwrap_or(0) }\n")
        baseline.write_text("sift-core\t10\nsift-pg-table\t99\n")
        assert scan_rust_safety(root)[0]["dropped_pg_error"], "critical file must ignore crate baseline"
        crit.unlink()
        helper.write_text("fn metadata() -> Result<Option<u32>, ParseError> { todo!() }")
        assert not scan_rust_safety(root)[1]["dropped_pg_error"]
        helper.unlink()
        baseline.unlink()
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "fn guard(f: impl FnOnce()) { f() }\n"
            "fn good(v: &[u8]) {\n"
            "    let copy = v.to_vec();\n"
            "    guard(|| call(&copy));\n"
            "    lock.guard(|| v.to_vec());\n"
            "}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        assert not audit["guard_owned_local"], f"false positive in guard_owned_local: {audit['guard_owned_local']}"
        assert not audit["old_guard"], f"false positive in old_guard: {audit['old_guard']}"
        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "fn bad(v: &[u8]) {\n"
            "    guard(|| { let n = format!(\"{}\", v.len()); call(&n) });\n"
            "    unsafe { pg::guard_with(|pg| { let a = Vec::<u8>::with_capacity(8); let b = v.to_vec(); call(pg, &a, &b) }) };\n"
            "    guard(|| { let held = m.lock(); let all = v.iter().collect::<Vec<_>>(); call(&all) });\n"
            "}\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        assert len(audit["guard_owned_local"]) == 5, f"expected 5 guard_owned_local, got {audit['guard_owned_local']}"

        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "struct Memo(UnsafeCell<u32>);\nunsafe impl Sync for Memo {}\n"
            "struct Slot<T> {\n    v: RefCell<T>,\n}\nunsafe impl<T> Sync for Slot<T> {}\n"
            "static RAW: sift_pg_base::backend_cell::PgBackendCell<u8> = PgBackendCell::new(0);\n"
            "struct Ops {\n    f: *const u8,\n}\nunsafe impl Sync for Ops {}\n"
            "static OK: PgBackendRaw<u8> = PgBackendRaw::new(0);\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        assert len(audit["shared_cell"]) == 3, f"expected 3 shared_cell, got {audit['shared_cell']}"

        (root / "rust/crates/sift-core/src/lib.rs").write_text(
            "pub struct Rel {\n    _private: [u8; 0],\n}\nstruct Index([u8; 0]);\n"
            "struct Node {\n    _private: [u8; 0],\n    _thread: core::marker::PhantomData<*mut ()>,\n}\n"
            "struct Fine {\n    _private: UnsafeCell<[u8; 0]>,\n    _thread: PhantomData<*mut ()>,\n}\n"
            "struct Tail {\n    len: u32,\n    bytes: [u8; 0],\n}\nstruct Mark(PhantomData<u8>);\n",
            encoding="utf-8",
        )
        _, audit = scan_rust_safety(root)
        assert len(audit["frozen_handle"]) == 3, f"expected 3 frozen_handle, got {audit['frozen_handle']}"
        (root / "rust/crates/sift-core/src/lib.rs").write_text("""
fn compare() {
    let left = opt_slice(a.cast::<u8>(), n * size_of::<Token>());
    let right = opt_slice(b as *const u8, n * size_of::<Token>());
    if left == right { return; }
    hash_bytes_seeded(from_raw_parts(p.cast(), size_of_val(tokens)), 0);
    memcmp(a.cast(), b.cast(), size_of::<Token>());
    hash_bytes(bytes_of(&token));
    hash_bytes_extended(ptr, size_of::<Token>(), 0);
    crc.update(unsafe { from_raw_parts(p.cast(), size_of_val(tokens)) });
    if enabled != 0 { append(p.cast(), size_of::<Token>()); }
    hash_bytes(record_bytes(tokens));
    hash_bytes(bytemuck::bytes_of(&checked));
    hash_bytes(opt_slice(arr.cast::<u8>(), size_of::<[u64; 7]>()));
    let words = opt_slice(ptr.cast::<u64>(), size_of::<Token>());
    hash_bytes(&token.serial.to_ne_bytes());
}
""", encoding="utf-8")
        _, audit = scan_rust_safety(root)
        assert len(audit["raw_record_bytes"]) == 7, audit["raw_record_bytes"]


    print("rust-ffi-safety: selftest passed (gates a-ay)")
    return 0


def main():
    apply_nice(10)
    ap = argparse.ArgumentParser(description="Static FFI-boundary memory-safety verifier and UB audit.")
    ap.add_argument("--selftest", action="store_true")
    ap.add_argument("--audit", action="store_true")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--update-opt-slice-baseline", action="store_true")
    ap.add_argument("--update-cvoid-baseline", action="store_true")
    ap.add_argument("--update-unsafe-baseline", action="store_true")
    ap.add_argument("--update-lost-error-baseline", action="store_true")
    ap.add_argument("--errors-since", metavar="REV", help="report only the lost errors and null references REV has not")
    ap.add_argument("--root", default=None)
    args = ap.parse_args()
    if args.selftest:
        return run_selftest()
    t0 = time.monotonic()
    root = Path(args.root).resolve() if args.root else Path(__file__).resolve().parents[2]
    gates, audit = scan_rust_safety(root)
    if args.update_opt_slice_baseline:
        counts = audit["opt_slice_by_crate"]
        err = write_rows(
            root / OPT_SLICE_BASELINE_REL, "opt_slice(_mut) calls per crate and in total: only lower.", [counts]
        )
        if err:
            print(f"rust-ffi-safety: {err}")
            return 1
        print(f"Updated {OPT_SLICE_BASELINE_REL}: {audit['opt_slice_calls']} calls across {len(counts)} crates")
        return 0
    if args.update_cvoid_baseline:
        err = write_rows(root / CVOID_BASELINE_REL, "*c_void per crate and in total: only lower. See rust_ratchet.py.", [audit["c_void_by_crate"]])
        if err:
            print(f"rust-ffi-safety: {err}")
            return 1
        print(f"Updated {CVOID_BASELINE_REL}: {audit['c_void_total']} total *c_void across {len(audit['c_void_by_crate'])} crates")
        return 0
    if args.update_unsafe_baseline:
        columns = [audit["unsafe_blocks_by_crate"], audit["unsafe_fns_by_crate"]]
        err = write_rows(root / UNSAFE_BASELINE_REL, "unsafe blocks and unsafe fns per crate and in total: only lower. See rust_ratchet.py.", columns)
        if err:
            print(f"rust-ffi-safety: {err}")
            return 1
        print(f"Updated {UNSAFE_BASELINE_REL}: {audit['unsafe_blocks_total']} unsafe blocks, {audit['unsafe_fns_total']} unsafe fns across {len(set(columns[0]) | set(columns[1]))} crates ({len(audit['forbid_unsafe_crates'])} forbid crates)")
        return 0
    if args.errors_since:
        return report_new_errors(root, audit, args.errors_since)
    if args.update_lost_error_baseline:
        write_lost_error_baseline(root, audit["lost_error"] + audit["null_ref"])
        return 0
    ratchet_errs, elapsed = check_ratchets(root, audit), time.monotonic() - t0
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
    summary = ", ".join(
        [f"{k}={len(gates[k])}" for k in (
            "transmute", "raw_read_write_at", "offset_helper", "static_mut_ret", "rust_static_mut", "bag_slot",
            "c_void_ratchet", "opt_slice_ratchet", "unsafe_ratchet", "forbid_unsafe_floor",
        )]
        + [f"at_dropped={len(audit['dropped_pg_error'])}", f"au_lost={len(audit['lost_error'])}", f"av_null={len(audit['null_ref'])}", f"c_void_total={audit['c_void_total']}", f"unsafe={audit['unsafe_blocks_total']}/{audit['unsafe_fns_total']}", f"forbid={len(audit['forbid_unsafe_crates'])}", f"e2_checked={audit['c_hooks_checked']}"]
        + [f"{lbl}={len(audit[k])}/{RATCHET_CEILINGS[k]}" for k, lbl in (
            ("from_raw_parts_unguarded", "e1_raw_parts"), ("c_hooks_direct_err", "e2_direct"),
            ("c_hooks_pg_throw", "e2_throw"), ("unguarded_exports_panic_ops", "e3_panic"),
            ("unguarded_exports_indexing", "e3_index"), ("mem_zeroed", "h_zeroed"),
            ("literal_byte_add", "i_byte_add"), ("vec_set_len", "j_set_len"),
            ("unaligned_int_cast_deref", "k_unaligned"), ("drop_across_diverge", "l_drop"),
            ("get_unchecked", "m_get_unchk"), ("assume_init", "n_assume"),
            ("ptr_write_bytes", "o_wr_bytes"), ("aligned_ptr_rw_cast", "p_align_rw"),
            ("raw_from_raw_parts", "q_raw_slice"), ("raw_copy_nonoverlapping", "r_copy"),
            ("unguarded_cstr_from_ptr", "s_cstr"), ("raw_mcxt_switch", "t_mcxt"),
            ("while_bsearch", "u_bsearch"), ("banned_c_str_fn", "v_cstr_fn"),
            ("box_from_raw", "w_box_raw"), ("opt_slice_cast_gt1", "x_opt_cast"),
            ("manual_bms_next", "y_bms"), ("lcall_macro", "z_lcall"),
            ("vec_from_raw_parts", "aa_vec_raw"), ("string_from_raw_parts", "ab_str_raw"),
            ("unwrap_expect_panic", "ac_panic"), ("list_items_self_recursion", "ad_list_rec"),
            ("pg_own_box_drop_mismatch", "ae_own_drop"), ("pg_hook_uninit_vardata_rel", "af_hook_rel"),
            ("try_status_macro", "ai_try_st"), ("pg_op_dispatch", "aj_pg_op"), ("status_of_calls", "ak_st_of"),
            ("while_idx_loop", "al_while_idx"), ("req_macro", "am_req"), ("res_sift_status", "an_res_st"),
            ("c_raw_mul_alloc", "ao_c_mul"), ("c_banned_unsafe_api", "ap_c_api"),
            ("option_raw_ptr_some_null", "aq_opt_null"), ("host_out_ptr_autoderef_cast", "ar_host_out"),
            ("cstring_as_ptr_dangling", "as_cstr_ptr"),
            ("old_guard", "au_old_guard"), ("guard_owned_local", "av_guard_local"),
            ("shared_cell", "aw_shared_cell"), ("frozen_handle", "ax_frozen_handle"), ("raw_record_bytes", "ay_raw_bytes"),
        )]
    )
    print(f"rust-ffi-safety: {total + len(ratchet_errs)} violation(s) ({summary}, {elapsed:.2f}s)")
    return 1 if (total or ratchet_errs) else 0


if __name__ == "__main__":
    sys.exit(main())
