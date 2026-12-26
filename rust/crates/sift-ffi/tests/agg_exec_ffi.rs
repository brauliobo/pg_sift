#![allow(clippy::unwrap_used, clippy::expect_used)]

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{HostBufFile, HostMemCtx, HostMemTracker, SiftErrBuf, SiftStatus};
use sift_pg_agg_plan::plan::expr::acc_wide::{
    SiftAggAcc, sift_rs_acc_wide_add, sift_rs_acc_wide_combine, sift_rs_acc_wide_overflow_err,
};
use sift_pg_agg_plan::plan::expr::calendar::{
    sift_rs_vcal_date_to_ts, sift_rs_vcal_date_trunc, sift_rs_vcal_extract, vcal_extract_scale,
};
use sift_pg_agg_plan::plan::group::distinct_tiered::{
    sift_rs_tiered_add_slow, sift_rs_tiered_bytes, sift_rs_tiered_create,
    sift_rs_tiered_drain_collect, sift_rs_tiered_drop, sift_tiered_finalize,
};
use sift_pg_agg_plan::plan::group::distinct_u64::{
    SiftDuPair, SiftDuStats, sift_du64_dedup_slice, sift_du64_rehash, sift_du64g_dedup_bucket,
    sift_du64g_rehash, sift_rs_du64_add, sift_rs_du64_bytes, sift_rs_du64_bytes_after,
    sift_rs_du64_count, sift_rs_du64_create, sift_rs_du64_drop, sift_rs_du64_iter_next,
};
use sift_pg_agg_plan::plan::group::du64_grouped::{
    sift_rs_du64g_add, sift_rs_du64g_add_batch, sift_rs_du64g_bytes, sift_rs_du64g_create,
    sift_rs_du64g_drop, sift_rs_du64g_groups_next, sift_rs_du64g_groups_prepare,
    sift_rs_du64g_pairs_next, sift_rs_du64g_pairs_prepare,
};
use sift_pg_agg_plan::plan::group::rawkey::{
    sift_rs_rawkeys_bytes, sift_rs_rawkeys_code, sift_rs_rawkeys_drop, sift_rs_rawkeys_new,
    sift_rs_rawkeys_presize, sift_rs_rawkeys_reset,
};
use sift_pg_agg_plan::plan::order::tdigest::{
    SiftTDigest, sift_tdigest_add, sift_tdigest_add_batch_f64, sift_tdigest_count,
    sift_tdigest_decode, sift_tdigest_disc, sift_tdigest_encode, sift_tdigest_encoded_size,
    sift_tdigest_free, sift_tdigest_init, sift_tdigest_merge, sift_tdigest_quantile,
};
use sift_pg_agg_plan::plan::order::tournament::{
    SiftTopNSchedTok, SiftTopNWinRow, SiftTournBound, SiftTournKey, SiftTournSpec, TOURN_STEP_SCAN,
    TOURN_STEP_STOP,
};
use sift_pg_agg_plan::plan::order::tournament_abi::{
    sift_rs_tourn_create, sift_rs_tourn_drop, sift_rs_tourn_finish, sift_rs_tourn_merge,
    sift_rs_tourn_next, sift_rs_tourn_offer, sift_rs_tourn_page_frontier, sift_rs_tourn_pop_step,
    sift_rs_tourn_push, sift_rs_tourn_rewind, sift_rs_tourn_stats, sift_rs_tourn_theta,
    sift_tourn_fits,
};
use sift_pg_agg_plan::plan::qual::adaptive::{
    SiftAdaptiveFilter, SiftConjunctInit, sift_afilt_dense, sift_afilt_granule_done,
    sift_afilt_init, sift_afilt_order, sift_afilt_record, sift_afilt_sample_cpu,
    sift_afilt_skipped, sift_cost_class_ns,
};

// ============================================================================
// Minimal C-host stubs for testing sift-ffi without PostgreSQL/SQLite
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_interrupt_pending() -> bool {
    false
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_check_interrupts(_err: *mut SiftErrBuf) -> SiftStatus {
    SiftStatus::Ok
}

/// # Safety
/// Test-only C-ABI allocator stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_alloc(
    _cx: *mut HostMemCtx,
    _tracker: *mut HostMemTracker,
    bytes: usize,
    align: usize,
    zero: bool,
    _err: *mut SiftErrBuf,
) -> *mut c_void {
    let a = align.max(16);
    let total = bytes.saturating_add(a);
    let layout = Layout::from_size_align(total, a).unwrap();
    // SAFETY: valid layout.
    let raw = unsafe {
        if zero {
            alloc_zeroed(layout)
        } else {
            alloc(layout)
        }
    };
    if raw.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: leading `a >= 16` bytes store `(total, a)`.
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe {
        let user = raw.add(a);
        ptr::write(user.sub(16).cast::<usize>(), total);
        ptr::write(user.sub(8).cast::<usize>(), a);
        user.cast()
    }
}

/// # Safety
/// Test-only C-ABI deallocator stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(ptr_raw: *mut c_void) {
    if ptr_raw.is_null() {
        return;
    }
    // SAFETY: `ptr_raw` came from `sift_host_alloc`.
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe {
        let user = ptr_raw.cast::<u8>();
        let total = ptr::read(user.sub(16).cast::<usize>());
        let a = ptr::read(user.sub(8).cast::<usize>());
        dealloc(user.sub(a), Layout::from_size_align(total, a).unwrap());
    }
}

struct MemBufFile {
    data: Vec<u8>,
    pos: usize,
}

/// # Safety
/// Test-only in-memory `HostBufFile` stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_buffile_create_temp(
    _inter_xact: bool,
    out: *mut *mut HostBufFile,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let f = Box::into_raw(Box::new(MemBufFile {
        data: Vec::new(),
        pos: 0,
    }));
    // SAFETY: `out` is writable.
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe { *out = f.cast() };
    SiftStatus::Ok
}

/// # Safety
/// Test-only `HostBufFile` write stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_buffile_write(
    f: *mut HostBufFile,
    data: *const u8,
    len: usize,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `f` came from `sift_host_buffile_create_temp` and `data` has `len` bytes.
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe {
        let mf = &mut *f.cast::<MemBufFile>();
        mf.data
            .extend_from_slice(core::slice::from_raw_parts(data, len));
    }
    SiftStatus::Ok
}

/// # Safety
/// Test-only `HostBufFile` read stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_buffile_read_exact(
    f: *mut HostBufFile,
    dst: *mut u8,
    len: usize,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `f` is valid and `dst` holds `len` bytes.
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe {
        let mf = &mut *f.cast::<MemBufFile>();
        if mf.pos + len > mf.data.len() {
            return SiftStatus::ErrCorruptData;
        }
        ptr::copy_nonoverlapping(mf.data.as_ptr().add(mf.pos), dst, len);
        mf.pos += len;
    }
    SiftStatus::Ok
}

/// # Safety
/// Test-only `HostBufFile` seek stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_buffile_seek(
    f: *mut HostBufFile,
    _fileno: i32,
    offset: i64,
    _whence: i32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `f` is valid.
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe { (*f.cast::<MemBufFile>()).pos = offset.max(0) as usize };
    SiftStatus::Ok
}

/// # Safety
/// Test-only `HostBufFile` close stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_buffile_close(f: *mut HostBufFile) {
    if !f.is_null() {
        // SAFETY: `f` came from `Box::into_raw`.
        // SAFETY: all pointers reference valid stack/owned buffers for this test call.
        unsafe { drop(Box::from_raw(f.cast::<MemBufFile>())) };
    }
}

// ============================================================================
// Tests
// ============================================================================

#[test]
fn test_acc_wide_and_overflow_ffi() {
    let mut a = SiftAggAcc::default();
    let mut b = SiftAggAcc::default();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe {
        assert_eq!(
            sift_rs_acc_wide_add(&mut a, 100, 0, 0, &mut eb),
            SiftStatus::Ok
        );
        assert_eq!(
            sift_rs_acc_wide_add(&mut b, 250, 0, 0, &mut eb),
            SiftStatus::Ok
        );
        assert_eq!(
            sift_rs_acc_wide_combine(&mut a, &b, &mut eb),
            SiftStatus::Ok
        );
        assert_eq!(a.v0, 350);
        assert_eq!(sift_rs_acc_wide_overflow_err(&mut eb), SiftStatus::ErrRange);
    }
    assert!(eb.msg_str().contains("out of the range"));
    assert!(eb.hint_str().contains("sift.enable_agg"));
}

#[test]
fn test_filter_adapt_ffi() {
    assert_eq!(sift_cost_class_ns(0), 0.1);
    assert_eq!(sift_cost_class_ns(8), 15.0);

    let init = [
        SiftConjunctInit {
            col: 1,
            barrier_group: 0,
            pass_prior: 0.9,
            cpu_ns_row: 3.0,
            io_bytes_row: 8.0,
        },
        SiftConjunctInit {
            col: 2,
            barrier_group: 0,
            pass_prior: 0.1,
            cpu_ns_row: 1.0,
            io_bytes_row: 4.0,
        },
        SiftConjunctInit {
            col: 3,
            barrier_group: 1,
            pass_prior: 0.05,
            cpu_ns_row: 0.5,
            io_bytes_row: 1.0,
        },
    ];
    let mut af = MaybeUninit::<SiftAdaptiveFilter>::zeroed();
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe {
        sift_afilt_init(af.as_mut_ptr(), init.as_ptr(), 3, false);
        let af = af.assume_init_mut();
        assert!(sift_afilt_sample_cpu(af));
        assert!(sift_afilt_dense(af));
        let ord = core::slice::from_raw_parts(sift_afilt_order(af), 3);
        // Slot 1 beats slot 0 within non-raising segment [0..2); barrier slot 2 stays fixed at index 2.
        assert_eq!(ord, &[1, 0, 2]);
        for _ in 0..8 {
            sift_afilt_record(af, 0, 1000, 10, 500.0, 1024, 1000);
            sift_afilt_record(af, 1, 1000, 900, 2000.0, 4096, 1000);
            sift_afilt_skipped(af, 2);
            sift_afilt_granule_done(af, true);
        }
        let ord2 = core::slice::from_raw_parts(sift_afilt_order(af), 3);
        assert_eq!(ord2, &[0, 1, 2]);
        sift_host_free(af.order.cast());
        sift_host_free(af.st.cast());
    }
}

#[test]
fn test_tdigest_ffi_roundtrip() {
    let mut td1 = MaybeUninit::<SiftTDigest>::zeroed();
    let mut td2 = MaybeUninit::<SiftTDigest>::zeroed();
    let mut td3 = MaybeUninit::<SiftTDigest>::zeroed();
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe {
        sift_tdigest_init(td1.as_mut_ptr(), ptr::null_mut(), 100.0);
        sift_tdigest_init(td2.as_mut_ptr(), ptr::null_mut(), 100.0);
        sift_tdigest_init(td3.as_mut_ptr(), ptr::null_mut(), 100.0);
        let td1 = td1.assume_init_mut();
        let td2 = td2.assume_init_mut();
        let td3 = td3.assume_init_mut();

        for i in 1..=500 {
            sift_tdigest_add(td1, f64::from(i));
        }
        let batch: Vec<f64> = (501..=1000).map(f64::from).collect();
        sift_tdigest_add_batch_f64(td2, batch.as_ptr(), ptr::null(), batch.len() as u16);
        sift_tdigest_merge(td1, td2);
        assert_eq!(sift_tdigest_count(td1), 1000);
        let p50 = sift_tdigest_quantile(td1, 0.5);
        assert!((p50 - 500.5).abs() < 15.0, "p50={p50}");
        let d50 = sift_tdigest_disc(td1, 0.5);
        assert!((d50 - 500.0).abs() < 20.0, "d50={d50}");

        let need = sift_tdigest_encoded_size(td1);
        let mut wire = vec![0u8; need];
        assert_eq!(
            sift_tdigest_encode(td1, wire.as_mut_ptr(), wire.len()),
            need
        );
        assert!(sift_tdigest_decode(td3, wire.as_ptr(), wire.len()));
        assert_eq!(sift_tdigest_count(td3), 1000);
        assert!((sift_tdigest_quantile(td3, 0.5) - p50).abs() < 1e-9);

        sift_tdigest_free(td1);
        sift_tdigest_free(td2);
        sift_tdigest_free(td3);
    }
}

#[test]
fn test_calendar_ffi() {
    assert_eq!(vcal_extract_scale(9, false), 6);
    assert_eq!(vcal_extract_scale(0, false), 0);

    let dates = [0i32, 366, i32::MAX]; // 2000-01-01, 2001-01-01, +inf
    let mut ts = [0i64; 3];
    let chk = [0b111u64];
    let mut special = [0u64];
    let mut years = [0i64; 3];
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe {
        assert_eq!(
            sift_rs_vcal_date_to_ts(
                ts.as_mut_ptr(),
                dates.as_ptr(),
                3,
                ptr::null(),
                ptr::null(),
                0,
                chk.as_ptr()
            ),
            -1
        );
        assert_eq!(ts[0], 0);
        assert_eq!(ts[2], i64::MAX);
        // In-place date_trunc(YEAR) (unit = 7)
        ts[0] = 86_400_000_000 * 45; // 2000-02-15
        assert_eq!(
            sift_rs_vcal_date_trunc(
                ts.as_mut_ptr(),
                ts.as_ptr(),
                3,
                7,
                ptr::null(),
                ptr::null(),
                0,
                chk.as_ptr()
            ),
            -1
        );
        assert_eq!(ts[0], 0); // 2000-01-01
        sift_rs_vcal_extract(
            years.as_mut_ptr().cast(),
            dates.as_ptr().cast(),
            true,
            3,
            0,
            ptr::null(),
            ptr::null(),
            0,
            chk.as_ptr(),
            special.as_mut_ptr(),
        );
        assert_eq!(years, [2000, 2001, i64::MAX]);
    }
}

#[test]
fn test_distinct_u64_du64g_tiered_and_rawkey_ffi() {
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe {
        // Pure slice helpers
        let mut tab = [0u64; 32];
        let vals = [10u64, 20, 10, 30, 0, 20];
        assert_eq!(
            sift_du64_dedup_slice(tab.as_mut_ptr(), 32, vals.as_ptr(), 6),
            3
        );
        let mut dst = [0u64; 64];
        sift_du64_rehash(dst.as_mut_ptr(), 64, tab.as_ptr(), 32);

        let mut ptab = [SiftDuPair::default(); 32];
        let mut pairs = [
            SiftDuPair {
                val: 7,
                gid1: 1,
                h32: 3,
            },
            SiftDuPair {
                val: 7,
                gid1: 1,
                h32: 3,
            },
            SiftDuPair {
                val: 8,
                gid1: 2,
                h32: 5,
            },
        ];
        assert_eq!(
            sift_du64g_dedup_bucket(ptab.as_mut_ptr(), 32, pairs.as_mut_ptr(), 3),
            2
        );
        let mut pdst = [SiftDuPair::default(); 64];
        sift_du64g_rehash(pdst.as_mut_ptr(), 64, ptab.as_ptr(), 32);

        // Ungrouped SiftRsDistinctU64
        let du = sift_rs_du64_create(65_536);
        assert_eq!(sift_rs_du64_add(du, vals.as_ptr(), 6), 6);
        assert_eq!(sift_rs_du64_count(du), 4); // 0, 10, 20, 30
        assert!(sift_rs_du64_bytes(du) > 0);
        assert!(sift_rs_du64_bytes_after(du, 4) >= sift_rs_du64_bytes(du));
        let (mut cur, mut v, mut seen) = (0u64, 0u64, 0usize);
        while sift_rs_du64_iter_next(du, &mut cur, &mut v) {
            seen += 1;
        }
        assert_eq!(seen, 4);
        sift_rs_du64_drop(du.cast());

        // Grouped SiftRsDu64G with radix transition
        let mut st = SiftDuStats::default();
        let mut eb = SiftErrBuf::zeroed();
        let dg = sift_rs_du64g_create(1024 * 1024, 64);
        let gids: Vec<u32> = (0..300).map(|i| i % 5).collect();
        let vs: Vec<u64> = (0..300u32).map(|i| u64::from(i / 2)).collect();
        let mut done = 0u32;
        assert_eq!(
            sift_rs_du64g_add_batch(
                dg,
                gids.as_ptr(),
                vs.as_ptr(),
                300,
                &mut st,
                &mut done,
                &mut eb
            ),
            SiftStatus::Ok
        );
        assert_eq!(done, 300);
        assert!(sift_rs_du64g_add(dg, 0, 9999, &mut st));
        assert!(sift_rs_du64g_bytes(dg) > 0);
        assert_eq!(
            sift_rs_du64g_groups_prepare(dg, u64::from(u32::MAX), &mut st, &mut eb),
            SiftStatus::Ok
        );
        let (mut gcur, mut gid, mut cnt, mut total_cnt) = (0u64, 0u32, 0u64, 0u64);
        while sift_rs_du64g_groups_next(dg, &mut gcur, &mut gid, &mut cnt) {
            total_cnt += cnt;
        }
        assert!(total_cnt > 100);
        assert_eq!(
            sift_rs_du64g_pairs_prepare(dg, u64::from(u32::MAX), &mut st, &mut eb),
            SiftStatus::Ok
        );
        let (mut pcur, mut pcnt) = (0u64, 0u64);
        while sift_rs_du64g_pairs_next(dg, &mut pcur, &mut gid, &mut v) {
            pcnt += 1;
        }
        assert_eq!(pcnt, total_cnt);
        sift_rs_du64g_drop(dg.cast());

        // Tiered distinct (Inline -> Slab -> Bitset -> Drain -> Finalize)
        let ts = sift_rs_tiered_create(1024 * 1024);
        let mut acc = SiftAggAcc {
            n: (1 | (3 << 4)), // SIFT_TIER_INLINE, cnt=3
            v0: 100,
            v1: 101,
            aux: 102,
        };
        for x in 103..150u64 {
            assert_eq!(
                sift_rs_tiered_add_slow(
                    ts,
                    ptr::null_mut(),
                    1024 * 1024,
                    &mut acc,
                    0,
                    x,
                    ptr::null_mut()
                ),
                1
            );
        }
        assert!(sift_rs_tiered_bytes(ts) > 0);
        let mut drained = [0u64; 128];
        let nd = sift_rs_tiered_drain_collect(ts, &mut acc, drained.as_mut_ptr(), 128);
        assert_eq!(nd, 50);
        sift_tiered_finalize(&mut acc);
        assert_eq!(acc.v0, 0);
        sift_rs_tiered_drop(ts.cast());

        // RawKeys
        let rk = sift_rs_rawkeys_new();
        sift_rs_rawkeys_presize(rk, 128);
        let mut c1: *mut u32 = ptr::null_mut();
        let mut c2: *mut u32 = ptr::null_mut();
        assert_eq!(
            sift_rs_rawkeys_code(rk, b"short".as_ptr().cast(), 5, &mut c1, &mut eb),
            SiftStatus::Ok
        );
        *c1 = 42;
        assert_eq!(
            sift_rs_rawkeys_code(rk, b"short".as_ptr().cast(), 5, &mut c2, &mut eb),
            SiftStatus::Ok
        );
        assert_eq!(*c2, 42);
        assert_eq!(
            sift_rs_rawkeys_code(
                rk,
                b"a_longer_key_in_arena".as_ptr().cast(),
                21,
                &mut c1,
                &mut eb
            ),
            SiftStatus::Ok
        );
        *c1 = 99;
        assert!(sift_rs_rawkeys_bytes(rk) > 0);
        sift_rs_rawkeys_reset(rk);
        sift_rs_rawkeys_drop(rk.cast());
    }
}

#[test]
fn test_topn_tournament_ffi() {
    assert!(sift_tourn_fits(100, 1024 * 1024));
    let spec = SiftTournSpec {
        nkeys: 1,
        keys: [
            SiftTournKey {
                desc: false,
                nulls_first: false,
            },
            SiftTournKey::default(),
            SiftTournKey::default(),
            SiftTournKey::default(),
        ],
        offset: 1,
        limit: 2,
        with_ties: true,
    };
    let mut eb = SiftErrBuf::zeroed();
    let mut t1 = ptr::null_mut();
    let mut t2 = ptr::null_mut();
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe {
        assert_eq!(
            sift_rs_tourn_create(&spec, 4096, &mut t1, &mut eb),
            SiftStatus::Ok
        );
        assert_eq!(
            sift_rs_tourn_create(&spec, 4096, &mut t2, &mut eb),
            SiftStatus::Ok
        );
        assert_eq!(sift_rs_tourn_page_frontier(t1, 16, &mut eb), SiftStatus::Ok);

        let b = SiftTournBound {
            known: true,
            has_null: false,
            all_null: false,
            min: 1,
            max: 100,
        };
        let (mut acc, mut toks) = (false, 0u32);
        assert_eq!(
            sift_rs_tourn_push(
                t1,
                3,
                0,
                0,
                0,
                &b,
                ptr::null(),
                0,
                &mut acc,
                &mut toks,
                &mut eb
            ),
            SiftStatus::Ok
        );
        assert!(acc && toks > 0);
        let mut tok = SiftTopNSchedTok::default();
        let mut sb = 0u32;
        assert_eq!(
            sift_rs_tourn_pop_step(t1, 0, &mut tok, &mut sb),
            TOURN_STEP_SCAN
        );
        assert_eq!(
            sift_rs_tourn_pop_step(t1, 0, &mut tok, &mut sb),
            TOURN_STEP_STOP
        );

        for (tid, k) in [(1, 50), (2, 10), (3, 30), (4, 30), (5, 20)] {
            let row = SiftTopNWinRow {
                key: [k, 0, 0, 0],
                tid,
                ..SiftTopNWinRow::default()
            };
            let (mut a, mut th, mut wa) = (false, 0u64, false);
            assert_eq!(
                sift_rs_tourn_offer(t1, &row, &mut a, &mut th, &mut wa, &mut eb),
                SiftStatus::Ok
            );
        }
        let mut th = 0u64;
        assert_eq!(
            sift_rs_tourn_merge(t2, t1, &mut th, &mut eb),
            SiftStatus::Ok
        );
        let (mut k0, mut n0) = (0i64, false);
        assert!(sift_rs_tourn_theta(t2, &mut k0, &mut n0));
        assert_eq!(k0, 30);

        assert_eq!(sift_rs_tourn_finish(t2, &mut eb), SiftStatus::Ok);
        let mut out = Vec::new();
        let mut row = SiftTopNWinRow::default();
        let mut has = false;
        while sift_rs_tourn_next(t2, &mut row, &mut has, &mut eb).is_ok() && has {
            out.push(row.key[0]);
        }
        // Sorted keys: 10, 20, 30, 30 -> offset 1 yields 20, 30, 30 (with ties)
        assert_eq!(out, vec![20, 30, 30]);
        assert_eq!(sift_rs_tourn_rewind(t2, 0, &mut eb), SiftStatus::Ok);
        assert!(!sift_rs_tourn_stats(t2).is_null());
        sift_rs_tourn_drop(t1.cast());
        sift_rs_tourn_drop(t2.cast());
    }
}
