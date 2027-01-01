#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::ptr;
use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;

use sift_abi::SiftErrBuf;
use sift_f1_store::mirror::{Mirror, MirrorRange};
use sift_f1_store::seg_blocks::seg_mirror_sum;
use sift_pg_col::host::types::SiftColSchema;
use sift_pg_f1::core::ctest_run::sift_rs_ccodes_below;
use sift_pg_f1::core::misc_state::{
    SiftKeyRangeC, sift_rs_f1_key_range_build, sift_rs_f1_maint_tick_due, sift_rs_f1_track_made_before,
    sift_rs_f1_track_made_push, sift_rs_f1_wbuf_xst_cached, sift_rs_f1_wbuf_xst_store, wbuf_xst_forget,
};
use sift_pg_f1::core::order_bound::{
    BoundKeyC, sift_colk_bound_order, sift_colk_cut_near, sift_colk_slice_bound, sift_colk_unit_rows,
};
use sift_pg_f1::core::tbl_cost::{
    sift_rs_f1_tbl_bitmap_price, sift_rs_f1_tbl_index_price, sift_rs_f1_tbl_seq_cost_add,
    sift_rs_f1_tbl_window_distinct,
};
use sift_pg_f1::core::wide::{
    SiftW128C, sift_col_decimal_to_w128, sift_col_numimg_digits, sift_col_numimg_from_text, sift_col_numimg_to_text,
    sift_col_numimg_valid, sift_col_w128_to_decimal,
};
use sift_pg_f1::core::xstamp::{SiftXStampC, SiftXWaitC, sift_xstamp_pack, sift_xstamp_union, sift_xwait_note};
use sift_pg_f1::pagg::rollup_read::sift_cpagg_leaves;
use sift_pg_f1::pagg::super_leaf::sift_cpagg_super_leaf;
use sift_pg_f1::pagg::types::{SiftCAggC, SiftCSuperLeafC, sift_cpagg_cal_cell, sift_cpagg_cal_key_ok};

#[test]
fn wide_decimal_w128_and_numimg_roundtrip() {
    let mut w = SiftW128C::default();
    // SAFETY: valid C string literal and mutable output pointer.
    let st = unsafe { sift_col_decimal_to_w128(c"-12345.670".as_ptr(), 3, &mut w) };
    assert_eq!(st, 0);
    let mut txt = [0; 48];
    // SAFETY: `txt` has 48 bytes, >= decimal output bound.
    let len = unsafe { sift_col_w128_to_decimal(w, 3, txt.as_mut_ptr()) };
    assert!(len > 0);
    // SAFETY: `sift_col_w128_to_decimal` NUL-terminates `txt`.
    let s = unsafe { core::ffi::CStr::from_ptr(txt.as_ptr()) }.to_str();
    assert_eq!(s, Ok("-12345.670"));

    let mut img = [0u8; 64];
    let mut dscale = 0i32;
    // SAFETY: valid C string literal and 64-byte output buffer.
    let ilen = unsafe { sift_col_numimg_from_text(c"-987654.3210".as_ptr(), img.as_mut_ptr(), &mut dscale) };
    assert!(ilen > 0);
    assert_eq!(dscale, 4);
    // SAFETY: `img` holds `ilen` initialized bytes.
    assert!(unsafe { sift_col_numimg_valid(img.as_ptr(), ilen) });

    let mut out = [0; 64];
    // SAFETY: `img` and `out` are valid for their lengths.
    let olen = unsafe { sift_col_numimg_to_text(img.as_ptr(), ilen, dscale, out.as_mut_ptr(), out.len() as u32) };
    assert!(olen > 0);
    // SAFETY: `sift_col_numimg_to_text` NUL-terminates `out`.
    let rendered = unsafe { core::ffi::CStr::from_ptr(out.as_ptr()) }.to_str();
    assert_eq!(rendered, Ok("-987654.3210"));

    let mut neg = false;
    let mut exp10 = 0i32;
    let mut dig = [0u8; 32];
    let mut nd = 0u32;
    // SAFETY: all input/output pointers are valid for their declared capacities.
    let kind = unsafe {
        sift_col_numimg_digits(
            opt_slice(img.as_ptr(), ilen as usize),
            ilen,
            &mut neg,
            &mut exp10,
            dig.as_mut_ptr(),
            dig.len() as u32,
            &mut nd,
        )
    };
    assert_eq!(kind, 2);
    assert!(neg);
    assert_eq!(exp10, 6);
    assert_eq!(nd, 9);
}

#[test]
fn calendar_super_leaf_and_codes_below_work() {
    // 2024-03-15 -> days since 2000-01-01 = 8840; month start = 2024-03-01 (8826); year start = 2024-01-01 (8766)
    let day = 8840;
    let month = sift_cpagg_cal_cell(2, day);
    let year = sift_cpagg_cal_cell(3, day);
    assert_eq!(month, 8826);
    assert_eq!(year, 8766);
    assert!(sift_cpagg_cal_key_ok(2, 1, day));
    assert!(sift_cpagg_cal_key_ok(2, 2, month));
    assert!(sift_cpagg_cal_key_ok(2, 3, year));
    assert!(!sift_cpagg_cal_key_ok(2, 2, day));

    let units = [
        SiftCAggC {
            nvals: 10,
            nnull: 1,
            min: 5,
            max: 20,
            sum_f: 0.0,
            sum: SiftW128C { lo: 100, hi: 0 },
            sumsq: SiftW128C { lo: 1200, hi: 0 },
            zflags: 0,
            flags: 0,
            has_sums: true,
        },
        SiftCAggC {
            nvals: 5,
            nnull: 0,
            min: 2,
            max: 50,
            sum_f: 0.0,
            sum: SiftW128C { lo: 80, hi: 0 },
            sumsq: SiftW128C { lo: 3000, hi: 0 },
            zflags: 0,
            flags: 0,
            has_sums: true,
        },
    ];
    let mut sl = SiftCSuperLeafC::default();
    // SAFETY: `units` has 2 initialized entries and `sl` is valid for writes.
    assert!(unsafe { sift_cpagg_super_leaf(opt_slice(units.as_ptr(), 2), true, &mut sl) });
    assert_eq!(sl.nvals, 15);
    assert_eq!(sl.nnull, 1);
    assert_eq!(sl.min, 2);
    assert_eq!(sl.max, 50);
    assert_eq!(sl.sum_lo, 180);
    assert_eq!(sl.sumsq_lo, 4200);

    let codes = [0u32, 3, 7];
    let mut eb = SiftErrBuf::default();
    // SAFETY: `codes` has 3 elements and `eb` is valid for writes.
    assert!(unsafe { sift_rs_ccodes_below(codes.as_ptr(), 3, 8, &mut eb) }.is_ok());
    // SAFETY: `codes` has 3 elements and `eb` is valid for writes.
    assert!(!unsafe { sift_rs_ccodes_below(codes.as_ptr(), 3, 7, &mut eb) }.is_ok());
}

#[test]
fn xstamp_order_bound_tbl_cost_and_contains1() {
    let mut wait = SiftXWaitC { top: 100, n: 0, xid: [0; 64] };
    // SAFETY: `wait` is a valid mutable `SiftXWaitC`.
    assert!(unsafe { sift_xwait_note(&mut wait, 98) });
    // SAFETY: `wait` is a valid mutable `SiftXWaitC`.
    assert!(unsafe { sift_xwait_note(&mut wait, 100) });
    // SAFETY: `wait` is a valid mutable `SiftXWaitC`.
    assert!(unsafe { sift_xwait_note(&mut wait, 98) });
    assert_eq!(wait.n, 2);

    // SAFETY: `wait.xid` contains `wait.n` valid entries.
    let mut s1 = unsafe { sift_xstamp_pack(100, wait.xid.as_ptr(), wait.n) };
    // SAFETY: 1-element array pointer is valid.
    let s2 = unsafe { sift_xstamp_pack(105, [104u32].as_ptr(), 1) };
    assert_eq!(s1.next, 101);
    // SAFETY: `s1` and `s2` are valid references.
    assert!(unsafe { sift_xstamp_union(&mut s1, &s2) });
    assert_eq!(s1.next, 106);
    assert_eq!(s1.base, 104);
    assert_ne!(s1.open, 0);

    let bk = [
        BoundKeyC { k: [10, i64::MIN, i64::MIN], nul: [false; 3], has_tid: false, tid: 0, rows: 100 },
        BoundKeyC { k: [20, i64::MIN, i64::MIN], nul: [false; 3], has_tid: false, tid: 0, rows: 100 },
    ];
    let cmp_ord =
        // SAFETY: pointers refer to valid `BoundKeyC` elements.
        unsafe { sift_colk_bound_order((&raw const bk[0]).cast(), (&raw const bk[1]).cast()) };
    assert!(cmp_ord < 0);
    let mut depth = 0u32;
    // SAFETY: `bk` has 2 elements and `depth` is valid for writes.
    let pick = unsafe { sift_colk_slice_bound(bk.as_ptr(), 2, 1, 2, 12, &mut depth) };
    assert!(!pick.is_null());
    assert_eq!(depth, 1);
    assert!(sift_colk_cut_near(120, 100, 12, true));
    assert!(!sift_colk_cut_near(105, 100, 12, true));
    assert_eq!(sift_colk_unit_rows(0), 1024);
    assert_eq!(sift_colk_unit_rows(10), 64);

    let dist = sift_rs_f1_tbl_window_distinct(10.0, 10_000.0, true);
    assert!(dist > 1.0 && dist <= 10.0);
    assert!(sift_rs_f1_tbl_index_price(false, 0.5, 10_000.0, 100.0, 0.9, 10.0, 50.0) > 0.0);
    assert!(sift_rs_f1_tbl_bitmap_price(10_000.0, 100.0, 10.0) > 0.0);
    assert!(sift_rs_f1_tbl_seq_cost_add(10_000.0, 5000.0, 10_000.0) > 0.0);

    let _ = (SiftXStampC::default(), ptr::null::<u8>());
}

#[test]
fn mirror_and_misc_state_work() {
    let mut blk = [0u8; 64];
    let payload = *b"0123456789abcdef";
    let r = MirrorRange { off: 100, len: 16, at: 40 };
    blk[40..56].copy_from_slice(&payload);
    blk[24..32].copy_from_slice(&r.off.to_le_bytes());
    blk[32..36].copy_from_slice(&r.len.to_le_bytes());
    blk[36..40].copy_from_slice(&r.at.to_le_bytes());
    let sum = seg_mirror_sum(&blk[24..56]);
    blk[0..4].copy_from_slice(&0x3152_524Du32.to_le_bytes());
    blk[4..8].copy_from_slice(&1u32.to_le_bytes());
    blk[8..16].copy_from_slice(&56u64.to_le_bytes());
    blk[16..24].copy_from_slice(&sum.to_le_bytes());

    let mirror = Mirror::parse(&blk, 1000).unwrap().unwrap();
    assert!(mirror.is_sound());
    assert_eq!(mirror.find(104, 8), Some(&blk[44..52]));
    assert_eq!(mirror.find(120, 4), None);

    wbuf_xst_forget();
    assert_eq!(sift_rs_f1_wbuf_xst_cached(42), 0xFF);
    sift_rs_f1_wbuf_xst_store(42, 1);
    assert_eq!(sift_rs_f1_wbuf_xst_cached(42), 1);
    wbuf_xst_forget();
    assert_eq!(sift_rs_f1_wbuf_xst_cached(42), 0xFF);

    sift_rs_f1_track_made_push(999, 5);
    assert!(sift_rs_f1_track_made_before(999, 5));
    assert!(!sift_rs_f1_track_made_before(999, 4));

    assert!(sift_rs_f1_maint_tick_due(777, 1_000_000, 100_000));
    assert!(!sift_rs_f1_maint_tick_due(777, 1_050_000, 100_000));
    assert!(sift_rs_f1_maint_tick_due(777, 1_100_000, 100_000));

    unsafe extern "C" fn stub_leaf_keys(
        _leaf: core::ffi::c_int,
        _arg: *const core::ffi::c_void,
        lo: *mut i64,
        hi: *mut i64,
        is_null: *mut bool,
    ) -> bool {
        // SAFETY: caller provides valid output pointers.
        unsafe {
            *lo = 10;
            *hi = 20;
            *is_null = false;
        }
        true
    }
    let cut = [0i32];
    // SAFETY: all-zero `SiftKeyRangeC` is valid.
    let mut kr: SiftKeyRangeC = FromZeros::new_zeroed();
    // SAFETY: `cut` has 1 entry and `kr` is writable.
    assert!(unsafe { sift_rs_f1_key_range_build(cut.as_ptr(), 1, Some(stub_leaf_keys), ptr::null(), &mut kr) });
    assert_eq!(kr.keys.lo.ncomp, 1);
    assert!(!kr.shared);
}

fn overlong(continued: usize, last: u8) -> Vec<u8> {
    [vec![0x80; continued], vec![last]].concat()
}

#[cfg(feature = "host-pg")]
#[test]
fn write_buffer_numbers_above_64_bits_are_refused() {
    use sift_pg_f1::wbuf::get_varint_slice;
    let read = |b: &[u8]| get_varint_slice(b).map(|(rest, x)| (rest.len(), x));
    let largest = [vec![0xFF; 9], vec![1]].concat();
    for (bytes, expected) in [
        (vec![0xAC, 0x02, 0x55], Some((1, 300))),
        (largest, Some((0, u64::MAX))),
        (overlong(9, 2), None),
        (overlong(10, 0), None),
        (vec![0x80], None),
        (vec![], None),
    ] {
        assert_eq!(read(&bytes), expected, "{bytes:x?}");
    }
}

#[test]
fn stored_cubes_with_numbers_that_do_not_fit_are_refused() {
    let mut col = SiftColDef::default();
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
    let accepts = |leaf: &[u8], key: &[u8], sum: &[u8]| {
        let body = [&[1, 1, 0, 0], key, &[1, 1], sum].concat();
        let cube = [&[1], leaf, &[body.len() as u8], &body].concat();
        let mut raised = false;
        unsafe {
            sift_cpagg_leaves(Some(sift_pg_f1::abi::F1SchemaView::from_ref(&schema)), &cube, &[], &raw mut raised)
        }
    };
    for (leaf, key, sum, expected) in [
        (vec![0], vec![4], vec![6], true),
        (vec![0], overlong(9, 1), overlong(18, 3), true),
        (overlong(9, 2), vec![4], vec![6], false),
        (vec![0], overlong(9, 2), vec![6], false),
        (vec![0], vec![4], overlong(18, 4), false),
    ] {
        assert_eq!(accepts(&leaf, &key, &sum), expected, "{leaf:x?} {key:x?} {sum:x?}");
    }
}

#[cfg(feature = "host-pg")]
#[test]
fn a_cache_of_groups_that_holds_none_has_no_age() {
    use sift_pg_col::scope::journal::{sift_rs_sj_groups_evict_one, sift_rs_sj_groups_oldest};
    assert_eq!(sift_rs_sj_groups_oldest(), u64::MAX);
    assert!(!sift_rs_sj_groups_evict_one());
}

#[cfg(feature = "host-pg")]
#[test]
fn write_buffer_order_ignores_token_padding() {
    use sift_pg_f1::wbuf::SiftCWbufTokenC;
    use std::hash::{DefaultHasher, Hash, Hasher};

    #[repr(C)]
    struct Image {
        serial: u64,
        fills: u32,
        tail: u32,
    }
    fn token(image: &Image) -> &SiftCWbufTokenC {
        const { assert!(size_of::<Image>() == size_of::<SiftCWbufTokenC>()) };
        // SAFETY: both C layouts start with the serial and fill count, and Image initializes the tail.
        unsafe { &*core::ptr::from_ref(image).cast() }
    }
    let hash = |t: &SiftCWbufTokenC| {
        let mut h = DefaultHasher::new();
        core::slice::from_ref(t).hash(&mut h);
        h.finish()
    };
    let a = Image { serial: 17, fills: 3, tail: 0 };
    let b = Image { tail: u32::MAX, ..a };
    assert_ne!(a.tail, b.tail);
    assert_eq!(token(&a), token(&b));
    assert_eq!(hash(token(&a)), hash(token(&b)));
    assert_ne!(token(&a), token(&Image { serial: 18, ..a }));
    assert_ne!(token(&a), token(&Image { fills: 4, ..a }));
}
