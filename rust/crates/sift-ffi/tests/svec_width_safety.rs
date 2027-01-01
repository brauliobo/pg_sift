//! Regression tests for narrow `CSiftVec` and `CSiftStarDim.dpay` element widths.
#![cfg(feature = "host-pg")]

use core::ptr;
use sift_pg_agg_exec::abi::vec::CSiftBatchSel;
use sift_pg_agg_exec::win::datebin::sift_datebin_batch;
use sift_pg_agg_exec::win::tseries::CSiftDateBin;
use sift_pg_agg_exec::{CSiftVec, CSiftVecParts, SVEC_BOOL, SVEC_I32, SVEC_NUM256};
use sift_pg_agg_plan::plan::join::lookup_found::{CSiftAggFound, CSiftConnKeys, sift_agg_found_apply};
use sift_pg_agg_plan::plan::par::window::{sift_rs_par_win_elem_size, sift_rs_par_win_vec_cell};
use sift_pg_base::zero::FromZeros;

#[test]
fn narrow_svec_datebin_par_win_and_found_apply() {
    assert_eq!(sift_rs_par_win_elem_size(SVEC_BOOL), 1);
    assert_eq!(sift_rs_par_win_elem_size(SVEC_NUM256), 32);

    // 1. SVEC_BOOL 1-byte vector in sift_rs_par_win_vec_cell.
    let mut bool_buf = [0u8, 1, 0, 1];
    // SAFETY: `bool_vec` covers 4 valid 1-byte lanes.
    let bool_vec = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            data: bool_buf.as_mut_ptr(),
            len: 4,
            all_valid: true,
            dense: true,
            r#type: SVEC_BOOL,
            ..Default::default()
        })
        .unwrap()
    };
    let mut is_null = 1u8;
    // SAFETY: `bool_vec` covers 4 valid 1-byte lanes.
    unsafe {
        assert_eq!(sift_rs_par_win_vec_cell(&bool_vec, 0, &mut is_null), 0);
        assert_eq!(is_null, 0);
        assert_eq!(sift_rs_par_win_vec_cell(&bool_vec, 1, &mut is_null), 1);
        assert_eq!(sift_rs_par_win_vec_cell(&bool_vec, 3, &mut is_null), 1);
    }

    // 2. SVEC_I32 4-byte DATE source in sift_datebin_batch.
    let mut days = [0i32, 1, 2, 10];
    // SAFETY: `days` covers 4 `i32` lanes.
    let date_vec = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            data: days.as_mut_ptr().cast(),
            len: 4,
            all_valid: true,
            dense: true,
            r#type: SVEC_I32,
            ..Default::default()
        })
        .unwrap()
    };
    let mut bs: CSiftBatchSel = FromZeros::new_zeroed();
    bs.n_raw = 4;
    bs.n_active = 4;
    bs.all_active = true;
    bs.mask[0] = 0b1111;
    let bin =
        CSiftDateBin { stride_us: 86_400_000_000, origin: 0, date_source: true, out_date: true, stride_status: 0 };
    let mut out = [0i64; 4];
    let mut err_row = 0u32;
    // SAFETY: `date_vec` has 4 i32 lanes and `out` has 4 i64 slots.
    let st = unsafe { sift_datebin_batch(&bin, &bs, &date_vec, out.as_mut_ptr(), &mut err_row) };
    assert_eq!(st, 0);
    assert_eq!(out, [0, 1, 2, 10]);

    // 3. SVEC_BOOL flag + SVEC_I32 key in sift_agg_found_apply.
    let mut keys = [10i32, 20, 30, 40];
    // SAFETY: `keys` covers 4 `i32` lanes.
    let key_vec = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            data: keys.as_mut_ptr().cast(),
            len: 4,
            all_valid: true,
            dense: true,
            r#type: SVEC_I32,
            ..Default::default()
        })
        .unwrap()
    };
    let mut present_keys = [30i64];
    let empty_keys =
        CSiftConnKeys { keys: ptr::null_mut(), kept: ptr::null_mut(), added: ptr::null_mut(), n: 0, cap: 0, nkept: 0 };
    let found = CSiftAggFound {
        conn: 0,
        mode: 0,
        changed: empty_keys,
        present: CSiftConnKeys { keys: present_keys.as_mut_ptr(), n: 1, cap: 1, ..empty_keys },
    };
    sift_agg_found_apply(&found, &bool_vec, &key_vec, &mut bs);
    // Row 0: flag=0 not present -> dropped; row 1: flag=1 -> kept;
    // row 2: flag=0 key=30 present -> kept; row 3: flag=1 -> kept.
    assert_eq!(bs.mask[0], 0b1110);
}

#[cfg(feature = "host-pg")]
#[test]
fn preagg_dict_str_vec_narrow_widths_no_overflow() {
    use sift_pg_agg_exec::SVEC_DICT32;
    use sift_pg_f2_agg::preagg::elem::dicts::sift_agg_preagg_dict_str_vec;

    let mut bool_buf = [0xAAu8; 16];
    // SAFETY: `bool_buf` covers 4 1-byte lanes.
    let mut bvec = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            data: bool_buf.as_mut_ptr(),
            len: 4,
            all_valid: true,
            dense: true,
            r#type: SVEC_BOOL,
            ..Default::default()
        })
        .unwrap()
    };
    // SAFETY: `bvec` points to a 16-byte buffer; writing 4 SVEC_BOOL lanes must only touch bytes 0..4.
    unsafe {
        sift_agg_preagg_dict_str_vec(&mut bvec, ptr::null(), 1, 0).unwrap();
        sift_agg_preagg_dict_str_vec(&mut bvec, ptr::null(), 0, 1).unwrap();
        sift_agg_preagg_dict_str_vec(&mut bvec, ptr::null(), 7, 2).unwrap();
        sift_agg_preagg_dict_str_vec(&mut bvec, ptr::null(), 0, 3).unwrap();
    }
    assert_eq!(&bool_buf[..4], &[1, 0, 1, 0]);
    assert_eq!(&bool_buf[4..], &[0xAA; 12]);

    let mut d32_buf = [0xDEAD_BEEFu32; 4];
    // SAFETY: `d32_buf` covers 2 `u32` lanes.
    let mut dvec = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            data: d32_buf.as_mut_ptr().cast(),
            len: 2,
            all_valid: true,
            dense: true,
            r#type: SVEC_DICT32,
            ..Default::default()
        })
        .unwrap()
    };
    // SAFETY: `dvec` points to 4 u32 lanes; writing 2 SVEC_DICT32 lanes must only touch lanes 0..2.
    unsafe {
        sift_agg_preagg_dict_str_vec(&mut dvec, ptr::null(), 42, 0).unwrap();
        sift_agg_preagg_dict_str_vec(&mut dvec, ptr::null(), 99, 1).unwrap();
    }
    assert_eq!(d32_buf, [42, 99, 0xDEAD_BEEF, 0xDEAD_BEEF]);
}

#[cfg(feature = "host-pg")]
#[test]
fn preagg_dict_str_vec_rejects_layouts_it_cannot_write() {
    use sift_pg_f2_agg::preagg::elem::dicts::sift_agg_preagg_dict_str_vec;

    let mut words = [0u64; 4];
    let base = words.as_mut_ptr().cast::<u8>();
    for (data, tag) in
        [(base, u32::MAX), (base, SVEC_NUM256), (ptr::null_mut(), SVEC_I32), (base.wrapping_add(1), SVEC_I32)]
    {
        // SAFETY: `len = 0` forms no slice; every layout is rejected before storage is touched.
        let mut v =
            unsafe { CSiftVec::from_parts(CSiftVecParts { data, len: 0, r#type: tag, ..Default::default() }) }.unwrap();
        // SAFETY: every layout is rejected before the vector storage is touched.
        assert!(unsafe { sift_agg_preagg_dict_str_vec(&mut v, ptr::null(), 7, 0) }.is_err());
    }
    assert_eq!(words, [0; 4]);
}

#[cfg(feature = "host-pg")]
#[test]
fn preagg_text_codes_outside_the_dictionary_are_corruption() {
    use sift_abi::SiftStatus;
    use sift_pg_agg_exec::abi::vec::CSiftStrView;
    use sift_pg_agg_exec::{CSiftGranuleDict, SVEC_STRVIEW};
    use sift_pg_f2_agg::preagg::elem::dicts::sift_agg_preagg_dict_str_vec;
    use sift_pg_f2_agg::preagg::scope::CSiftKeyDict;

    let (offsets, bytes) = ([0u32, 3, 5], *b"onetw");
    let mut dict = CSiftKeyDict::zero();
    dict.d = CSiftGranuleDict {
        n: 2,
        off: offsets.as_ptr().cast_mut(),
        bytes: bytes.as_ptr().cast_mut().cast(),
        part: true,
        gcx_gen: 0,
    };
    let empty = CSiftKeyDict::zero();
    let mut lanes = [CSiftStrView::empty(); 2];
    // SAFETY: `lanes` covers 2 `CSiftStrView` lanes.
    let mut v = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            data: lanes.as_mut_ptr().cast(),
            len: 2,
            r#type: SVEC_STRVIEW,
            ..Default::default()
        })
        .unwrap()
    };
    // SAFETY: `v` covers two text lanes, and every dictionary outlives the calls.
    unsafe {
        for (keys, code) in [(&raw const dict, 2), (&raw const dict, -1), (&raw const empty, 0), (ptr::null(), 0)] {
            let error = sift_agg_preagg_dict_str_vec(&mut v, keys, code, 1).unwrap_err();
            assert_eq!(error.status(), SiftStatus::ErrCorruptData);
            assert!(error.to_string().contains("a dictionary code is past its dictionary"));
        }
        sift_agg_preagg_dict_str_vec(&mut v, &raw const dict, 0, 0).unwrap();
        sift_agg_preagg_dict_str_vec(&mut v, &raw const dict, 1, 1).unwrap();
    }
    assert_eq!(lanes.map(|lane| lane.len), [3, 2]);
}

#[test]
fn pipe_batch_rejects_a_nonempty_column_without_buffers() {
    use sift_pg_agg_plan::plan::join::batch_pipe::{CSiftPipeBatch, SIFT_PIPE_MAX_COLS, sift_pipe_batch_finalize};

    let mut sel: CSiftBatchSel = FromZeros::new_zeroed();
    sel.mask[0] = 1;
    let mut batch = CSiftPipeBatch {
        ncols: 1,
        nrows: 0,
        _pad0: 0,
        col: [CSiftVec::empty_typed(SVEC_I32); SIFT_PIPE_MAX_COLS],
        data: [ptr::null_mut(); SIFT_PIPE_MAX_COLS],
        valid: ptr::null_mut(),
        typid: [0; SIFT_PIPE_MAX_COLS],
        typlen: [0; SIFT_PIPE_MAX_COLS],
        typbyval: [false; SIFT_PIPE_MAX_COLS],
        sel: &mut sel,
        desc: ptr::null_mut(),
        batch_cx: ptr::null_mut(),
    };
    assert!(sift_pipe_batch_finalize(&mut batch).is_ok());
    batch.nrows = 1;
    assert!(sift_pipe_batch_finalize(&mut batch).is_err());
}
