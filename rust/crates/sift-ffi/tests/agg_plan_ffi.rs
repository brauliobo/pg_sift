#![allow(dead_code, unused_imports)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use core::ffi::{CStr, c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{HostBufFile, HostMemCtx, HostMemTracker, SiftErrBuf, SiftStatus};
use sift_pg_agg_plan::plan::cost::model::{
    SiftCardEst, SiftCardMcv, SiftCardPartition, SiftCardPred, SiftCardQuery, SiftCardScopeRoot,
    SiftCardStatsView, SiftCardZone, SiftColCardStats, SiftCostInputs, SiftRsInterval,
    SiftRsPbCostParams, SiftSampleGranule, sift_card_mean, sift_card_ndv, sift_card_ndv_multi,
    sift_card_scope_rows, sift_rs_agg_choose_workers, sift_rs_agg_cold_share,
    sift_rs_agg_estimate_cost, sift_rs_card_estimate, sift_rs_card_sample_kept,
    sift_rs_range_join_merge_intervals, sift_rs_range_join_sample_share,
};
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
use sift_pg_agg_plan::plan::hybrid::chooser::{
    SiftHybridCosts, SiftHybridEst, sift_hybrid_beats, sift_hybrid_choose, sift_hybrid_dir_name,
    sift_hybrid_pick,
};
use sift_pg_agg_plan::plan::ir::shape_refuse::{
    SiftAsofShape, SiftAsofSpec, SiftDateBin, SiftDateBinShape, SiftInterval16, SiftJoinShape,
    SiftWinShape, SiftWinShapeFunc, sift_agg_refusal_row, sift_rs_freg_add, sift_rs_freg_count,
    sift_rs_freg_create, sift_rs_freg_drop, sift_rs_freg_truncate, sift_rs_refuse_candidate_label,
    sift_shape_asof, sift_shape_build_bytes, sift_shape_datebin, sift_shape_join, sift_shape_winx,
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
use sift_pg_agg_plan::plan::scope::options::{
    SiftRsScopeSpecView, sift_rs_scope_parse, sift_rs_scope_parsed_col, sift_rs_scope_parsed_drop,
    sift_rs_scope_parsed_get, sift_rs_scope_parsed_len,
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

#[test]
fn test_cost_card_hybrid_scope_shape_refuse_and_planner_bridge() {
    let params = SiftRsPbCostParams {
        seq_page_cost: 1.0,
        random_page_cost: 4.0,
        cpu_tuple_cost: 0.01,
        cpu_index_tuple_cost: 0.005,
        cpu_operator_cost: 0.0025,
        parallel_setup_cost: 1000.0,
        parallel_tuple_cost: 0.1,
        effective_cache_pages: 524_288.0,
        shared_buffers_pages: 16_384.0,
        work_mem_bytes: 4 * 1024 * 1024,
        hash_mem_bytes: 8 * 1024 * 1024,
        max_parallel_workers: 4,
        granule_rows: 8192,
    };
    let cin = SiftCostInputs {
        g_eff: 100.0,
        b_dec: 16_000_000.0,
        b_io: 4_000_000.0,
        n_groups: 50.0,
        f_join: 1.0,
        r_bw_cpu: 12.0,
        f_cold: 0.0,
        n_ship: 0.0,
        qual_row: 0.0,
    };
    // SAFETY: all pointers reference valid stack/owned buffers for this test call.
    unsafe {
        assert_eq!(sift_rs_agg_cold_share(1000.0, &params), 0.0);
        let (mut st, mut tot) = (0.0, 0.0);
        sift_rs_agg_estimate_cost(&cin, &params, 0.5, false, false, 10.0, 0, &mut st, &mut tot);
        assert!(tot > st && st > 10.0);
        let _w = sift_rs_agg_choose_workers(
            &cin, &params, 0.5, false, false, 10.0, 4, &mut st, &mut tot,
        );

        // Cardinality & range-join
        let cs = SiftColCardStats {
            col: 0,
            flags: 0x0003, // HAS_RANGE | HAS_NDV
            n_hist: 0,
            n_mcv: 0,
            pad: [0; 2],
            total_rows: 10_000,
            null_rows: 0,
            key_present_rows: 0,
            unheld_rows: 0,
            ndv_est: 100.0,
            avg_comp_bytes_row: 2.0,
            avg_dec_bytes_row: 8.0,
            zone_overlap_ratio: 0.1,
            zone_monotonicity: 0.9,
            min_i64: 1,
            max_i64: 100,
            skip_cover: 0.0,
            skip_keys: 0.0,
            mean: 0.0,
            hist_bounds: [0; 17],
            mcvs: [SiftCardMcv::default(); 16],
        };
        assert_eq!(sift_card_mean(&cs), 50.5);
        assert!(sift_card_ndv(100.0, 10_000.0, 500.0) > 50.0);
        let ds = [10.0, 20.0];
        assert!(sift_card_ndv_multi(ds.as_ptr(), 2, 1000.0, 0.0) > 20.0);

        let parts = [SiftCardPartition {
            rows: 10_000,
            lo: 1,
            hi: 100,
        }];
        let sample = [SiftSampleGranule {
            part_idx: 0,
            nrows: 1000,
            pad: 0,
            weight: 10.0,
            pad2: 0,
            tid_min: 0,
            tid_max: 0,
        }];
        let zones = [SiftCardZone {
            min: 1,
            max: 100,
            nnull: 0,
            flags: 0,
        }];
        let roots = [SiftCardScopeRoot { key: 7, nrows: 123 }];
        let sv = SiftCardStatsView {
            total_live_rows: 10_000,
            total_granules: 10,
            total_bytes: 20_000,
            ncols: 1,
            nparts: 1,
            nfiles: 1,
            n_sample: 1,
            has_l0: false,
            rows_from_pg: false,
            cols: &cs,
            parts: parts.as_ptr(),
            sample: sample.as_ptr(),
            sample_zones: zones.as_ptr(),
            col_zones: ptr::null(),
            ensure_col: None,
            scope: roots.as_ptr(),
            n_scope: 1,
            scope_total_rows: 123,
            joints: ptr::null(),
            n_joints: 0,
        };
        let mut ex = false;
        let skey = 7u64;
        assert_eq!(sift_card_scope_rows(&sv, &skey, 1, &mut ex), 123.0);
        assert!(ex);

        let pred = SiftCardPred {
            kind: 6, // RANGE
            col: 0,
            has_lo: true,
            has_hi: true,
            lo: 1,
            hi: 10,
            vals: ptr::null(),
            nvals: 0,
            is_hash: false,
            unknown_len: false,
            dict_absent: false,
            dict_lo: 0,
            dict_hi: 0,
            dict_n: 0,
        };
        let q = SiftCardQuery {
            preds: &pred,
            npreds: 1,
            has_window: false,
            win_lo: 0,
            win_hi: 0,
            lead_col: 0,
            payload_cols: ptr::null(),
            npayload: 0,
            has_uncovered: false,
        };
        let mut est = MaybeUninit::<SiftCardEst>::zeroed().assume_init();
        sift_rs_card_estimate(&sv, &q, &mut est);
        assert!(est.est_rows > 500.0 && est.est_rows < 2000.0);
        let mut kept = [false; 1];
        sift_rs_card_sample_kept(&sv, &q, kept.as_mut_ptr());
        assert!(kept[0]);

        let mut ivs = [
            SiftRsInterval { lo: 10, hi: 20 },
            SiftRsInterval { lo: 1, hi: 11 },
            SiftRsInterval { lo: 50, hi: 60 },
        ];
        assert_eq!(sift_rs_range_join_merge_intervals(ivs.as_mut_ptr(), 3), 2);
        let nr = [1000u16];
        assert!(
            sift_rs_range_join_sample_share(zones.as_ptr(), nr.as_ptr(), 1, ivs.as_ptr(), 2, 10.0)
                > 0.0
        );

        // Hybrid chooser
        let he = SiftHybridEst {
            host: 0,
            rows: 1e6,
            granules: 125.0,
            col_granules: 2.0,
            heap_fetch: 0.135,
            row_fetch: 0.135,
            sel_col: 0.001,
            sel_bm25: 0.2,
            postings: 50_000.0,
            limit: 10.0,
            hit_budget: 0.0,
            ranked: true,
            has_col_quals: true,
            covered: true,
            sel_acl: 1.0,
            has_residual: false,
            agg_mode: false,
            reads_score: true,
            probeable: false,
            probe_rows: 0.0,
            bm25_dict_cost: 0.0,
            allvisfrac: 1.0,
            heap_blocks: 1000.0,
            wide_scan: false,
        };
        let mut hc = SiftHybridCosts::default();
        let dir = sift_hybrid_choose(&he, &mut hc);
        assert_eq!(dir, 1); // COL_TO_BM25
        assert!(sift_hybrid_beats(hc.col_to_bm25, &hc));
        assert_eq!(sift_hybrid_pick(&he), 1);
        assert_eq!(
            CStr::from_ptr(sift_hybrid_dir_name(1)).to_str().unwrap(),
            "Columnar filter first"
        );

        // Scope parse
        let mut parsed = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        assert_eq!(
            sift_rs_scope_parse(
                c"tenant: acc_id -> mems(acc_id, tid) cols(a, b) max_multiplicity(50)".as_ptr(),
                &mut parsed,
                &mut eb
            ),
            SiftStatus::Ok
        );
        assert_eq!(sift_rs_scope_parsed_len(parsed), 1);
        let mut svw = MaybeUninit::<SiftRsScopeSpecView>::zeroed().assume_init();
        assert!(sift_rs_scope_parsed_get(parsed, 0, &mut svw));
        assert_eq!(CStr::from_ptr(svw.key_name).to_str().unwrap(), "tenant");
        assert_eq!(svw.ncols, 2);
        assert_eq!(
            CStr::from_ptr(sift_rs_scope_parsed_col(parsed, 0, 1))
                .to_str()
                .unwrap(),
            "b"
        );
        sift_rs_scope_parsed_drop(parsed.cast());

        // Shape & Refusal registry
        let freg = sift_rs_freg_create(4);
        assert_eq!(sift_rs_freg_add(freg, b"a=1".as_ptr().cast(), 3), 0);
        assert_eq!(sift_rs_freg_add(freg, b"a=1".as_ptr().cast(), 3), 0);
        assert_eq!(sift_rs_freg_count(freg), 1);
        sift_rs_freg_truncate(freg, 0);
        assert_eq!(sift_rs_freg_count(freg), 0);
        sift_rs_freg_drop(freg.cast());

        assert!(sift_shape_build_bytes(100.0, 24.0) == 6400);
        let mut jt = -1;
        let js = SiftJoinShape {
            join_type: 0,
            nequi: 1,
            nother: 0,
            nunhashable: 0,
            build_rows: 100.0,
            build_width: 16.0,
            hash_mem_bytes: 0,
        };
        assert_eq!(sift_shape_join(&js, &mut jt), 0);
        assert_eq!(jt, 0);
        let mut aspec = SiftAsofSpec::default();
        let ash = SiftAsofShape {
            join_type: 1,
            on_true: true,
            single_table: true,
            limit_one: true,
            has_offset: false,
            nsort: 1,
            sort_on_ts: true,
            sort_desc: true,
            nkey_eq: 1,
            nts_cmp: 1,
            ts_cmp: 0,
            nother: 0,
            types_ok: true,
        };
        assert_eq!(sift_shape_asof(&ash, &mut aspec), 0);
        let mut db = SiftDateBin::default();
        let dbsh = SiftDateBinShape {
            stride_const: true,
            stride_null: false,
            origin_const: true,
            origin_null: false,
            source_ok: true,
            stride: SiftInterval16 {
                time: 60_000_000,
                day: 0,
                month: 0,
            },
            origin: 0,
        };
        assert_eq!(sift_shape_datebin(&dbsh, &mut db), 0);
        let wf = [SiftWinShapeFunc {
            kind: 5,
            arg_type: 4,
            has_filter: true,
            known: true,
        }];
        let wsh = SiftWinShape {
            nfuncs: 1,
            func: wf.as_ptr(),
            frame_from_start: true,
            window_mode: true,
            topk: false,
        };
        assert_eq!(sift_shape_winx(&wsh), 0);

        let (mut slug, mut text, mut act, mut lim) = (
            ptr::null::<c_char>(),
            ptr::null::<c_char>(),
            ptr::null::<c_char>(),
            false,
        );
        for i in 1..=25 {
            assert!(sift_agg_refusal_row(
                i, &mut slug, &mut text, &mut act, &mut lim
            ));
            assert!(!slug.is_null() && !text.is_null() && !act.is_null());
        }
        assert!(!sift_agg_refusal_row(
            26, &mut slug, &mut text, &mut act, &mut lim
        ));
        assert_eq!(
            CStr::from_ptr(sift_rs_refuse_candidate_label(c"single".as_ptr()))
                .to_str()
                .unwrap(),
            "Aggregate"
        );
    }
}
