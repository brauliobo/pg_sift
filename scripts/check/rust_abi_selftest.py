"""`rust-abi.py --selftest`: seeded drift that the checker must report."""

import tempfile
from pathlib import Path

from rust_abi_layout import layout_selftest

def run_selftest(run_check, scratch_dir):
    with tempfile.TemporaryDirectory(prefix="rust-abi-selftest-", dir=scratch_dir) as td:
        layout_selftest(Path(td) / "layout")
        root = Path(td); (root / "src").mkdir(parents=True); (root / "rust/crates/demo/src").mkdir(parents=True)
        (root / "src/demo.h").write_text(
            "#ifndef DEMO_H\n#define DEMO_H\n#include <stdint.h>\n#include <stdbool.h>\n#include <stddef.h>\n"
            "#define SIFT_FLAG_A (1u << 7)\n#define SIFT_FLAG_B (1u << 3)\n#define SIFT_SCALE 0.25\n"
            "typedef enum DemoKind { SIFT_DEMO_ZERO = 0, SIFT_DEMO_ONE, SIFT_DEMO_TWO } DemoKind;\n"
            "typedef enum SiftStatus { SIFT_OK = 0 } SiftStatus;\n"
            "typedef struct __attribute__((aligned(64))) SiftDemoRec { uint64_t id; uint32_t flags; uint32_t kind; } SiftDemoRec;\n"
            "typedef struct SiftSmall { uint64_t a; uint64_t b; } SiftSmall;\n"
            "typedef struct SiftWide { uint32_t n; int cols[2]; char tail[]; } SiftWide;\n"
            "#define demo_slot ((bool (*)(uint32_t x)) sift_vtbl_demo[0])\n"
            "extern SiftStatus demo_leaf(uint64_t x, bool *out, void *err);\n"
            "extern bool demo_ok(const SiftDemoRec *r, int32_t x, size_t n);\n"
            "extern SiftStatus demo_exp(uint64_t a, SiftSmall v, int32_t *out);\n"
            "extern int32_t demo_bad_argc(int32_t a, int32_t b);\nextern void demo_bad_width(int64_t x);\n"
            "extern void demo_bad_ptr(const SiftDemoRec *r);\nextern bool demo_bad_ret(int32_t x);\n"
            "extern void demo_bad_struct_sz(SiftSmall v);\nextern void demo_bad_sign(uint32_t x);\n#endif\n", encoding="utf-8",
        )
        (root / "src/demo.c").write_text(
            "SIFT_PG_LEAF(demo_request, (uint64_t x, SiftErrBuf *err)) { } SIFT_PG_END\n"
            "SIFT_PG_LEAF(demo_status, (int32_t x, SiftErrBuf *err)) { } SIFT_PG_END\n"
            "SIFT_PG_LEAF(demo_direct, (uint64_t *x, SiftErrBuf *err)) { } SIFT_PG_END\n")
        rs = root / "rust/crates/demo/src/lib.rs"
        rs.write_text(
            "pub const SIFT_FLAG_A: u32 = 1 << 7;\npub const SIFT_FLAG_B: u32 = 1 << 3;\npub const SIFT_SCALE: f64 = 0.25;\n"
            "pub const SIFT_DEMO_ZERO: u32 = 0;\npub const SIFT_DEMO_ONE: u32 = 1;\npub const SIFT_DEMO_TWO: u32 = 2;\n"
            "/// C-ABI mirror of `SiftDemoRec` (`src/demo.h`).\n#[repr(C, align(64))]\npub struct CSiftDemoRec { pub id: u64, pub flags: u32, pub kind: u32 }\n"
            "/// C-ABI mirror of `SiftSmall` (`src/demo.h`).\n#[repr(C)]\npub struct CSiftSmall { pub a: u64, pub b: u64 }\n"
            "const _: () = assert!(core::mem::size_of::<CSiftDemoRec>() == 64);\n"
            "pg_leaf_calls! { slots u: u64 = [u_0]; slots b: bool = [b_0]; fn invoke(op, a: Args, err) match op; 1 => demo_leaf(u_0, b_0 out), }\n"
            'unsafe extern "C" { fn demo_ok(r: *const CSiftDemoRec, x: i32, n: usize) -> bool; }\n'
            '#[unsafe(no_mangle)]\npub unsafe extern "C" fn demo_exp(a: u64, v: CSiftSmall, out: *mut i32) -> SiftStatus { loop {} }\n', encoding="utf-8",
        )
        f, stale, st = run_check(root, use_cache=False, check_sigs=True)
        assert not f and not stale and st["consts"] == 6 and st["structs"] == 2 and st["sigs"] == 3, f"clean failed: {f} {st}"

        offsets = rs.with_name("offsets.rs")
        offsets.write_text("""
struct SiftOrderLineItem { count: u64, cost: u64 }
#[repr(C)]
struct OrderLineItemHdr { _head: [u8; 24], count: u64 }
#[repr(C)]
struct Packet { raw: [u8; 32] }
fn read(p: *const SiftOrderLineItem, wire: &Packet, good: *const CSiftSmall) {
    let bytes = p.cast::<u8>();
    bytes.add(8);
    p.byte_add(24);
    read_u64(bytes, 24);
    p.cast::<u8>().add(COUNT_OFF);
    u64::from_ne_bytes(wire.raw[8..16].try_into().unwrap());
    good.byte_add(8);
    p.add(1);
    p.byte_add(offset_of!(SiftOrderLineItem, cost));
    // p.byte_add(33);
}
fn other(src: *const u8) { src.byte_add(OFF_OLITEM_COUNT); }
fn cast(order: &Order) { order.line.cast::<SiftOrderLineItem>(); }
fn erased(order: &Order) { order.line.cast::<u8>().add(8); }
fn decode(page: &[u8]) { u64::from_ne_bytes(page[8..16].try_into().unwrap()); }
""")
        mirror = root / "src/offsets.c"
        mirror.write_text("""
typedef struct SiftOrderLineItem { long count; long cost; } SiftOrderLineItem;
#define OLI_OFF_COST 8
long count(SiftOrderLineItem *p) { return p->count; }
long cost(SiftOrderLineItem *p) { return *(long *)((char *)p + 8); }
""")
        f, _, _ = run_check(root, use_cache=False)
        assert sorted(x["symbol"].removeprefix("read ").removeprefix("other ") for x in f) == sorted([
            "8", "24", "24", "COUNT_OFF", "8", "OFF_OLITEM_COUNT", "OrderLineItemHdr",
            "C mirror", "OLI_OFF_COST", "8", "erased 8"]), f
        mirror.unlink()
        header = mirror.with_suffix(".h")
        header.write_text("""
#include <stdint.h>
typedef struct { void *prev; void *next; } dlist_node;
typedef struct { dlist_node head; } dlist_head;
typedef struct SiftSession {
    uint64_t id;
#ifdef SIFT_TESTING
    uint64_t stats;
#endif
    uint64_t handle;
    dlist_node node;
    dlist_head head;
} SiftSession;
""")
        offsets.write_text("""
/// C-ABI mirror of `SiftSession` (`src/offsets.h`).
#[repr(C)]
struct SiftSession {
    id: u64,
    #[cfg(feature = "testing")]
    stats: u64,
    handle: u64,
    node: sift_pg_sys::pg::dlist_node,
    head: sift_pg_sys::pg::dlist_head,
}
fn use_session(session: *const SiftSession) {
    session.byte_add(16);
    session.byte_add(16);
}
""")
        baseline = root / "scripts/check/rust-offsets.baseline"
        baseline.parent.mkdir(parents=True, exist_ok=True)
        f, _, _ = run_check(root, use_cache=False)
        assert len(f) == 2 and all(x["kind"] == "fixed_offset" for x in f), f
        baseline.write_text(f"1\trust/crates/demo/src/offsets.rs\tSiftSession\t{f[0]['layout']}\tuse_session 16\n")
        f, _, _ = run_check(root, use_cache=False)
        assert len(f) == 1 and "handle moves" in f[0]["c"], f
        offsets.write_text(offsets.read_text().replace("stats: u64", "stats: [u64; 2]"))
        f, _, _ = run_check(root, use_cache=False)
        assert sorted(x["kind"] for x in f) == ["fixed_offset", "fixed_offset", "testing_layout"], f
        baseline.unlink()
        header.unlink()
        offsets.unlink()

        rs.write_text(
            'pub unsafe extern "C" fn demo_slot(x: u64) -> bool { true }\n'
            "pub const SIFT_FLAG_A: u32 = 1 << 6;\npub const SIFT_DEMO_TWO: u32 = 3;\n"
            "/// C-ABI mirror of `SiftDemoRec` (`src/demo.h`).\n#[repr(C)]\npub struct CSiftDemoRec { pub flags: u32, pub kind: u32, pub id: u64 }\n"
            "/// C-ABI mirror of `SiftSmall` (`src/demo.h`).\n#[repr(C)]\npub struct CSiftSmall { pub a: u64 }\n"
            "const _: () = assert!(core::mem::size_of::<CSiftDemoRec>() == 16);\n"
            "pg_leaf_calls! { slots u: u64 = [u_0]; slots b: bool = [b_0]; fn invoke(op, a: Args, err) match op; 1 => demo_leaf(u_0, b_0), }\n"
            'unsafe extern "C" {\n    fn demo_bad_argc(a: i32) -> i32;\n    fn demo_bad_width(x: i32);\n'
            "    fn demo_bad_ptr(r: CSiftDemoRec);\n    fn demo_bad_ret(x: i32) -> i32;\n"
            "    fn demo_bad_struct_sz(v: CSiftSmall);\n    #[link_name = \"demo_bad_sign\"] pub(super) safe fn read_sign(x: i32);\n}\n"
            "pg_request!(Read, demo_request, out value: u64);\n"
            "sift_pg_base::pg_status! { fn demo_status(x: i64); }\n"
            "sift_pg_base::pg_extern! { fn demo_direct(x: u64, err: *mut SiftErrBuf) -> SiftStatus; }\n", encoding="utf-8",
        )
        (root / "rust/crates/sift-pg-core/src").mkdir(parents=True)
        view = root / "rust/crates/sift-pg-core/src/lib.rs"
        view.write_text("#[repr(C)]\npub struct SiftWideView { pub n: u32, pub cols: [i16; 2] }\n", encoding="utf-8")
        f, _, _ = run_check(root, use_cache=False, check_sigs=True)
        got = {(x["kind"], x["symbol"]) for x in f}
        for want in (("sig_arg", "demo_slot (callback)"), ("sig_arg", "demo_leaf (import)"), ("const", "SIFT_FLAG_A"), ("const", "SIFT_DEMO_TWO"), ("struct_size", "CSiftDemoRec (C: SiftDemoRec)"),
                     ("struct_align", "CSiftDemoRec (C: SiftDemoRec)"), ("struct_offset", "CSiftDemoRec.id (C: SiftDemoRec.id)"),
                     ("field_size", "SiftWideView.cols (C: SiftWide.cols)"), ("assert_size", "CSiftDemoRec (C: SiftDemoRec)"), ("sig_argc", "demo_bad_argc (import)"),
                     ("sig_arg", "demo_request (import)"), ("sig_arg", "demo_status (import)"), ("sig_arg", "demo_direct (import)"),
                     ("sig_arg", "demo_bad_width (import)"), ("sig_arg", "demo_bad_ptr (import)"),
                     ("sig_ret", "demo_bad_ret (import)"), ("sig_arg", "demo_bad_struct_sz (import)"), ("sig_arg", "demo_bad_sign (import)")):
            assert want in got, f"missed {want}: {got}"
        view.unlink()

        allow_p = root / "rust-abi.allow"
        allow_p.write_text("const\trust/crates/demo/src/lib.rs\tSIFT_FLAG_A\ttest\nconst\trust/crates/demo/src/lib.rs\tSIFT_STALE\tstale\n", encoding="utf-8")
        rs.write_text("pub const SIFT_FLAG_A: u32 = 999;\n", encoding="utf-8")
        f, stale, _ = run_check(root, allow_path=allow_p, use_cache=False)
        assert not f and len(stale) == 1 and stale[0][2] == "SIFT_STALE", f"allowlist failed: {f} {stale}"

        (root / "src/umbrella.h").write_text('#pragma once\ntypedef int demo_int;\n#define DEMO_BASE 4\n#include "piece.h"\n', encoding="utf-8")
        (root / "src/piece.h").write_text(
            "#pragma once\n#define SIFT_PIECE_ROWS (DEMO_BASE * 2)\ntypedef struct SiftPiece { demo_int a; } SiftPiece;\n"
            "#ifdef SIFT_TESTING\nenum { SIFT_PIECE_TEST = 3 };\n#endif\n#ifdef SIFT_NEVER\n#define SIFT_PIECE_GONE 1\n#endif\n",
            encoding="utf-8",
        )
        (root / "src/user.c").write_text('typedef int unrelated;\n#include "late.h"\n#include "tail.h"\n', encoding="utf-8")
        (root / "src/late.h").write_text("#define LATE_BASE 5\n", encoding="utf-8")
        (root / "src/tail.h").write_text("#define SIFT_TAIL (LATE_BASE + 1)\n", encoding="utf-8")
        rs.write_text(
            "pub const SIFT_PIECE_ROWS: u32 = 8;\npub const SIFT_PIECE_TEST: u32 = 3;\npub const SIFT_TAIL: u32 = 6;\n"
            "/// C-ABI mirror of `SiftPiece` (`src/piece.h`).\n#[repr(C)]\npub struct CSiftPiece { pub a: i32 }\n", encoding="utf-8",
        )
        f, _, st = run_check(root, use_cache=False)
        assert not f and st["consts"] == 3 and st["structs"] == 1, f"include context failed: {f} {st}"

        rs.write_text("pub const SIFT_PIECE_ROWS: u32 = 9;\npub const SIFT_PIECE_GONE: u32 = 1;\n", encoding="utf-8")
        f, _, _ = run_check(root, use_cache=False)
        got = {(x["kind"], x["symbol"]) for x in f}
        assert got == {("const", "SIFT_PIECE_ROWS"), ("unprobed", "SIFT_PIECE_GONE")}, f"fragment drift failed: {got}"

        rs.write_text(
            "/// C-ABI mirror of `SiftSmall` (`src/demo.h`).\n#[repr(C)]\npub struct CSiftSmall { pub name: Option<&'static CStr> }\n", encoding="utf-8",
        )
        f, _, st = run_check(root, use_cache=False)
        assert not f and st["structs"] == 1, f"a reference with a length is two words: {f} {st}"

        (root / "src/objects.h").write_text(
            "typedef struct SiftObjects { void *shared[2], *raw[2], *output[2], *next; } SiftObjects;\n")
        rs.write_text("""
#[repr(C)]
struct Output(Option<core::ptr::NonNull<dyn Write>>);
/// C-ABI mirror of `SiftObjects` (`src/objects.h`).
#[repr(C)]
struct CSiftObjects {
    shared: &'static mut dyn Write,
    raw: *const dyn Read,
    output: Output,
    next: *mut u8,
}
""")
        f, _, st = run_check(root, use_cache=False)
        assert not f and st["structs"] == 1, f"trait object pointers must include the vtable: {f} {st}"

        rs.unlink()
        host_dir = root / "postgres"
        host_dir.mkdir()
        (host_dir / "demo_try.c").write_text(
            "static uint64\ndemo_try_fn_body(uint32 sig, void *fn, const uint64 *a)\n{\n\tswitch (sig)\n\t{\n"
            "\t\tcase 1: return ((bool (*) (void *, int)) fn)((void *) a[0], (int) a[1]);\n"
            "\t\tcase 2: return ((double (*) (double)) fn)(ap_u64_f64(a[0]));\n\t\tdefault: return 0;\n\t}\n}\n", encoding="utf-8",
        )
        (root / "src/tramp.h").write_text(
            "#include <stdbool.h>\nextern bool demo_takes(void *p, int n);\nextern double demo_share(double x);\n"
            "typedef struct SiftDemoOps { bool (*takes) (void *p, int n); } SiftDemoOps;\n", encoding="utf-8",
        )
        (root / "rust/crates/sift-ffi/src").mkdir(parents=True)
        calls = root / "rust/crates/sift-ffi/src/lib.rs"
        calls.write_text("fn f() { tfn(1, demo_takes as *mut c_void, &[p, u64::from(n < 0)]); }\n")
        calls = root / "rust/crates/sift-pg-agg-plan/src/lib.rs"
        calls.parent.mkdir(parents=True)
        calls.write_text("fn g() { tfn(2, demo_share as *mut c_void, &[x.to_bits()]); }\n")
        f, _, st = run_check(root, use_cache=False)
        assert not f and st["tramps"] == 2, f"clean trampolines failed: {f} {st}"

        for line, want in (
            ("tfn(1, demo_share as *mut c_void, &[p, n])", "arity"), ("tfn(2, demo_takes as *mut c_void, &[x.to_bits()])", "arity"),
            ("tfn(1, demo_takes as *mut c_void, &[p])", "2 arguments"), ("tfn(2, demo_share as *mut c_void, &[x as u64])", "to_bits"),
            ("tfn(9, demo_takes as *mut c_void, &[p, n])", "literal signature"), ("tfn(n, demo_takes as *mut c_void, &[p, n])", "literal signature"),
            ("tfn(1, opaque, &[p, n])", "unresolved"),
        ):
            calls.write_text(f"fn f() {{ {line}; }}\n")
            f, _, _ = run_check(root, use_cache=False)
            assert any(want in x["c"] + x["rust"] for x in f), f"missed {want}: {line}: {f}"

    print("rust-abi: selftest passed (consts, enums, structs, fixed offsets, testing layouts, asserts, allowlist, sig argc/width/sign/ptr/ret/struct-size, header context, unprobed, trampolines)")
    return 0
