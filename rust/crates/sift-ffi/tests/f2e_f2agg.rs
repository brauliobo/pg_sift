#![cfg(feature = "host-pg")]

use core::ffi::c_void;
use core::ptr;
use sift_abi::col::{SIFT_COL_CMP_GE, SIFT_COL_CMP_LE, SIFT_COLS_INT, SIFT_COLT_DATE};
use sift_f2_agg::pred_ext::iprefix_test;
use sift_pg_table::col::api::SiftColSchema;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf};
use sift_pg_f2_agg::map::month_day::sift_agg_map_month_day_split_ok;
use sift_pg_f2_agg::preagg::dist::sift_agg_preagg_find_dim_kind;
use sift_pg_f2_agg::preagg::elem::{
    sift_agg_preagg_find_dim, sift_agg_preagg_find_dist, sift_agg_preagg_find_meas, sift_agg_preagg_fn_map,
    sift_agg_preagg_fn_ok,
};
use sift_pg_f2_agg::preagg::elem_month::{
    CSiftPreaggCubeDesc, CSiftPreaggMonthDaySplit, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH,
    SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS, sift_agg_preagg_cube_has_month_dim,
    sift_agg_preagg_cube_is_day_for_leaf, sift_agg_preagg_cube_is_month_for_leaf,
    sift_agg_preagg_date_bounds_month_viable, sift_agg_preagg_find_date_span,
};
use sift_pg_f2_agg::source::pred::sift_f2_str_cmp;
use sift_pg_f2_agg::source::pred_ext::{SIFT_LIKE_NO, SIFT_LIKE_YES};
use sift_pg_f2_agg::source::store_prune::{CSiftStoreTimeWindow, sift_store_gen_skipped, sift_store_time_may_hold};
use sift_pg_f2_storage::consts::{SIFT_CFILT_ALL_FALSE, SIFT_CFILT_BITS, SIFT_CFILT_UNSUPPORTED};
use sift_pg_f2_storage::storage::build::scan::decoded_bytes;
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColDef, SiftColPred, SiftColValUnion, SiftColValue, SiftZone, ZoneVerdict, sift_f2_zone_verdict,
};
use sift_pg_f2_storage::storage::meta::lazy::apply_chunk_answer;

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_alloc(
    _cx: *mut HostMemCtx,
    _tracker: *mut HostMemTracker,
    bytes: usize,
    align: usize,
    zero: bool,
    _err: *mut SiftErrBuf,
) -> *mut c_void {
    let layout = Layout::from_size_align(bytes.max(1), align.max(8)).unwrap();
    // SAFETY: valid non-zero layout.
    let p = unsafe { if zero { alloc_zeroed(layout) } else { alloc(layout) } };
    p.cast::<c_void>()
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_free(p: *mut c_void) {
    if !p.is_null() {
        // Test stub: allocations are tiny; leaking avoids needing size tracking here.
        let _ = dealloc as unsafe fn(*mut u8, Layout);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_realloc(
    _ptr: *mut c_void,
    tracker: *mut HostMemTracker,
    new_bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    sift_host_alloc(core::ptr::null_mut(), tracker, new_bytes, 8, true, err)
}

#[test]
fn store_prune_and_pred_ext_basics() {
    let w = CSiftStoreTimeWindow { r#use: true, lo: 100, hi: 200 };
    // SAFETY: `w` is a valid stack struct.
    unsafe {
        assert!(sift_store_time_may_hold(&w, true, 150, 250, false));
        assert!(!sift_store_time_may_hold(&w, true, 201, 300, false));
        assert!(sift_store_time_may_hold(&w, true, 201, 300, true));
    }
    let gens = [10u64, 20, 42, 99];
    // SAFETY: `gens` has 4 sorted entries.
    unsafe {
        assert!(sift_store_gen_skipped(gens.as_ptr(), 4, 42));
        assert!(!sift_store_gen_skipped(gens.as_ptr(), 4, 43));
    }

    let s = b"HelloWorld";
    let pat = b"hello";
    assert_eq!(iprefix_test(s, pat, false, false), SIFT_LIKE_YES);
    assert_eq!(iprefix_test(s, pat, true, false), SIFT_LIKE_NO);
}

#[test]
fn str_cmp_and_chunk_filter_masks() {
    // SAFETY: valid byte slices.
    unsafe {
        assert_eq!(sift_f2_str_cmp(b"abc".as_ptr().cast(), 3, b"abd".as_ptr().cast(), 3), -1);
        assert_eq!(sift_f2_str_cmp(b"abc".as_ptr().cast(), 3, b"abc".as_ptr().cast(), 3), 0);
    }

    let pass = [0b1101u64; 128];
    let mut active = [u64::MAX; 128];
    assert_eq!(apply_chunk_answer(SIFT_CFILT_BITS, &pass, None, 4, &mut active, 4), Some((3, true)));
    assert_eq!(active[0], 0b1101);
    let unsure = [0b0010u64; 128];
    active[0] = 0b1111;
    assert_eq!(apply_chunk_answer(SIFT_CFILT_BITS, &pass, Some(&unsure), 4, &mut active, 4), Some((4, false)));
    assert_eq!(apply_chunk_answer(SIFT_CFILT_UNSUPPORTED, &pass, None, 4, &mut active, 4), None);
    assert_eq!(apply_chunk_answer(SIFT_CFILT_ALL_FALSE, &pass, None, 4, &mut active, 4), Some((0, true)));
    assert_eq!(active[0], 0);

    let mut cv = sift_pg_f2_agg::source::pred::CColView {
        kind: 1,
        i: ptr::null(),
        f: ptr::null(),
        s: ptr::null(),
        slen: ptr::null(),
        isnull: ptr::null(),
        tag: ptr::null(),
        keyp: ptr::null(),
        xpay: ptr::null(),
        xplen: ptr::null(),
        dcode: ptr::null(),
        dict: ptr::null(),
    };
    // SAFETY: `cv` is valid.
    assert_eq!(unsafe { decoded_bytes(&cv, 10, None) }, 90);
    cv.kind = 0;
    let lengths = [2, 5, 7];
    cv.slen = lengths.as_ptr();
    assert_eq!(unsafe { decoded_bytes(&cv, 3, None) }, 29);
    assert_eq!(unsafe { decoded_bytes(&cv, 3, Some(&[0, 2])) }, 19);
    assert_eq!(unsafe { decoded_bytes(&cv, 3, Some(&[])) }, 0);
}

#[test]
fn preagg_cube_calendar_and_zone_bounds() {
    let mut cd = CSiftPreaggCubeDesc {
        ndims: 2,
        nmeasures: 1,
        ndistinct: 1,
        flags: 0,
        gran_dir_off: 0,
        cells_off: 0,
        dim_leaf: [0; SIFT_PREAGG_MAX_DIMS],
        dim_kind: [0; SIFT_PREAGG_MAX_DIMS],
        meas_kind: [0; SIFT_PREAGG_MAX_MEAS],
        meas_leaf: [0; SIFT_PREAGG_MAX_MEAS],
        dist_leaf: [0; SIFT_PREAGG_MAX_DIST],
        max_groups_per_gran: 0,
        bin_meas: 0,
        nsketches: 0,
        enum_leaf: 0,
        bin_cut: [0.0; 2],
    };
    cd.dim_leaf[0] = 3;
    cd.dim_kind[0] = SIFT_PDIM_MONTH;
    cd.dim_leaf[1] = 5;
    cd.dim_kind[1] = SIFT_PDIM_DICT32;
    cd.meas_leaf[0] = 7;
    cd.dist_leaf[0] = 9;

    assert!(sift_agg_preagg_fn_map(7));
    assert!(sift_agg_preagg_fn_ok(3));
    assert!(!sift_agg_preagg_fn_ok(0));

    assert_eq!(sift_agg_preagg_find_dim(&cd, 5), 1);
    assert_eq!(sift_agg_preagg_find_dim_kind(&cd, 5, u32::from(SIFT_PDIM_DICT32)), 1);
    assert_eq!(sift_agg_preagg_find_dim_kind(&cd, 5, u32::from(SIFT_PDIM_INT64)), -1);
    assert_eq!(sift_agg_preagg_find_meas(&cd, 7), 0);
    assert_eq!(sift_agg_preagg_find_dist(&cd, 9), 0);
    assert!(sift_agg_preagg_cube_has_month_dim(&cd));
    assert!(sift_agg_preagg_cube_is_month_for_leaf(&cd, 3));
    assert!(!sift_agg_preagg_cube_is_day_for_leaf(&cd, 3));

    let mut col = SiftColDef::default();
    col.parent = -1;
    col.col_type = SIFT_COLT_DATE;
    col.store = SIFT_COLS_INT;
    // SAFETY: `col` stays live for the lifetime of `schema`.
    let schema = unsafe {
        SiftColSchema::from_parts(
            1,
            0,
            sift_pg_base::abi::shared_types::ColSchemaFlags::default(),
            &raw mut col,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
        )
    };
    let vals = [8780, 8866].map(|i| SiftColValue {
        v: SiftColValUnion { i },
        len: 0,
        lo: 0,
        isnull: false,
        overflow: false,
        xp: ptr::null(),
        xplen: 0,
        tag: 0,
    });
    let preds = [(SIFT_COL_CMP_GE, &vals[0]), (SIFT_COL_CMP_LE, &vals[1])].map(|(op, vals)| SiftColPred {
        col: 0,
        op,
        nvals: 1,
        vals,
        collid: 0,
        exc_pass: false,
    });
    let mut split = CSiftPreaggMonthDaySplit::default();
    let (mut lo, mut hi, mut leaf) = (-1, -1, -1);
    let mut decided = false;
    // SAFETY: both predicates refer to the date column and live scalar values.
    unsafe {
        assert!(sift_agg_preagg_find_date_span(&preds, Some(&schema), &mut lo, &mut hi, &mut leaf, &mut split));
        assert_eq!((lo, hi, leaf), (0, 1, 0));
        assert!(split.has_interior);
        assert_eq!(split.nboundary, 2);
        assert_eq!(split.interior_hi - split.interior_lo + 1, 60);
        assert!(sift_agg_map_month_day_split_ok(&split));
        assert!(sift_agg_preagg_date_bounds_month_viable(None, -1, &preds, leaf, true, &mut decided));
        assert!(decided);
    }
    let zone = SiftZone { min_bits: split.interior_lo as u64, max_bits: split.interior_hi as u64, nnull: 0, flags: 0 };
    for pred in &preds {
        // SAFETY: the zone and predicate use the same integer date encoding.
        assert_eq!(unsafe { sift_f2_zone_verdict(&col, pred, &zone, 100, false, ptr::null_mut()) }, ZoneVerdict::ZAll);
    }
}

#[test]
fn preagg_measures_keep_cell_and_fact_boundaries() {
    use sift_abi::format::SIFT_PCUBE_PER_FACT;
    use sift_pg_f2_agg::preagg::cells::view::PreaggCells;
    use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;

    for bin_meas in [0, 1] {
        let cube = CSiftPreaggCubeDesc { nmeasures: 2, bin_meas, flags: SIFT_PCUBE_PER_FACT, ..Default::default() };
        let mut words = vec![0u64; 2 * cube.cell_size() / 8];
        for (i, cell) in words.chunks_exact_mut(cube.cell_size() / 8).enumerate() {
            let base = i as u64 * 100;
            cell[0] = base + 50;
            cell[18] = base + 20;
            cell[24] = base + 10;
            let fact = if bin_meas == 0 { 30 } else { 33 };
            cell[fact] = base + 8;
            cell[fact + 1] = base + 7;
            cell[fact + 7] = base + 6;
        }
        let gran = CPreaggGran { cells: words.as_mut_ptr().cast(), ncells: 2, ..Default::default() };
        let cells = unsafe { PreaggCells::new(&gran, &cube) };
        for (i, cell) in cells.iter().enumerate() {
            let base = i as u64 * 100;
            assert_eq!(cell.row_count, base + 50);
            assert_eq!(cell.aggregate_measure(0, false).count_nonnull, base + 20);
            assert_eq!(cell.aggregate_measure(1, false).count_nonnull, base + 10);
            assert_eq!(cell.fact_count(), base + 8);
            assert_eq!(cell.aggregate_measure(0, true).count_nonnull, base + 7);
            assert_eq!(cell.aggregate_measure(1, true).count_nonnull, base + 6);
        }
    }
}

#[test]
fn preagg_fact_bins_and_distinct_sets_keep_their_own_slots() {
    use sift_abi::format::{SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT};
    use sift_pg_f2_agg::preagg::cells::view::PreaggCells;
    use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
    let cube = CSiftPreaggCubeDesc {
        nmeasures: 1,
        bin_meas: 1,
        ndistinct: 2,
        flags: SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN,
        ..Default::default()
    };
    let stride = cube.cell_size() / 8;
    let mut words = vec![0u64; stride * 2];
    for (i, cell) in words.chunks_exact_mut(stride).enumerate() {
        let base = i as u32 * 100;
        let set = |n: u32| {
            let mut bytes = [0u8; 8];
            bytes[..4].copy_from_slice(&n.to_ne_bytes());
            u64::from_ne_bytes(bytes)
        };
        cell[24] = set(base + 1);
        cell[34] = set(base + 2);
        cell[37] = u64::from(base + 3);
        cell[41] = set(base + 4);
        cell[43] = set(base + 5);
        for slot in 0..12 {
            cell[45 + slot] = set(base + 10 + slot as u32);
        }
    }
    let gran = CPreaggGran { cells: words.as_mut_ptr().cast(), ncells: 2, ..Default::default() };
    for (i, cell) in unsafe { PreaggCells::new(&gran, &cube) }.iter().enumerate() {
        let base = i as u32 * 100;
        assert_eq!(cell.aggregate_bins(false)[0], base + 1);
        assert_eq!(cell.aggregate_bins(true)[0], base + 2);
        assert_eq!(cell.values().hash[0], u64::from(base + 3));
        assert_eq!(cell.values().rows[0], base + 4);
        assert_eq!(cell.values_with_measure()[0], base + 5);
        for slot in 0..12 {
            assert_eq!(cell.dist_for_dim(slot / 6, slot % 6).off, base + 10 + slot as u32);
        }
    }
}
