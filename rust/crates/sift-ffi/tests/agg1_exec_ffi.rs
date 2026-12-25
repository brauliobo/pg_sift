//! Unit tests for AGG1 live C-ABI cutover modules (`agg1_exec_ffi`).

use core::ffi::CStr;
use core::ptr;

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}

use sift_agg_exec::numavg_exact_pg;
use sift_rs::agg_exec_f2_ffi::tseries_win::CSiftDateBin;
use sift_rs::agg_exec_f2_ffi::{CSiftI128, CSiftInterval16};
use sift_rs::agg1_exec_ffi::gpu_dict::{
    CSiftGpuDictView, CSiftVkTopk, sift_gpu_units_rank, sift_rs_gpu_dict_code_in,
};
use sift_rs::agg1_exec_ffi::group_ext::sift_agg_ext_kind;
use sift_rs::agg1_exec_ffi::group_fast::{
    CSiftInlineKey16, sift_pack_get, sift_pack_key, sift_pack_plan,
};
use sift_rs::agg1_exec_ffi::par_distinct_emit::sift_par_distinct_bits_or;
use sift_rs::agg1_exec_ffi::spill_set::sift_spill_nparts;
use sift_rs::agg1_exec_ffi::win_carry::{
    CSiftWinCarrySpec, sift_rs_win_carry_create, sift_rs_win_carry_drop, sift_rs_win_carry_take,
    sift_rs_win_carry_type_ok,
};
use sift_rs::agg1_exec_ffi::win_datebin::{
    CSiftNumAvg, sift_datebin_init, sift_datebin_message, sift_datebin_one, sift_numavg_exact,
};
use sift_rs::agg1_exec_ffi::{BOOLOID, FLOAT8OID, INT4OID, SAGG_BOOL_OR, SAGG_STDDEV_SAMP};
use sift_rs::flip5_agg_exec::group_cmp::CSiftPackSpec;

#[test]
fn pack_plan_roundtrip_signed_and_null() {
    let widths = [1u8, 2, 4, 4];
    let signs = [false, true, true, true];
    let mut ps = CSiftPackSpec {
        nk: 0,
        width: [0; 12],
        sign: [false; 12],
        shift: [0; 12],
    };
    // SAFETY: valid slices and output pointer.
    assert!(unsafe { sift_pack_plan(widths.as_ptr(), signs.as_ptr(), 4, &mut ps) });
    assert_eq!(ps.shift[0..4], [0, 8, 24, 56]);

    let vals = [1i64, -321, 0, -42_000];
    let nulls = 1u64 << 2;
    let mut key = CSiftInlineKey16::default();
    // SAFETY: valid input arrays and output pointer.
    let h = unsafe { sift_pack_key(&ps, vals.as_ptr(), nulls, &mut key) };
    assert_ne!(h, 0);

    let mut out = 0i64;
    // SAFETY: valid pointers.
    assert!(unsafe { sift_pack_get(&ps, &key, 0, &mut out) });
    assert_eq!(out, 1);
    // SAFETY: valid pointers.
    assert!(unsafe { sift_pack_get(&ps, &key, 1, &mut out) });
    assert_eq!(out, -321);
    // SAFETY: valid pointers.
    assert!(!unsafe { sift_pack_get(&ps, &key, 2, &mut out) });
    // SAFETY: valid pointers.
    assert!(unsafe { sift_pack_get(&ps, &key, 3, &mut out) });
    assert_eq!(out, -42_000);
}

#[test]
fn datebin_and_numavg_pg_parity() {
    let mut db = CSiftDateBin {
        stride_us: 0,
        origin: 0,
        date_source: false,
        out_date: false,
        stride_status: 0,
    };
    let iv = CSiftInterval16 {
        time: 60_000_000,
        day: 0,
        month: 0,
    };
    // SAFETY: valid pointers.
    unsafe { sift_datebin_init(&mut db, &iv, 0) };
    assert_eq!(db.stride_status, 0);
    assert_eq!(db.stride_us, 60_000_000);

    let mut out = 0i64;
    // SAFETY: valid pointers.
    assert_eq!(unsafe { sift_datebin_one(&db, 125_000_000, &mut out) }, 0);
    assert_eq!(out, 120_000_000);

    let bad_iv = CSiftInterval16 {
        time: 0,
        day: 0,
        month: 1,
    };
    // SAFETY: valid pointers.
    unsafe { sift_datebin_init(&mut db, &bad_iv, 0) };
    assert_eq!(db.stride_status, 2);
    // SAFETY: returns static NUL-terminated C string.
    let msg = unsafe { CStr::from_ptr(sift_datebin_message(db.stride_status)) };
    assert!(
        msg.to_str()
            .is_ok_and(|text| text.contains("months or years"))
    );

    // 10 / 3 with scale 0 -> PG select_div_scale yields 16 fractional digits -> 3.3333333333333333
    let (scale, avg) = numavg_exact_pg(10, 3, 0);
    assert_eq!(scale, 16);
    assert!(avg.is_some());
    if let Some(avg) = avg {
        assert!(!avg.neg);
        assert_eq!(avg.mag, 33_333_333_333_333_333);
    }

    let mut c_avg = CSiftNumAvg::default();
    // SAFETY: valid output pointer.
    assert!(unsafe { sift_numavg_exact(CSiftI128 { lo: 10, hi: 0 }, 3, 0, &mut c_avg) });
    assert!(c_avg.ok);
    assert_eq!(c_avg.scale, 16);
    assert_eq!(c_avg.mag[0], 33_333_333_333_333_333);
}

#[test]
fn ext_kind_spill_nparts_and_gpu_dict_search() {
    let mut k = 0u32;
    // SAFETY: valid C string and output pointer.
    assert!(unsafe { sift_agg_ext_kind(c"stddev_samp".as_ptr(), FLOAT8OID, &mut k) });
    assert_eq!(k, SAGG_STDDEV_SAMP);
    // SAFETY: valid C string and output pointer.
    assert!(unsafe { sift_agg_ext_kind(c"bool_or".as_ptr(), BOOLOID, &mut k) });
    assert_eq!(k, SAGG_BOOL_OR);
    // SAFETY: valid C string and output pointer.
    assert!(!unsafe { sift_agg_ext_kind(c"unknown_agg".as_ptr(), INT4OID, &mut k) });

    assert_eq!(sift_spill_nparts(1024, 1024 * 1024), 16);
    assert_eq!(sift_spill_nparts(100_000_000, 0), 256);

    let bytes = b"alphabetagamma";
    let offs = [0u32, 5, 9, 14];
    let dv = CSiftGpuDictView {
        n: 3,
        _pad: 0,
        off: offs.as_ptr(),
        bytes: bytes.as_ptr().cast(),
    };
    // SAFETY: valid dictionary view and query bytes.
    let c_beta = unsafe { sift_rs_gpu_dict_code_in(&dv, b"beta".as_ptr(), 4) };
    assert_eq!(c_beta, 1);
    // SAFETY: valid dictionary view and query bytes.
    let c_delta = unsafe { sift_rs_gpu_dict_code_in(&dv, b"delta".as_ptr(), 5) };
    assert_eq!(c_delta, -1);

    let mut tk = CSiftVkTopk {
        k: 10,
        ncomp: 2,
        comp: [0, 1, 0, 0, 0, 0, 0, 0],
        cover: 1,
    };
    // SAFETY: null units implies single unit, always returns true.
    assert!(unsafe { sift_gpu_units_rank(ptr::null(), &mut tk) });
}

#[test]
fn win_carry_and_par_distinct_bits_or() {
    assert!(sift_rs_win_carry_type_ok(INT4OID, 1));
    assert!(!sift_rs_win_carry_type_ok(BOOLOID, 0));

    let mut slots = [0i32];
    let mut typids = [INT4OID];
    let spec = CSiftWinCarrySpec {
        nvars: 1,
        slot: slots.as_mut_ptr(),
        typid: typids.as_mut_ptr(),
        max_bytes: 65_536,
    };
    // SAFETY: valid spec pointer.
    let c = unsafe { sift_rs_win_carry_create(&spec) };
    assert!(!c.is_null());
    let mut vals = [0usize];
    let mut nulls = [false];
    // SAFETY: valid pointers.
    assert!(!unsafe { sift_rs_win_carry_take(c, 42, vals.as_mut_ptr(), nulls.as_mut_ptr()) });
    // SAFETY: frees handle created above.
    unsafe { sift_rs_win_carry_drop(c) };

    let a = [0b1010u64, 0b0011u64];
    let b = [0b0101u64, 0b1100u64];
    let ptrs = [a.as_ptr(), b.as_ptr()];
    let mut out = [0u64; 2];
    // SAFETY: valid bitmaps.
    let ones = unsafe { sift_par_distinct_bits_or(ptrs.as_ptr(), 2, 2, 0, 1, out.as_mut_ptr()) };
    assert_eq!(ones, 8);
    assert_eq!(out, [0b1111, 0b1111]);
}
