//! Live FFI integration tests (`col-api`, `table-*`, `f1-*`).
#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;
#[path = "common/try_call.rs"]
mod try_call;

use core::ffi::{CStr, c_char, c_void};

use core::ptr;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::col::{SIFT_COLS_STR, SIFT_COLT_UUID};

use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf, SiftStatus};
use sift_f1_store::live::{check_rank_run, check_region_header, live2_bounds_cap, unpack_bits};
use sift_pg_base::abi::engine::SiftLive2HeaderDataC;
use sift_pg_base::zero::FromZeros;
use sift_pg_bm25::bmw128::sift_live2_bounds_checksum;
use sift_pg_table::col::api::{
    SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_INT4, SiftArrImg, SiftArrStep, SiftColDef, cschema_serialize_vec,
    sift_cschema_nconn, sift_cschema_nscope, sift_cschema_parse, sift_rs_cschema_create, sift_rs_ident_take,
};
use sift_pg_table::col::dict::{cdict_release, cdict_reset, sift_cdict_create, sift_cdict_find, sift_rs_cdict_intern};
use sift_pg_table::col::dict_order::{cdict_sort, sift_cdict_find_ordered, sift_cdict_str, sift_cstr_cmp};
use sift_pg_table::col::dict_parse::sift_rs_cdict_parse;
use sift_pg_table::col::dict_ser::{DICT_LOOKUP, DICT_PLAIN};
use sift_pg_table::col::gorder::meta::sift_cgord_layout_parse;
use sift_pg_table::col::gorder::meta::sift_cgord_layout_pick;
use sift_pg_table::col::gquant::{sift_gq_decode, sift_gq_encode, sift_gq_kmax};
use sift_pg_table::col::ktab::{
    SIFT_COL_MAX_COLS, SiftCHistDimC, sift_ktab_add, sift_ktab_begin, sift_ktab_check, sift_ktab_decode,
};
use sift_pg_table::col::live::{SiftSegEntryC, dir_clear_order_rs};
use sift_pg_table::col::point::{sift_cpoint_hash, sift_cpoint_syntax};
use sift_pg_table::col::runs::{
    PaggColumn, sift_crun_build, sift_crun_entries, sift_crun_head, sift_crun_matches, sift_crun_syntax,
};
use sift_pg_table::col::setsum::{sift_cset_build, sift_cset_keys_syntax, sift_cset_leaf_ok, sift_cset_pres_leaf_ok};
use sift_pg_table::col::setsum_query::{matches_keys, open_set, sift_cset_may_hold};
use sift_pg_table::row::cost_opts::{
    sift_rs_tbl_clamp_row_est, sift_rs_tbl_f1_opt_find, sift_rs_tbl_f1_opt_int_text, sift_rs_tbl_f2_check_compression,
    sift_tbl_f2_option_known,
};
use sift_pg_table::row::state::{
    PG_TM_DELETED, PG_TM_OK, PG_TM_SELF_MODIFIED, PG_TM_UPDATED, SiftRowStateC, SiftRsRowStateJudgeArgs,
    SiftRsRowSysattrFinalizeArgs, sift_rs_row_state_judge, sift_rs_row_sysattr_finalize,
};

#[link(name = "lz4")]
#[link(name = "zstd")]
unsafe extern "C" {}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
static MyProcPid: i32 = i32::MAX;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
extern "C" fn sift_host_interrupt_pending() -> bool {
    std::process::abort()
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
extern "C" fn sift_host_check_interrupts(_: *mut SiftErrBuf) -> SiftStatus {
    std::process::abort()
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_codec_context() -> *mut HostMemCtx {
    ptr::null_mut()
}

/// No test here grows a string buffer of the server.
#[unsafe(no_mangle)]
extern "C" fn appendBinaryStringInfo(_buffer: *mut c_void, _data: *const c_void, _len: i32) {
    std::process::abort();
}

/// Test-only C-ABI allocator stub matching `sift_host_alloc`.
///
/// # Safety
/// Caller upholds `sift_host_alloc` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_alloc(
    _cx: *mut HostMemCtx,
    _tracker: *mut HostMemTracker,
    bytes: usize,
    align: usize,
    zero: bool,
    _err: *mut SiftErrBuf,
) -> *mut c_void {
    let a = align.max(8).next_power_of_two();
    let total = (bytes.max(1) + 16 + a - 1) & !(a - 1);
    let Ok(layout) = Layout::from_size_align(total, a) else {
        return ptr::null_mut();
    };
    // SAFETY: test allocator stub prepends 16-byte header `(total, align)`.
    let base = unsafe { if zero { alloc_zeroed(layout) } else { alloc(layout) } };
    if base.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `total >= 16` and `a >= 8`.
    unsafe {
        *base.cast::<usize>() = total;
        *base.add(8).cast::<usize>() = a;
        base.add(16).cast::<c_void>()
    }
}

thread_local! {
    static FAIL_REALLOC: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

/// Test-only C-ABI reallocator stub matching `sift_host_realloc`.
///
/// # Safety
/// `ptr_in` must be null or returned by `sift_host_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_realloc(
    ptr_in: *mut c_void,
    tracker: *mut HostMemTracker,
    new_bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let remaining = FAIL_REALLOC.get();
    FAIL_REALLOC.set(remaining.saturating_sub(1));
    if remaining == 1 {
        unsafe { (*err).set(SiftStatus::ErrOom, "out of memory", "", "") };
        return ptr::null_mut();
    }
    // SAFETY: allocates fresh block and copies old payload.
    let dst = unsafe { sift_host_alloc(ptr::null_mut(), tracker, new_bytes, 8, false, err) };
    if dst.is_null() || ptr_in.is_null() {
        return dst;
    }
    // SAFETY: reads header from `ptr_in - 16`.
    let old_total = unsafe { *ptr_in.cast::<u8>().sub(16).cast::<usize>() };
    let old_len = old_total.saturating_sub(16);
    // SAFETY: disjoint buffers.
    unsafe {
        ptr::copy_nonoverlapping(ptr_in.cast::<u8>(), dst.cast::<u8>(), old_len.min(new_bytes));
        sift_host_free(ptr_in);
    }
    dst
}

/// Test-only C-ABI deallocator stub matching `sift_host_free`.
///
/// # Safety
/// `ptr_in` must be null or returned by `sift_host_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(ptr_in: *mut c_void) {
    if ptr_in.is_null() {
        return;
    }
    // SAFETY: header written by `sift_host_alloc`.
    unsafe {
        let base = ptr_in.cast::<u8>().sub(16);
        let total = *base.cast::<usize>();
        let a = *base.add(8).cast::<usize>();
        if let Ok(layout) = Layout::from_size_align(total, a) {
            dealloc(base, layout);
        }
    }
}

/// Test-only FNV-1a 32-bit hash stub of `hash_bytes`.
///
/// # Safety
/// `data` must be readable for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hash_bytes(data: *const u8, len: i32) -> u32 {
    let mut h: u32 = 2_166_136_261;
    if len == 0 || data.is_null() {
        return h;
    }
    // SAFETY: caller guarantees `data` readable for `len` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(data, len as usize) };
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(16_777_619);
    }
    h
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_limit_get(_name: *const c_char, def: i64) -> i64 {
    def
}

#[test]
fn ident_schema_and_arr_img_roundtrip() {
    let input = c"  \"Order Date\" , price ";
    let mut p = input.as_ptr();
    let mut eb = SiftErrBuf::default();
    // SAFETY: valid C strings and writable `eb`.
    let tok = unsafe { sift_rs_ident_take(&mut p, c",".as_ptr(), &mut eb) };
    assert!(!tok.is_null());
    // SAFETY: `tok` is NUL-terminated.
    assert_eq!(unsafe { CStr::from_ptr(tok) }.to_bytes(), b"Order Date");
    // SAFETY: `tok` came from `sift_host_alloc`.
    unsafe { sift_host_free(tok.cast()) };

    let bad = c"\"unclosed";
    let mut bp = bad.as_ptr();
    // SAFETY: valid C string and writable `eb`.
    let err_tok = unsafe { sift_rs_ident_take(&mut bp, c",".as_ptr(), &mut eb) };
    assert!(err_tok.is_null());
    assert_eq!(eb.status, SiftStatus::ErrInvalidParam as u32);

    let defs = [integer_key()];
    // SAFETY: valid def slice.
    let schema = unsafe { sift_rs_cschema_create(ptr::null_mut(), defs.as_ptr(), 1, &mut eb) };
    let schema = unsafe { schema.as_ref() }.expect("created schema");
    assert_eq!(sift_cschema_nconn(Some(schema)), 0);
    assert_eq!(sift_cschema_nscope(Some(schema)), 0);
    assert_eq!(sift_cschema_nconn(None), 0);
    assert_eq!(sift_cschema_nscope(None), 0);
    assert!(cschema_serialize_vec(None).is_empty());
    let def = &schema.cols()[0];
    assert!(unsafe { sift_cset_pres_leaf_ok(Some(schema), def) });
    assert!(!unsafe { sift_cset_leaf_ok(None, def) });
    let mut uuid = *def;
    uuid.store = SIFT_COLS_STR;
    uuid.col_type = SIFT_COLT_UUID;
    assert!(unsafe { sift_cset_leaf_ok(None, &uuid) });
    let mut layout = [0];
    let names = [c"id".as_ptr()];
    let err = unsafe { sift_cgord_layout_parse(c"compact: id".as_ptr(), schema, names.as_ptr(), layout.as_mut_ptr()) };
    assert!(err.is_null());
    assert_ne!(layout[0], 0);
    let wire = cschema_serialize_vec(Some(schema));
    // SAFETY: valid wire buffer.
    let parsed = unsafe { sift_cschema_parse(ptr::null_mut(), wire.as_ptr().cast(), wire.len()) };
    assert!(!parsed.is_null());
    // SAFETY: both schemas valid.
    assert_eq!(unsafe { (*parsed).hash }, schema.hash);

    // Construct a minimal PostgreSQL int4[] ArrayType image: [10, 20].
    let mut img = Vec::new();
    let total_len: u32 = 16 + 8 + 8;
    img.extend_from_slice(&(total_len << 2).to_le_bytes()); // vl_len_
    img.extend_from_slice(&1i32.to_le_bytes()); // ndim = 1
    img.extend_from_slice(&0i32.to_le_bytes()); // dataoffset = 0 (no nulls)
    img.extend_from_slice(&23u32.to_le_bytes()); // INT4OID
    img.extend_from_slice(&2i32.to_le_bytes()); // dim = 2
    img.extend_from_slice(&1i32.to_le_bytes()); // lbound = 1
    img.extend_from_slice(&10i32.to_le_bytes());
    img.extend_from_slice(&20i32.to_le_bytes());

    let mut arr = SiftArrImg::open(2, &img).unwrap();
    assert_eq!(arr.step(), SiftArrStep::Integer(10));
    assert_eq!(arr.step(), SiftArrStep::Integer(20));
    assert_eq!(arr.step(), SiftArrStep::End);
    assert!(SiftArrImg::open(2, &img[..31]).is_none());
    img[8..12].copy_from_slice(&32u32.to_le_bytes());
    img[12..16].copy_from_slice(&25u32.to_le_bytes());
    img[24] = 2;
    img.extend_from_slice(&[5, b'x']);
    img[..4].copy_from_slice(&(34u32 << 2).to_le_bytes());
    let kind = sift_pg_base::abi::consts_shared::SIFT_ARR_TEXT;
    let mut arr = SiftArrImg::open(kind, &img).unwrap();
    assert_eq!(arr.step(), SiftArrStep::Null);
    assert_eq!(arr.step(), SiftArrStep::Text(b"x"));
    assert_eq!(arr.step(), SiftArrStep::End);
    img[32] = 7;
    let mut arr = SiftArrImg::open(kind, &img).unwrap();
    assert_eq!(arr.step(), SiftArrStep::Null);
    assert_eq!(arr.step(), SiftArrStep::Bad);
}

#[test]
fn table_cost_options_and_row_state_verdicts() {
    assert_eq!(sift_rs_tbl_clamp_row_est(0.2), 1.0);
    assert_eq!(sift_rs_tbl_clamp_row_est(42.6), 43.0);

    // SAFETY: valid C strings.
    unsafe {
        assert!(sift_tbl_f2_option_known(c"compression".as_ptr()));
        assert!(sift_tbl_f2_option_known(c"write_buffer_limit".as_ptr()));
        assert!(!sift_tbl_f2_option_known(c"no_such_opt".as_ptr()));
        assert!(sift_rs_tbl_f2_check_compression(c"lz4"));
        assert!(!sift_rs_tbl_f2_check_compression(c"bogus_algo"));
        assert_eq!(sift_rs_tbl_f1_opt_find(c"write_buffer_limit"), 0);
        assert_eq!(sift_rs_tbl_f1_opt_find(c"key_order"), 16);
        assert_eq!(sift_rs_tbl_f1_opt_find(c"missing"), -1);
        let kb = sift_rs_tbl_f1_opt_int_text(4096, 1);
        assert_eq!(kb, "4MB");
    }

    let mut rs =
        SiftRowStateC { found: true, xmin: 10, cmin: 0, xmax: 0, cmax: 0, has_succ: false, succ: 0, part_id: 1 };
    let mut ox = 0u32;
    let mut oc = 0u32;
    let mut ot = 0u64;
    // SAFETY: valid stack pointers.
    {
        assert_eq!(
            sift_rs_row_state_judge(SiftRsRowStateJudgeArgs {
                rs: &rs,
                cid: 1,
                tid: 100,
                xmin_is_cur: false,
                xmin_in_prog: false,
                xmin_committed: true,
                xmax_is_cur: false,
                xmax_in_prog: false,
                out_xmax: &mut ox,
                out_cmax: &mut oc,
                out_ctid: &mut ot
            }),
            PG_TM_OK
        );
        rs.xmax = 12;
        rs.cmax = 3;
        rs.has_succ = true;
        rs.succ = 200;
        assert_eq!(
            sift_rs_row_state_judge(SiftRsRowStateJudgeArgs {
                rs: &rs,
                cid: 1,
                tid: 100,
                xmin_is_cur: false,
                xmin_in_prog: false,
                xmin_committed: true,
                xmax_is_cur: false,
                xmax_in_prog: false,
                out_xmax: &mut ox,
                out_cmax: &mut oc,
                out_ctid: &mut ot
            }),
            PG_TM_UPDATED
        );
        assert_eq!(ot, 200);
        assert_eq!(
            sift_rs_row_state_judge(SiftRsRowStateJudgeArgs {
                rs: &rs,
                cid: 2,
                tid: 100,
                xmin_is_cur: false,
                xmin_in_prog: false,
                xmin_committed: true,
                xmax_is_cur: true,
                xmax_in_prog: false,
                out_xmax: &mut ox,
                out_cmax: &mut oc,
                out_ctid: &mut ot
            }),
            PG_TM_SELF_MODIFIED
        );
        rs.found = false;
        assert_eq!(
            sift_rs_row_state_judge(SiftRsRowStateJudgeArgs {
                rs: &rs,
                cid: 1,
                tid: 100,
                xmin_is_cur: false,
                xmin_in_prog: false,
                xmin_committed: false,
                xmax_is_cur: false,
                xmax_in_prog: false,
                out_xmax: &mut ox,
                out_cmax: &mut oc,
                out_ctid: &mut ot
            }),
            PG_TM_DELETED
        );
        let mut sys =
            SiftRowStateC { found: true, xmin: 10, cmin: 0, xmax: 0, cmax: 0, has_succ: false, succ: 0, part_id: 1 };
        sift_rs_row_sysattr_finalize(SiftRsRowSysattrFinalizeArgs {
            s: &mut sys,
            held_locker: 0,
            seen_found: true,
            seen_xid: 15,
            seen_cid: 2,
            newest_found: true,
            newest_xid: 16,
            newest_cid: 1,
        });
        assert_eq!(sys.xmin, 15);
        assert_eq!(sys.xmax, 16);
    }
}

#[test]
fn dictionary_offsets_and_order() {
    let parse = |words: &[u32]| {
        let mut used = 0;
        let data: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let mut err = SiftErrBuf::default();
        let d = unsafe { sift_rs_cdict_parse(ptr::null_mut(), data.as_ptr(), data.len(), &mut used, &mut err) };
        (d, used)
    };
    for offsets in [[1, 1, 2], [0, 3, 2], [0, 1, 5]] {
        let [a, b, c] = offsets;
        assert!(parse(&[DICT_PLAIN, 2, a, b, c, 0x6162]).0.is_null());
    }
    let mut words = [DICT_LOOKUP, 2, 1, 2, 0, 6, 2 << 16, 0x6162, 1, 0];
    let (d, used) = parse(&words);
    assert!(!d.is_null());
    assert_eq!(used, core::mem::size_of_val(&words));
    unsafe {
        assert_eq!(sift_cdict_find_ordered(&*d, b"a"), 1);
        assert_eq!(sift_cdict_find_ordered(&*d, b"b"), 0);
        sift_host_free((*d).off.cast());
        sift_host_free((*d).sorted.cast());
        sift_host_free((*d).bytes.cast());
        sift_host_free(d.cast());
    }
    words[9] = 2;
    assert!(parse(&words).0.is_null());
}

#[test]
fn f1_gquant_runs_setsum_dict_gorder_and_live() {
    // 1. gquant roundtrip
    let keys: Vec<i64> = (0..64).map(|i| 1000 + i * 7).collect();
    let mut gq_blob: Vec<u8> = Vec::new();
    let gq_len = sift_gq_encode(&keys, 4, &mut gq_blob);
    assert_eq!(gq_len as usize, gq_blob.len());
    let mut kmin = vec![0i64; 64];
    let sh = sift_gq_decode(&gq_blob, keys[0], &mut kmin).unwrap();
    for (i, &k) in keys.iter().enumerate() {
        assert!(kmin[i] <= k && k <= sift_gq_kmax(kmin[i], sh));
    }

    // 2. runs roundtrip
    let mut def = SiftColDef::default().with_path_cstr(c"").with_name_cstr(c"x");
    def.parent = -1;
    def.kind = SIFT_COLK_SCALAR;
    def.store = SIFT_COLS_INT;
    def.attno = 1;
    def.col_type = SIFT_COLT_INT4;
    let rkeys = [30i64, 10, 20, 10];
    let rcol = PaggColumn { keys: &rkeys, nulls: None, ovf: None, n: 4, ready: true, ranged: false, lo: 0, hi: 0 };
    let run_blob = sift_crun_build(&def, &rcol, &[]).unwrap();
    let run = sift_crun_head(&run_blob, run_blob.len() as u32, 4).unwrap();
    let mut ords = [0u32; 4];
    assert!(sift_crun_entries(&run, &run_blob[16..], 0, &mut ords));
    assert_eq!(ords, [1, 3, 2, 0]);
    assert!(sift_crun_entries(&run, &run_blob[16..], 1, &mut ords[..2]));
    assert_eq!(ords[..2], [3, 2]);
    assert!(!sift_crun_entries(&run, &run_blob[16..18], 1, &mut ords[..2]));
    assert!(sift_crun_matches(&def, &rcol, &[], &run_blob));
    // SAFETY: valid syntax string.
    assert!(unsafe { sift_crun_syntax(c"a, b".as_ptr()) }.is_null());

    // 3. setsum roundtrip
    let skeys = [10i64, 20, 50, 100];
    let set_blob = sift_cset_build(&skeys, 32).unwrap();
    let cset = open_set(&set_blob).unwrap();
    assert!(sift_cset_may_hold(&cset, 20, 20));
    assert!(!sift_cset_may_hold(&cset, 21, 49));
    assert!(matches_keys(&cset, &skeys));
    unsafe {
        assert!(sift_cset_keys_syntax(c"auto: a, b".as_ptr()).is_null());
        assert!(sift_cpoint_syntax(c"auto: a, b".as_ptr()).is_null());
    }
    assert_ne!(sift_cpoint_hash(1), sift_cpoint_hash(2));

    // 4. dict create/intern/find
    // SAFETY: valid test allocator.
    unsafe {
        let d = sift_cdict_create(ptr::null_mut());
        assert!(!d.is_null());
        let mut eb = SiftErrBuf::default();
        let c0 = sift_rs_cdict_intern(d, c"alpha".as_ptr(), 5, &mut eb);
        let c1 = sift_rs_cdict_intern(d, c"beta".as_ptr(), 4, &mut eb);
        let c0b = sift_rs_cdict_intern(d, c"alpha".as_ptr(), 5, &mut eb);
        assert_eq!(c0, 0);
        assert_eq!(c1, 1);
        assert_eq!(c0b, 0);
        assert_eq!(sift_cdict_find(d, c"beta".as_ptr(), 4), 1);
        let mut slen = 0u32;
        let sp = sift_cdict_str(d, 1, &mut slen);
        assert_eq!(slen, 4);
        assert_eq!(sift_cstr_cmp(sp, slen, c"beta".as_ptr(), 4), 0);
        assert_eq!(sift_rs_cdict_intern(d, c"".as_ptr(), 0, &mut eb), 2);
        cdict_sort(&mut *d);
        for (key, code) in [(b"".as_slice(), 2), (b"alpha", 0), (b"b", -1), (b"beta", 1), (b"z", -1)] {
            assert_eq!(sift_cdict_find_ordered(&*d, key), code);
        }
        for clear in [cdict_reset, cdict_release] {
            clear(&mut *d);
            assert_eq!(sift_cdict_find(d, c"beta".as_ptr(), 4), -1);
            assert_eq!(sift_rs_cdict_intern(d, c"beta".as_ptr(), 4, &mut eb), 0);
            assert_eq!(sift_cdict_find(d, c"beta".as_ptr(), 4), 0);
        }
    }

    // 5. gorder layout & live checks
    assert_eq!(sift_cgord_layout_pick(1, 100), 0);
    // SAFETY: syntax-only parse.
    let g_err = unsafe { sift_cgord_layout_parse(c"compact".as_ptr(), ptr::null(), ptr::null(), ptr::null_mut()) };
    assert!(g_err.is_null());

    let segs = [
        SiftSegEntryC {
            r#gen: 1,
            kind: 1,
            format: 1,
            flags: 0,
            header_blk: 2,
            sb_lo: 0,
            sb_hi: 1,
            reserved: 0,
            pad: 0,
            ndocs: 10,
            sum_dl: 10,
            bytes: 100,
        },
        SiftSegEntryC {
            r#gen: 2,
            kind: 1,
            format: 1,
            flags: 0x0008,
            header_blk: 3,
            sb_lo: 0,
            sb_hi: 1,
            reserved: 0,
            pad: 0,
            ndocs: 10,
            sum_dl: 10,
            bytes: 100,
        },
    ];
    assert_eq!(dir_clear_order_rs(&segs).collect::<Vec<_>>(), [1, 0]);
    assert!(check_rank_run(1, 4, 64).is_ok());
    assert!(check_rank_run(0, 4, 64).is_err());
    assert_eq!(unsafe { sift_live2_bounds_checksum(ptr::null(), 0) }, 2_166_136_261);
    assert!(live2_bounds_cap(10, 10) > 0);
    let raw = [0b1010_1100u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(unpack_bits(raw, 2, 4).next(), Some(0b1011));
    let lh = SiftLive2HeaderDataC {
        nsb: 2,
        ndead: 0,
        dead_dl: 0,
        nslots: 4,
        tbl_ndead: 0,
        reg_off: 48 + 8,
        rows_off: 48 + 8 + 24,
        tbl_off: 48 + 8 + 24,
    };
    assert!(check_region_header(&lh, 1, 2, 10).is_ok());
    assert!(check_region_header(&lh, 1, 3, 10).is_err());
}

fn integer_key() -> SiftColDef {
    let mut def = SiftColDef::default().with_path_cstr(c"").with_name_cstr(c"id");
    def.parent = -1;
    def.kind = SIFT_COLK_SCALAR;
    def.store = SIFT_COLS_INT;
    def.attno = 1;
    def.col_type = SIFT_COLT_INT4;
    def
}
#[test]
fn key_table_growth_error() {
    let defs = [integer_key()];
    let mut eb = SiftErrBuf::default();
    let keys: Vec<i64> = (0..257).collect();
    let col = PaggColumn {
        keys: &keys,
        nulls: None,
        ovf: None,
        n: keys.len() as u32,
        ready: true,
        ranged: false,
        lo: 0,
        hi: 0,
    };
    let context = 0u8;
    unsafe {
        let cx = &*ptr::from_ref(&context).cast::<HostMemCtx>();
        let schema = sift_rs_cschema_create(cx.as_ptr(), defs.as_ptr(), 1, &mut eb);
        let schema = schema.as_ref().unwrap();
        for failure in [1, 2] {
            let kt = sift_ktab_begin(schema, &[true; SIFT_COL_MAX_COLS], cx).unwrap().unwrap();
            FAIL_REALLOC.set(failure);
            let error = sift_ktab_add(kt, &[col], col.n).unwrap_err();
            assert_eq!(error.status(), SiftStatus::ErrOom);
            let last = PaggColumn { keys: &keys[256..], n: 1, ..col };
            sift_ktab_add(kt, &[last], 1).unwrap();
            let mut dim = SiftCHistDimC::new_zeroed();
            dim.ngroups = col.n;
            dim.key = keys.as_ptr().cast_mut();
            let mut counts = vec![1; keys.len()];
            dim.count = counts.as_mut_ptr();
            assert!(sift_ktab_check(Some(kt), Some(&dim)));
        }
        let mut bytes = [0u8; 32];
        bytes[4] = 1;
        let mut dim = SiftCHistDimC::new_zeroed();
        for end in 0..bytes.len() {
            assert_eq!(sift_ktab_decode(schema, &bytes[..end], cx, &mut dim), 0);
        }
        assert_eq!(sift_ktab_decode(schema, &bytes, cx, &mut dim), 32);
        bytes[28] = 1;
        assert_eq!(sift_ktab_decode(schema, &bytes, cx, &mut dim), 0);
    }
}

#[test]
fn quantized_partial_blocks_respect_output_length() {
    for n in [1, 7, 8, 17, 31, 32, 33, 63, 65] {
        let keys: Vec<_> = (0..n).map(|i| 31 + i as i64 * 7).collect();
        let mut bytes = vec![];
        sift_gq_encode(&keys, 4, &mut bytes);
        let mut out = vec![-1; n + 1];
        let shift = sift_gq_decode(&bytes, keys[0], &mut out[..n]).unwrap();
        assert_eq!(out[n], -1);
        for (k, lo) in keys.into_iter().zip(out.iter().copied()) {
            assert!((lo..=sift_gq_kmax(lo, shift)).contains(&k));
        }
        assert!(sift_gq_decode(&bytes[..bytes.len() - 1], 31, &mut out[..n]).is_none());
    }
}
#[test]
fn compact_group_offsets_and_windows() {
    use sift_pg_table::col::gorder::{dec::sift_cgord_group_bounds, read::*, seek::SiftCGOrdGrpC};
    let mut hdr = [SIFT_CGORD_MAGIC, SIFT_CGORD_VERSION_COMPACT, 3, 3, 1, SIFT_CGORD_ROWS_FINE, 1, 0];
    let bytes = |h: [u32; 8]| h.into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    let mut h = sift_cgord_head(&bytes(hdr), 128).unwrap();
    hdr[5] = 0;
    assert!(sift_cgord_head(&bytes(hdr), 128).is_none());
    h.ngroups = 2;
    h.gbits = 3;
    h.sbits = 2;
    let mut groups = [SiftCGOrdGrpC::default(); 2];
    assert!(sift_cgord_grp_unpack(&h, 10, 0, &[0x41, 2], &mut groups));
    assert_eq!((groups[0].group, groups[0].vcount, groups[1].group, groups[1].vcount), (11, 2, 12, 1));
    assert!(!sift_cgord_grp_unpack(&h, 10, 0, &[0x41], &mut groups));
    assert!(!sift_cgord_grp_unpack(&h, 10, 0, &[0x51, 1], &mut groups));
    let mut anchor = [0u8; 16];
    anchor[0] = 2;
    anchor[8] = 70;
    let (mut km, mut key, mut exact) = ([10, 12, 13, 14], [0; 4], [0]);
    assert!(sift_cgord_group_bounds(&mut km, &mut key, &mut exact, 10, &anchor, 1));
    assert_eq!((km, key[2], exact), ([10, 12, 70, 71], 70, [4]));
    anchor[0] = 4;
    assert!(!sift_cgord_group_bounds(&mut km, &mut key, &mut exact, 10, &anchor, 1));
    assert!(!sift_cgord_group_bounds(&mut km, &mut key, &mut exact, 10, &anchor[..15], 1));
}

#[test]
fn result_columns_check_width_before_reading_types() {
    use sift_pg_runtime::crt::host::sql::check_columns;

    let expected = [23, 25, 20];
    for width in [0, 1, 4, 1024] {
        let actual = (0usize..width).map(|_| panic!("read a column of a rejected row"));
        assert!(check_columns(actual, &expected, 2, 3).is_err());
    }
    assert!(check_columns([23, 25].into_iter(), &expected, 2, 3).is_ok());
    assert!(check_columns(expected.into_iter(), &expected, 2, 3).is_ok());
    assert!(check_columns([23, 20].into_iter(), &expected, 2, 3).is_err());
}
#[test]
fn summary_masks_stop_at_the_last_row() {
    let keys: Vec<_> = (0..65i64).collect();
    let mut kept = Vec::new();
    for width in [2, 8] {
        let mut nulls = vec![u64::MAX; width];
        nulls[0] = 1 << 63;
        let mut ovf = vec![u64::MAX; width];
        ovf[0] = 0;
        ovf[1] = !1;
        let col =
            PaggColumn { keys: &keys, n: 65, ready: true, nulls: Some(&nulls), ovf: Some(&ovf), ..Default::default() };
        assert!(col.has_nulls());
        assert!(!col.has_ovf());
        sift_pg_table::col::setsum::sift_cset_keys(&col, &mut kept);
        assert_eq!(kept, &keys[..63]);
    }
}
