use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;

#[unsafe(no_mangle)]
static CurrentMemoryContext: usize = 0;

#[unsafe(no_mangle)]
unsafe extern "C" fn sift_pwt_try_call(
    f: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the bridge passes its callback with the corresponding context.
    unsafe { f(arg) };
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
extern "C" fn MemoryContextAllocAligned(_: *mut c_void, _: usize, _: usize, _: i32) -> *mut c_void {
    panic!("worker arena exhausted")
}

#[unsafe(no_mangle)]
extern "C" fn MemoryContextAllocExtended(_: *mut c_void, _: usize, _: i32) -> *mut c_void {
    panic!("worker arena exhausted")
}

#[unsafe(no_mangle)]
extern "C" fn repalloc_huge(_: *mut c_void, _: usize) -> *mut c_void {
    panic!("worker arena exhausted")
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_limit_get(_name: *const c_char, def: i64) -> i64 {
    def
}

/// # Safety
/// Test-only no-op free stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(_ptr: *mut c_void) {}

use sift_pg_agg_exec::distinct::dict_seen::{
    CSiftDictSrc, sift_dictseen_fits, sift_rs_dictseen_batch, sift_rs_dictseen_count,
    sift_rs_dictseen_create, sift_rs_dictseen_drain, sift_rs_dictseen_drop, sift_rs_dictseen_exact,
    sift_rs_dictseen_next_emit,
};
use sift_pg_agg_exec::distinct::key::{
    sift_distinct_f64_bits, sift_distinct_type_ok, sift_dkey_datum_type,
};
use sift_pg_agg_exec::f2::bridge_stream::sift_f2_tid_range_excludes;
use sift_pg_agg_exec::f2::prefetch::{sift_pf_survivor_spans, sift_pf_window_wanted};
use sift_pg_agg_exec::group::cmp::{
    CSiftArena, CSiftCompact, cmp_bytes, cmp_init, cmp_intern_h, cmp_layout,
};
use sift_pg_agg_exec::hash::table::{sift_hash_bytes, sift_ht_match16, sift_ht_match16_scalar};
use sift_pg_agg_exec::par::keytab::{
    CSiftKeyShape, CSiftKeyTab, CSiftTabKey, sift_key_hash, sift_keytab_init,
    sift_keytab_intern_hashed,
};
use sift_pg_agg_exec::par::plan::{CSiftAggParInput, sift_agg_par_choose_strategy};
use sift_pg_agg_exec::scan::gather::{sift_gather_width, sift_vec_gather};
use sift_pg_agg_exec::{CSiftVec, SVEC_BOOL, SVEC_I32, SVEC_I64, SVEC_NUM128, SVEC_NUM256};
use sift_vec::VEC_WORDS;

#[test]
fn gather_width_and_rows() {
    assert_eq!(sift_gather_width(SVEC_BOOL), 1);
    assert_eq!(sift_gather_width(SVEC_I32), 4);
    assert_eq!(sift_gather_width(SVEC_I64), 8);
    assert_eq!(sift_gather_width(SVEC_NUM128), 16);
    assert_eq!(sift_gather_width(SVEC_NUM256), 32);

    let mut src_vals = [10i64, 20, 30, 40];
    let src = CSiftVec {
        data: src_vals.as_mut_ptr().cast(),
        valid: ptr::null_mut(),
        sel: ptr::null_mut(),
        len: 4,
        all_valid: true,
        dense: true,
        r#type: SVEC_I64,
        scale: 0,
        dict: ptr::null(),
        nan: ptr::null(),
        typid: 20,
        typlen: 8,
        typbyval: true,
    };
    let idx = [3u32, u32::MAX, 1, 0];
    let mut out_vals = [0i64; 4];
    let mut out_valid = [0u64; VEC_WORDS];
    let mut out = src;
    // SAFETY: all buffers are stack-allocated and valid for 4 elements.
    unsafe {
        sift_vec_gather(
            &mut out,
            out_valid.as_mut_ptr(),
            out_vals.as_mut_ptr().cast(),
            &src,
            idx.as_ptr(),
            4,
        );
    }
    assert_eq!(out_vals, [40, 0, 20, 10]);
    assert_eq!(out_valid[0], 0b1101);
    assert_eq!(out.len, 4);
}

#[test]
fn dictseen_pull_emit_cycle() {
    let off = [0u32, 3, 6, 9];
    let bytes = b"fooBarBaz";
    let src = CSiftDictSrc {
        gen_id: 7,
        n: 3,
        off: off.as_ptr(),
        bytes: bytes.as_ptr().cast::<c_char>(),
    };
    // SAFETY: `src` points to valid static dictionary slices.
    assert!(unsafe { sift_dictseen_fits(&src) });

    let d = sift_rs_dictseen_create(1024 * 1024);
    let codes = [0u32, 2, 0, 1];
    let take = [0b1011u64]; // rows 0, 1, 3 -> codes 0, 2, 1
    // SAFETY: `d` is live and all slices match `n_raw = 4`.
    assert!(unsafe {
        sift_rs_dictseen_batch(d, &src, codes.as_ptr(), take.as_ptr(), ptr::null(), 4)
    });

    let mut cnt = 0u64;
    // SAFETY: `d` and `cnt` are valid.
    assert!(unsafe { sift_rs_dictseen_exact(d, &mut cnt) });
    assert_eq!(cnt, 3);
    // SAFETY: `d` is valid.
    assert_eq!(unsafe { sift_rs_dictseen_count(d) }, 3);

    // SAFETY: drains all 3 resident strings into pull queue.
    unsafe { sift_rs_dictseen_drain(d) };
    let mut drained = Vec::new();
    let mut p = ptr::null();
    let mut len = 0u32;
    // SAFETY: pulls every emitted string from `d`.
    while unsafe { sift_rs_dictseen_next_emit(d, &mut p, &mut len) } {
        // SAFETY: `p` is valid for `len` bytes while queue has not been reset.
        let s = unsafe { core::slice::from_raw_parts(p, len as usize) };
        drained.push(s.to_vec());
    }
    drained.sort();
    assert_eq!(
        drained,
        vec![b"Bar".to_vec(), b"Baz".to_vec(), b"foo".to_vec()]
    );
    // SAFETY: drops `d` once.
    unsafe { sift_rs_dictseen_drop(d.cast()) };
}

#[test]
fn ht_match16_and_distinct_helpers() {
    let ctrl = [
        0u8, 0x85, 0x80, 0x85, 0, 0, 0, 0, 0x85, 0, 0, 0, 0, 0, 0, 0xFF,
    ];
    // SAFETY: `ctrl` has 16 readable bytes.
    let s = unsafe { sift_ht_match16_scalar(ctrl.as_ptr(), 0x85) };
    // SAFETY: `ctrl` has 16 readable bytes.
    let f = unsafe { sift_ht_match16(ctrl.as_ptr(), 0x85) };
    assert_eq!(s, 0b0000_0001_0000_1010);
    assert_eq!(f, s);
    // SAFETY: hashes static bytes.
    let h1 = unsafe { sift_hash_bytes(b"hello".as_ptr().cast(), 5) };
    // SAFETY: hashes identical bytes deterministically.
    let h2 = unsafe { sift_hash_bytes(b"hello".as_ptr().cast(), 5) };
    assert_eq!(h1, h2);

    assert!(sift_distinct_type_ok(23));
    assert!(!sift_distinct_type_ok(999_999));
    assert!(sift_dkey_datum_type(1700));
    assert!(!sift_dkey_datum_type(23));
    assert_eq!(sift_distinct_f64_bits(-0.0), 0);
    assert_eq!(sift_distinct_f64_bits(f64::NAN), 0x7FF8_0000_0000_0000);
}

#[test]
fn arena_compact_and_keytab() {
    let mut backing = vec![0u8; 64 * 1024 + 64];
    let align_off = backing.as_ptr().align_offset(64);
    let mut arena = CSiftArena {
        // SAFETY: `align_off < 64`, leaving 64 KiB aligned to 64.
        base: unsafe { backing.as_mut_ptr().add(align_off) },
        cap: 64 * 1024,
        used: 0,
        high_water: 0,
    };

    // Test `SiftCompact` in arena mode.
    // SAFETY: zero-initialized `CSiftCompact` with valid arena.
    let mut cmp: CSiftCompact = FromZeros::new_zeroed();
    cmp.arena = &mut arena;
    cmp.kw = 1;
    cmp.strk = -1;
    cmp.nsum = 1;
    // SAFETY: `cmp` is valid.
    assert!(cmp_layout(&mut cmp, false, 32));
    // SAFETY: `cmp` is valid.
    assert!(unsafe { cmp_init(&mut cmp, 64) });
    // SAFETY: `cmp` is valid.
    assert!(cmp_bytes(&cmp) > 0);
    // SAFETY: interns two strings into arena-backed compact table.
    let id0 = unsafe { cmp_intern_h(&mut cmp, 0x1111, b"alpha".as_ptr().cast(), 5) };
    // SAFETY: re-interns same string.
    let id0_dup = unsafe { cmp_intern_h(&mut cmp, 0x1111, b"alpha".as_ptr().cast(), 5) };
    assert_eq!(id0, 0);
    assert_eq!(id0_dup, 0);

    // Test `SiftKeyTab` in arena mode.
    let sh = CSiftKeyShape {
        kw: 1,
        str_col: true,
        npay: 2,
    };
    // SAFETY: zeroed `CSiftKeyTab`.
    let mut kt: CSiftKeyTab = FromZeros::new_zeroed();
    // SAFETY: initializes `kt` in `arena`.
    assert!(unsafe { sift_keytab_init(&mut kt, &mut arena, sh, false) });
    let w = [42u64];
    // SAFETY: hashes `(42, "abc")`.
    let h = unsafe { sift_key_hash(&sh, w.as_ptr(), b"abc".as_ptr(), 3) };
    let k = CSiftTabKey {
        h,
        w: w.as_ptr(),
        p: b"abc".as_ptr(),
        len: 3,
    };
    // SAFETY: interns key twice and checks same ID.
    let a = unsafe { sift_keytab_intern_hashed(&mut kt, &k) };
    // SAFETY: second intern returns existing ID.
    let b = unsafe { sift_keytab_intern_hashed(&mut kt, &k) };
    assert_eq!(a, 0);
    assert_eq!(b, 0);
}

#[test]
fn par_plan_prefetch_and_bridge() {
    let inp = CSiftAggParInput {
        parallel_scan: true,
        has_rls: false,
        hazard: ptr::null(),
        exact_float: false,
        float_sum_avg: false,
        has_distinct: false,
        force: true,
        max_workers: 4,
        nkeys: 1,
        nsets: 0,
        _pad0: [0; 8],
        est_rows: 1_000_000.0,
        granule_workers: 8.0,
        est_groups: 100.0,
        state_bytes: 64.0,
        hash_limit: 64.0 * 1024.0 * 1024.0,
        cost_workers: None,
        cost_arg: ptr::null_mut(),
    };
    let mut nw = 0;
    let mut why = ptr::null();
    // SAFETY: `inp`, `nw`, and `why` are valid.
    let strat = unsafe { sift_agg_par_choose_strategy(&inp, &mut nw, &mut why) };
    assert_eq!(strat, 1); // SAGG_P_TWO_STAGE
    assert_eq!(nw, 4);
    assert!(why.is_null());

    let skipped = [false, false, true, false, false, false];
    let mut spans = [[0u32; 2]; 4];
    // SAFETY: `skipped` and `spans` are valid stack arrays.
    let ns = unsafe {
        sift_pf_survivor_spans(opt_slice(skipped.as_ptr(), 6), 10, 6, spans.as_mut_ptr())
    };
    assert_eq!(ns, 2);
    assert_eq!(spans[0], [10, 12]);
    assert_eq!(spans[1], [13, 16]);
    assert!(sift_pf_window_wanted(0, false));
    assert!(!sift_pf_window_wanted(1, false));
    assert!(sift_pf_window_wanted(1, true));

    assert!(sift_f2_tid_range_excludes(
        10 << 16,
        20 << 16,
        false,
        1 << 16,
        5 << 16
    ));
    assert!(!sift_f2_tid_range_excludes(
        10 << 16,
        20 << 16,
        false,
        12 << 16,
        15 << 16
    ));
}

#[test]
fn pgk_put_to_writes_all_64_radix_partitions_without_corrupting_fill() {
    use sift_pg_agg_exec::par::group_key::{
        CSiftParGroupRow, CSiftParGroupSpec, CSiftStrRef, pgk_put_to,
    };
    use sift_pg_runtime::runtime::shm_par::{CRadixOut, CShmArena, sift_radix_init};

    let mut slab = vec![0u8; 512 * 1024];
    let mut arena = CShmArena {
        base: slab.as_mut_ptr(),
        cap: slab.len(),
        used: 0,
        high_water: 0,
    };
    let mut rout: CRadixOut = FromZeros::new_zeroed();
    let spec = CSiftParGroupSpec {
        nk: 1,
        strs: 0,
        nsum: 1,
        float_sums: 0,
        avg_sums: 0,
        wide_sums: 0,
        min_i64: 0,
        max_i64: 0,
        min_f64: 0,
        max_f64: 0,
        key1_u32: false,
        str_nulls_last: false,
        has_knulls: false,
        topk: 0,
        order: 0,
        desc: false,
    };
    // SAFETY: `arena` and `rout` are valid writable structs backed by `slab`.
    unsafe {
        sift_radix_init(&raw mut rout, &mut arena);
        let o = &raw mut rout;
        for p in 0..64u32 {
            let mut row = CSiftParGroupRow {
                key: [0; 33],
                str_vals: [CSiftStrRef {
                    p: ptr::null(),
                    len: u32::MAX,
                }; 32],
                count: 1,
                sum: [0; 64],
            };
            row.key[0] = u64::from(p) + 100;
            row.sum[0] = u64::from(p) * 10;
            assert!(pgk_put_to(&spec, o.cast(), p, true, &row));
            assert!(pgk_put_to(&spec, o.cast(), p, true, &row));
            assert!(pgk_put_to(&spec, o.cast(), p, true, &row));
        }
        for p in 0..64usize {
            assert_eq!((*o).st[p].nrec, 3);
            assert!(usize::from((*o).fill[p]) <= 64);
        }
    }
}
