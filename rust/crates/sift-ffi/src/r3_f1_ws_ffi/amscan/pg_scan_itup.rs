//! `SIFT_HOST_TRY`-guarded scan begin, index-tuple emission, and public C AM-scan
//! entrypoints for Format 1 (`src/host_pg/f1_leaf_a1.c` op 0 + `f1_leaf_a3.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColDef;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::flip2_f1::misc_state::SiftKeyRangeC;
use crate::flip7_core_root::col_types::{sift_col_key_numeric, sift_col_nan_numeric};
use crate::r3_ajsp_ffi::quar_orch::sift_index_known_out;
use crate::r3_core_ffi::errctx_extlock::{CErrCtx, sift_errctx_pop, sift_errctx_push};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, call3, call3_infallible, mcxt_reset, mcxt_switch, palloc_cur, pfree,
    rel_meta_info, repalloc, table_open,
};
use crate::r3_f1_bm_ffi::root::tomblog::sift_rs_col_log;
use crate::r3_f1_bm_ffi::track::track::sift_rs_col_track_own;
use crate::r3_f1_ct_ffi::core_f1_eng_tbl::sift_col_key_range;
use crate::r3_f1_ct_ffi::core_tomb_runtime::sift_tomb_empty;
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::sift_tomb_find;
use crate::r3_f1_ws_ffi::abi::{SiftColSelC, SiftColUnitC, SiftColVecC};
use crate::r3_f1_ws_ffi::amscan::amscan_core::{
    sift_rs_col_ambeginscan, sift_rs_col_amcanreturn, sift_rs_col_amendscan, sift_rs_col_ammarkpos,
    sift_rs_col_amrescan, sift_rs_col_amrestrpos, sift_rs_col_getbitmap_inner,
    sift_rs_col_gettuple_inner,
};
use crate::r3_f1_ws_ffi::amscan::pg_ops::{
    call1, call1_infallible, col_rel_scan_info, ensure_fetch_impl, form_index_tuple, inv_err,
    r3_d_ord_index_rel, scan_fields, status_from_res, tdesc_attr, test_flag,
};
use crate::r3_f1_ws_ffi::amscan::{
    COL_LAZY_MAX, ColScanOpaqueC, INDEX_MAX_KEYS, key_to_tid_d, tid_to_key_d,
};
use crate::r3_f1_ws_ffi::scan::point_scope::{
    sift_col_point_lazy, sift_col_point_tids, sift_col_wbuf_lookup_ok, sift_rs_col_wbuf_lookup,
};
use crate::r3_f1_ws_ffi::scan::read::ops::{sift_rs_col_read, sift_rs_col_read_text};
use crate::r3_f1_ws_ffi::scan::source::ops::{
    sift_col_covers, sift_rs_col_close, sift_rs_col_current, sift_rs_col_open,
};
use crate::r3_tbl2_ffi::col_am_preds::sift_col_preds_keep;

use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLT_DATE,
    SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8,
    SIFT_COLT_NUMERIC, SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_UUID,
};
use sift_abi::pg::{TEXTOID, UUIDOID, VARCHAROID};

use super::pg_ops::{
    SIFT_COLO_NOCHECKS, SIFT_COLO_NOWBUF, SIFT_COLO_POINT_LAZY, SIFT_COLO_POINT_TIDS,
    SIFT_COLO_POINTS, SIFT_TOMB_DELETES, SIFT_TOMB_LOCK, UUID_LEN,
};

unsafe fn am_scan_source(
    so: *mut ColScanOpaqueC,
    idx: *mut c_void,
    snap: *mut c_void,
    flags: u32,
    keys: *const SiftKeyRangeC,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `so` and `idx` are valid; uses Rust `sift_rs_col_*` source APIs.
    unsafe {
        if !(*so).src.is_null() {
            let mut cur = false;
            let mut eb = SiftErrBuf::zeroed();
            let st = sift_rs_col_current((*so).src, &mut cur, &mut eb);
            crate::r3_f1_bm_ffi::check_host_st(st, &eb)?;
            if (*so).sflags != flags
                || (*so).ssnap != snap
                || !cur
                || !sift_col_covers((*so).src, keys)
            {
                let st2 = sift_rs_col_close((*so).src, &mut eb);
                crate::r3_f1_bm_ffi::check_host_st(st2, &eb)?;
                (*so).src = ptr::null_mut();
                mcxt_reset((*so).scx);
            }
        }
        if (*so).src.is_null() {
            let mut out = ptr::null_mut();
            let mut eb = SiftErrBuf::zeroed();
            let st = sift_rs_col_open(
                (*so).heap,
                idx,
                snap,
                (*so).scx,
                flags,
                ptr::null(),
                keys,
                &mut out,
                &mut eb,
            );
            crate::r3_f1_bm_ffi::check_host_st(st, &eb)?;
            (*so).src = out;
            (*so).sflags = flags;
            (*so).ssnap = snap;
        }
        Ok((*so).src)
    }
}

pub(crate) unsafe fn r3_d_scan_begin_pg_try(
    scan: *mut c_void,
    lazy: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (so, idx, snap, _, _, nkeys, want_itup, is_mvcc) = unsafe { scan_fields(scan) };
        let old = unsafe { mcxt_switch((*so).cxt) };
        let body = (|| -> Result<(), SiftError> {
            let (cols, first_src, _, _, _, natts, ncols, rowkey) =
                unsafe { col_rel_scan_info(idx)? };
            let rm = unsafe { rel_meta_info(idx)? };
            // SAFETY: allocates arrays in `so->cxt` and initializes scan state.
            unsafe {
                let first_dst =
                    palloc_cur((natts + 1) as usize * size_of::<c_int>(), false)?.cast::<c_int>();
                ptr::copy_nonoverlapping(first_src, first_dst, (natts + 1) as usize);
                (*so).first = first_dst;
                (*so).natts = natts;
                let defs_dst = palloc_cur(ncols as usize * size_of::<SiftColDef>(), false)?
                    .cast::<SiftColDef>();
                ptr::copy_nonoverlapping(cols, defs_dst, ncols as usize);
                (*so).defs = defs_dst;
                (*so).preds = palloc_cur(nkeys.max(1) as usize * size_of::<SiftColPredC>(), false)?
                    .cast::<SiftColPredC>();
                if (*so).heap.is_null() {
                    (*so).heap = table_open(rm.indrelid, ACCESS_SHARE_LOCK)?;
                }
                let _ = test_flag(5, 0, idx);
                let mut rp = SiftF1APgReq::sub(2)
                    .i(1, 3)
                    .p(0, scan)
                    .p(1, (*so).defs.cast())
                    .i(2, ncols)
                    .p(2, (*so).first.cast())
                    .p(3, idx)
                    .p(4, (*so).preds.cast());
                call1(0, &mut rp)?;
                let sat = rp.b[0];
                let mut recheck = rp.b[1];
                (*so).npreds = if sat {
                    sift_col_preds_keep((*so).preds.cast(), nkeys)
                } else {
                    0
                };
                let mut wl: c_int = -1;
                if !want_itup {
                    for i in 0..(*so).npreds {
                        let pr = &*(*so).preds.add(i as usize);
                        let def = &*(*so).defs.add(pr.col as usize);
                        if sift_col_wbuf_lookup_ok(
                            ptr::from_ref(def).cast(),
                            ptr::from_ref(pr).cast(),
                        ) && (wl < 0 || pr.nvals < (*(*so).preds.add(wl as usize)).nvals)
                        {
                            wl = i;
                        }
                    }
                }
                (*so).log = ptr::null_mut();
                if !test_flag(2, 0, ptr::null_mut()) && rowkey && is_mvcc {
                    let mut log_p = ptr::null_mut();
                    let mut eb = SiftErrBuf::zeroed();
                    let st = sift_rs_col_log(idx, true, &mut log_p, &mut eb);
                    crate::r3_f1_bm_ffi::check_host_st(st, &eb)?;
                    if !log_p.is_null()
                        && !sift_tomb_empty(log_p.cast())
                        && !sift_rs_col_track_own(log_p)
                    {
                        (*so).log = log_p;
                    }
                }
                let flags = SIFT_COLO_NOCHECKS
                    | SIFT_COLO_POINTS
                    | if wl >= 0 { SIFT_COLO_NOWBUF } else { 0 }
                    | if want_itup {
                        0
                    } else {
                        SIFT_COLO_POINT_TIDS | if lazy { SIFT_COLO_POINT_LAZY } else { 0 }
                    };
                let has_kr = sat
                    && sift_col_key_range(
                        idx,
                        (*so).preds.cast(),
                        (*so).npreds,
                        ptr::addr_of_mut!((*so).keys).cast(),
                    );
                let kr_ptr = if has_kr {
                    ptr::addr_of!((*so).keys)
                } else {
                    ptr::null()
                };
                (*so).src = am_scan_source(so, idx, snap, flags, kr_ptr)?;
                if sat {
                    let mut wt: *mut CItemPointerData = ptr::null_mut();
                    let mut nw: u32 = 0;
                    if wl >= 0 {
                        let mut eb = SiftErrBuf::zeroed();
                        let st = sift_rs_col_wbuf_lookup(
                            (*so).src,
                            (*so).preds.add(wl as usize),
                            (*so).cxt,
                            &mut nw,
                            &mut wt,
                            &mut eb,
                        );
                        crate::r3_f1_bm_ffi::check_host_st(st, &eb)?;
                    }
                    let mut rb = SiftF1APgReq::sub(2)
                        .i(1, 4)
                        .i(2, 4)
                        .p(0, (*so).src)
                        .p(1, (*so).preds.cast())
                        .i(3, (*so).npreds);
                    call1(0, &mut rb)?;
                    let tids = sift_col_point_tids((*so).src, ptr::addr_of_mut!((*so).ndtids));
                    if !tids.is_null() {
                        let nt = (*so).ndtids as usize;
                        let dst = palloc_cur(nt * size_of::<CItemPointerData>(), false)?
                            .cast::<CItemPointerData>();
                        for i in 0..nt {
                            *dst.add(i) = key_to_tid_d(*tids.add(i));
                        }
                        (*so).dtids = dst;
                        recheck = true;
                    }
                    if !wt.is_null() {
                        let tot = ((*so).ndtids + nw) as usize * size_of::<CItemPointerData>();
                        let dst = if (*so).dtids.is_null() {
                            palloc_cur(tot, false)?
                        } else {
                            repalloc((*so).dtids.cast(), tot)?
                        }
                        .cast::<CItemPointerData>();
                        ptr::copy_nonoverlapping(wt, dst.add((*so).ndtids as usize), nw as usize);
                        (*so).dtids = dst;
                        (*so).ndtids += nw;
                        recheck = true;
                    }
                    if sift_col_point_lazy((*so).src) {
                        (*so).ltids = palloc_cur(
                            COL_LAZY_MAX as usize * size_of::<CItemPointerData>(),
                            false,
                        )?
                        .cast::<CItemPointerData>();
                        recheck = true;
                    }
                } else {
                    (*so).unsat = true;
                }
                for i in 0..(*so).npreds {
                    let pr = &*(*so).preds.add(i as usize);
                    if (*(*so).defs.add(pr.col as usize)).col_type == SIFT_COLT_NUMERIC {
                        recheck = true;
                    }
                }
                (*so).recheck = recheck;
                (*so).started = true;
            }
            Ok(())
        })();
        unsafe { mcxt_switch(old) };
        body?;
        let mut rn = SiftF1APgReq::sub(2)
            .i(1, 4)
            .i(2, 1)
            .p(0, idx)
            .p(1, unsafe { (*so).src })
            .p(2, scan);
        // SAFETY: updates pgstat and scan note under `SIFT_HOST_TRY`.
        unsafe { call1(0, &mut rn)? };
        Ok(())
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn r3_d_tomb_hides_pg_try(
    so: *mut ColScanOpaqueC,
    snap: *mut c_void,
    tid: *const CItemPointerData,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut n: c_int = 0;
        // SAFETY: `so->log` is a valid `SiftTombLog`; `tid` is valid.
        let ents = unsafe { sift_tomb_find((*so).log.cast(), tid_to_key_d(&*tid), &mut n) };
        let mut hides = false;
        for i in 0..n as usize {
            // SAFETY: `i < n`.
            let e = unsafe { &*ents.add(i) };
            if e.kind != SIFT_TOMB_LOCK {
                let mut rv = SiftF1APgReq::sub(2)
                    .i(1, 4)
                    .i(2, 5)
                    .p(0, snap)
                    .p(1, ptr::from_ref(e).cast_mut().cast());
                // SAFETY: invokes `sift_tomb_verdict` under `SIFT_HOST_TRY`.
                unsafe { call1(0, &mut rv)? };
                if rv.i32s[3] == SIFT_TOMB_DELETES {
                    let _ = test_flag(3, 0, ptr::null_mut());
                    hides = true;
                    break;
                }
            }
        }
        // SAFETY: `out` is writable.
        unsafe { *out = hides };
        Ok(())
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn r3_d_tbm_add_tuples_try(
    tbm: *mut c_void,
    tids: *const CItemPointerData,
    ntids: c_int,
    recheck: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(2)
        .i(1, 4)
        .i(2, 0)
        .p(0, tbm)
        .p(1, tids.cast_mut().cast())
        .i(3, ntids)
        .b(0, recheck);
    // SAFETY: invokes `tbm_add_tuples` under `SIFT_HOST_TRY`.
    status_from_res(unsafe { call1(0, &mut r) }, err)
}

pub(crate) unsafe fn r3_d_returns_str_pg(
    desc: *const c_void,
    a: c_int,
    nleaves: c_int,
    json: bool,
) -> bool {
    let (t, _, _, _) = unsafe { tdesc_attr(desc, a - 1, 0) };
    !json && nleaves == 1 && (t == TEXTOID || t == VARCHAROID || t == UUIDOID)
}

pub(crate) unsafe fn r3_d_amcanreturn_pg_try(
    index: *mut c_void,
    attno: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut ans = false;
        // SAFETY: `index` is valid.
        if !unsafe { sift_index_known_out(index) } {
            let (cols, first, nleaves, name, ret, _, _, _) = unsafe { col_rel_scan_info(index)? };
            let a = attno as usize;
            // SAFETY: `1 <= attno <= natts`.
            let (nl, is_name, is_ret, def) = unsafe {
                let f = *first.add(a) as usize;
                (*nleaves.add(a), *name.add(a), *ret.add(a), &*cols.add(f))
            };
            let no_path = def.path.is_null() || unsafe { *def.path == 0 };
            if nl == 1 && !is_name && no_path && (def.flags & SIFT_COLD_LOSSY) == 0 {
                ans = match def.col_type {
                    SIFT_COLT_INT2
                    | SIFT_COLT_INT4
                    | SIFT_COLT_INT8
                    | SIFT_COLT_BOOL
                    | SIFT_COLT_DATE
                    | SIFT_COLT_TIMESTAMP
                    | SIFT_COLT_TIMESTAMPTZ
                    | SIFT_COLT_FLOAT4
                    | SIFT_COLT_FLOAT8 => true,
                    SIFT_COLT_NUMERIC => def.store == SIFT_COLS_INT,
                    SIFT_COLT_TEXT | SIFT_COLT_UUID => is_ret && def.store == SIFT_COLS_STR,
                    _ => false,
                };
            }
        }
        // SAFETY: `out` is writable.
        unsafe { *out = ans };
        Ok(())
    })();
    status_from_res(res, err)
}

unsafe fn am_str_datum(def: &SiftColDef, v: &SiftColVecC, k: usize) -> Result<usize, SiftError> {
    // SAFETY: `v.voff` and `v.vbytes` hold valid offsets for row `k`.
    unsafe {
        let off0 = *v.voff.add(k) as usize;
        let off1 = *v.voff.add(k + 1) as usize;
        let len = off1 - off0;
        let s = v.vbytes.add(off0);
        if def.col_type == SIFT_COLT_UUID {
            if len != UUID_LEN {
                return Err(inv_err(&format!(
                    "sift_col: the uuid of a dictionary holds {len} bytes"
                )));
            }
            let u = palloc_cur(UUID_LEN, false)?;
            ptr::copy_nonoverlapping(s.cast::<u8>(), u, UUID_LEN);
            return Ok(u as usize);
        }
        let mut r = SiftF1APgReq::sub(2)
            .i(1, 4)
            .i(2, 3)
            .p(0, s.cast_mut().cast())
            .u(0, len as u32)
            .b(1, true);
        call1(0, &mut r)?;
        Ok(r.u64s[0] as usize)
    }
}

unsafe fn am_vec_datum(def: &SiftColDef, v: &SiftColVecC, k: usize) -> Result<usize, SiftError> {
    // SAFETY: `v.i` or `v.f` is valid for row `k`.
    unsafe {
        match def.col_type {
            SIFT_COLT_INT2 => Ok((*v.i.add(k) as i16) as u16 as usize),
            SIFT_COLT_INT4 | SIFT_COLT_DATE => Ok((*v.i.add(k) as i32) as u32 as usize),
            SIFT_COLT_INT8 | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ => {
                Ok(*v.i.add(k) as usize)
            }
            SIFT_COLT_BOOL => Ok(usize::from(*v.i.add(k) != 0)),
            SIFT_COLT_FLOAT4 => {
                let mut r = SiftF1APgReq::sub(2)
                    .i(1, 4)
                    .i(2, 3)
                    .f64v(0, *v.f.add(k))
                    .b(0, true);
                call1(0, &mut r)?;
                Ok(r.u64s[0] as usize)
            }
            SIFT_COLT_FLOAT8 => Ok((*v.f.add(k)).to_bits() as usize),
            SIFT_COLT_NUMERIC => Ok(sift_col_key_numeric(c_int::from(def.scale), *v.i.add(k))),
            t => Err(inv_err(&format!(
                "sift_col: no value of type {t} to return"
            ))),
        }
    }
}

unsafe fn am_heap_str(
    scan: *mut c_void,
    so: *mut ColScanOpaqueC,
    attno: c_int,
    tid: &CItemPointerData,
) -> Result<(usize, bool), SiftError> {
    let (_, idx, snap, desc, _, _, _, _) = unsafe { scan_fields(scan) };
    let rm = unsafe { rel_meta_info(idx)? };
    let (_, attlen, attbyval, _) = unsafe { tdesc_attr(desc, attno - 1, 0) };
    let hattr = unsafe { *rm.indkey.add((attno - 1) as usize) } as i32;
    unsafe { ensure_fetch_impl(so)? };
    let blk = ((tid.bi_hi as u32) << 16) | (tid.bi_lo as u32);
    let mut rf = SiftF1APgReq::sub(9)
        .p(0, unsafe { (*so).fetch })
        .p(1, snap)
        .p(2, unsafe { (*so).slot })
        .u(0, blk)
        .u(1, u32::from(tid.ip_posid));
    // SAFETY: invokes `table_index_fetch_tuple` under `SIFT_HOST_TRY`.
    unsafe { call3(20, &mut rf)? };
    if !rf.b[0] {
        return Ok((0, true));
    }
    let mut rg = SiftF1APgReq::sub(10)
        .p(0, unsafe { (*so).slot })
        .i(2, hattr);
    // SAFETY: invokes `slot_getattr` under `SIFT_HOST_TRY`.
    unsafe { call3(20, &mut rg)? };
    let isn = rg.b[0];
    let mut v = rg.u64s[0] as usize;
    if !isn {
        let mut rc = SiftF1APgReq::sub(2)
            .i(1, 4)
            .i(2, 3)
            .u64v(0, v as u64)
            .b(2, attbyval)
            .i(3, attlen);
        // SAFETY: invokes `datumCopy` under `SIFT_HOST_TRY`.
        unsafe { call1(0, &mut rc)? };
        v = rc.u64s[0] as usize;
    }
    let mut rclr = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 3)
        .p(0, unsafe { (*so).slot });
    // SAFETY: invokes `ExecClearTuple(so->slot)`.
    unsafe { call1_infallible(3, &mut rclr) };
    Ok((v, isn))
}

unsafe fn am_fast_put(dst: *mut u8, def: &SiftColDef, v: &SiftColVecC, k: usize) {
    // SAFETY: caller guarantees `dst` has room for `def.col_type`.
    unsafe {
        match def.col_type {
            SIFT_COLT_INT2 => {
                let x = *v.i.add(k) as i16;
                ptr::copy_nonoverlapping(ptr::from_ref(&x).cast::<u8>(), dst, size_of::<i16>());
            }
            SIFT_COLT_INT4 | SIFT_COLT_DATE => {
                let x = *v.i.add(k) as i32;
                ptr::copy_nonoverlapping(ptr::from_ref(&x).cast::<u8>(), dst, size_of::<i32>());
            }
            SIFT_COLT_BOOL => {
                *dst = u8::from(*v.i.add(k) != 0);
            }
            SIFT_COLT_FLOAT4 => {
                let x = *v.f.add(k) as f32;
                ptr::copy_nonoverlapping(ptr::from_ref(&x).cast::<u8>(), dst, size_of::<f32>());
            }
            SIFT_COLT_FLOAT8 => {
                let x = *v.f.add(k);
                ptr::copy_nonoverlapping(ptr::from_ref(&x).cast::<u8>(), dst, size_of::<f64>());
            }
            _ => {
                let x = *v.i.add(k);
                ptr::copy_nonoverlapping(ptr::from_ref(&x).cast::<u8>(), dst, size_of::<i64>());
            }
        }
    }
}

#[inline]
unsafe fn bms_member(bms: *mut c_void, x: i32) -> bool {
    let mut r = SiftF1APgReq::sub(3).i(1, 1).i(2, 5).p(0, bms).i(3, x);
    // SAFETY: calls `bms_is_member` via `f1_leaf_a1.c`.
    unsafe { call1_infallible(1, &mut r) };
    r.b[0]
}

unsafe fn am_can_return_bool(index: *mut c_void, attno: c_int) -> Result<bool, SiftError> {
    let mut ans = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { r3_d_amcanreturn_pg_try(index, attno, &mut ans, &mut eb) };
    crate::r3_f1_bm_ffi::check_host_st(st, &eb)?;
    Ok(ans)
}

unsafe fn am_fast_init(scan: *mut c_void) -> Result<(), SiftError> {
    let (so, idx, _, desc, _, _, _, _) = unsafe { scan_fields(scan) };
    let old = unsafe { mcxt_switch((*so).cxt) };
    let body = (|| -> Result<(), SiftError> {
        let mut vals = [0usize; INDEX_MAX_KEYS];
        let mut chk = [0usize; INDEX_MAX_KEYS];
        let mut nulls = [true; INDEX_MAX_KEYS];
        // SAFETY: `so` is valid; initializes fast-path IndexTuple template in `so->cxt`.
        unsafe {
            (*so).nfast = 0;
            (*so).fast = -1;
            for a in 1..=(*so).natts {
                if !am_can_return_bool(idx, a)? || ((*so).project && !bms_member((*so).want, a)) {
                    continue;
                }
                let def = &*(*so).defs.add(*(*so).first.add(a as usize) as usize);
                match def.col_type {
                    SIFT_COLT_INT2
                    | SIFT_COLT_INT4
                    | SIFT_COLT_INT8
                    | SIFT_COLT_BOOL
                    | SIFT_COLT_DATE
                    | SIFT_COLT_TIMESTAMP
                    | SIFT_COLT_TIMESTAMPTZ
                    | SIFT_COLT_FLOAT4
                    | SIFT_COLT_FLOAT8 => {}
                    _ => return Ok(()),
                }
                let (_, _, byval, _) = tdesc_attr(desc, a - 1, 0);
                if !byval {
                    return Ok(());
                }
                let nf = (*so).nfast as usize;
                (*so).fatt[nf] = a;
                (*so).nfast += 1;
                nulls[(a - 1) as usize] = false;
            }
            let (ftup, mut off, fsz) = form_index_tuple(desc, vals.as_ptr(), nulls.as_ptr())?;
            (*so).ftup = ftup;
            let mut tmp = vec![0u8; fsz];
            ptr::copy_nonoverlapping(ftup.cast::<u8>(), tmp.as_mut_ptr(), fsz);
            for j in 0..(*so).nfast as usize {
                let attno = (*so).fatt[j];
                let (_, attlen, _, aligned) = tdesc_attr(desc, attno - 1, off);
                off = aligned;
                (*so).foff[j] = off as u16;
                let fill = (j + 1) as u8;
                ptr::write_bytes(tmp.as_mut_ptr().add(off), fill, attlen as usize);
                ptr::write_bytes(
                    ptr::addr_of_mut!(chk[(attno - 1) as usize]).cast::<u8>(),
                    fill,
                    size_of::<usize>(),
                );
                off += attlen as usize;
            }
            let (probe, _, psz) = form_index_tuple(desc, chk.as_ptr(), nulls.as_ptr())?;
            if psz == fsz && core::slice::from_raw_parts(probe.cast::<u8>(), psz) == tmp.as_slice()
            {
                (*so).fast = 1;
            }
            pfree(probe);
        }
        Ok(())
    })();
    unsafe { mcxt_switch(old) };
    body
}

pub(crate) unsafe fn r3_d_fill_batch_itup_pg_try(
    scan: *mut c_void,
    so: *mut ColScanOpaqueC,
    unit: *const SiftColUnitC,
    sel: *const SiftColSelC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (_, idx, _, _, _, _, _, _) = unsafe { scan_fields(scan) };
        // SAFETY: `so`, `unit`, and `sel` are valid.
        unsafe {
            if (*so).fast == 0 {
                am_fast_init(scan)?;
            }
            if (*so).fast > 0 {
                let mut ovf = false;
                let mut eb = SiftErrBuf::zeroed();
                for j in 0..(*so).nfast as usize {
                    let col = *(*so).first.add((*so).fatt[j] as usize);
                    let st =
                        sift_rs_col_read(unit, col, sel, ptr::addr_of_mut!((*so).fvec[j]), &mut eb);
                    crate::r3_f1_bm_ffi::check_host_st(st, &eb)?;
                    ovf |= !(*so).fvec[j].ovf.is_null();
                }
                (*so).funit = !ovf;
            }
            if !(*so).funit {
                let total = (*so).n as usize * (*so).natts as usize;
                (*so).vals = palloc_cur(total * size_of::<usize>(), true)?.cast::<usize>();
                (*so).nulls = palloc_cur(total * size_of::<bool>(), false)?.cast::<bool>();
                ptr::write_bytes((*so).nulls, 1, total);
                let mut eb = SiftErrBuf::zeroed();
                for a in 1..=(*so).natts {
                    if !am_can_return_bool(idx, a)? || ((*so).project && !bms_member((*so).want, a))
                    {
                        continue;
                    }
                    let col = *(*so).first.add(a as usize);
                    let def = &*(*so).defs.add(col as usize);
                    let isstr = def.store == SIFT_COLS_STR;
                    let mut vec: SiftColVecC = core::mem::zeroed();
                    let st = if isstr {
                        sift_rs_col_read_text(unit, col, sel, &mut vec, &mut eb)
                    } else {
                        sift_rs_col_read(unit, col, sel, &mut vec, &mut eb)
                    };
                    crate::r3_f1_bm_ffi::check_host_st(st, &eb)?;
                    for k in 0..(*so).n as usize {
                        let isnull =
                            !vec.nulls.is_null() && ((*vec.nulls.add(k >> 6) >> (k & 63)) & 1) != 0;
                        let ovf =
                            !vec.ovf.is_null() && ((*vec.ovf.add(k >> 6) >> (k & 63)) & 1) != 0;
                        let slot_i = k * (*so).natts as usize + (a - 1) as usize;
                        *(*so).nulls.add(slot_i) = isnull && !ovf;
                        if ovf && isstr {
                            let (v, hnull) = am_heap_str(scan, so, a, &*(*so).tids.add(k))?;
                            *(*so).vals.add(slot_i) = v;
                            *(*so).nulls.add(slot_i) = hnull;
                        } else if ovf {
                            if def.col_type != SIFT_COLT_NUMERIC {
                                return Err(inv_err(&format!(
                                    "sift_col: a value of column {a} overflowed the index"
                                )));
                            }
                            *(*so).vals.add(slot_i) = sift_col_nan_numeric();
                        } else if !isnull {
                            *(*so).vals.add(slot_i) = if isstr {
                                am_str_datum(def, &vec, k)?
                            } else {
                                am_vec_datum(def, &vec, k)?
                            };
                        }
                    }
                }
            }
        }
        Ok(())
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn r3_d_emit_tuple_pg_try(
    scan: *mut c_void,
    so: *mut ColScanOpaqueC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (_, _, _, desc, _, _, want_itup, _) = unsafe { scan_fields(scan) };
        // SAFETY: `so` is valid and `so->pos < so->n`.
        unsafe {
            let tid = *(*so).tids.add((*so).pos as usize);
            let blk = ((tid.bi_hi as u32) << 16) | (tid.bi_lo as u32);
            let mut itup_ptr = ptr::null_mut();
            if want_itup {
                if (*so).funit {
                    let k = (*so).pos as usize;
                    let mut anynull = false;
                    for j in 0..(*so).nfast as usize {
                        let nl = (*so).fvec[j].nulls;
                        anynull |= !nl.is_null() && ((*nl.add(k >> 6) >> (k & 63)) & 1) != 0;
                    }
                    if anynull {
                        let mut vals = [0usize; INDEX_MAX_KEYS];
                        let mut nulls = [true; INDEX_MAX_KEYS];
                        for j in 0..(*so).nfast as usize {
                            let v = &(*so).fvec[j];
                            let att0 = ((*so).fatt[j] - 1) as usize;
                            let isn =
                                !v.nulls.is_null() && ((*v.nulls.add(k >> 6) >> (k & 63)) & 1) != 0;
                            nulls[att0] = isn;
                            if !isn {
                                let col = *(*so).first.add((*so).fatt[j] as usize) as usize;
                                vals[att0] = am_vec_datum(&*(*so).defs.add(col), v, k)?;
                            }
                        }
                        if !(*so).itup.is_null() {
                            pfree((*so).itup);
                        }
                        let (t, _, _) = form_index_tuple(desc, vals.as_ptr(), nulls.as_ptr())?;
                        (*so).itup = t;
                        itup_ptr = t;
                    } else {
                        for j in 0..(*so).nfast as usize {
                            let col = *(*so).first.add((*so).fatt[j] as usize) as usize;
                            am_fast_put(
                                (*so).ftup.cast::<u8>().add((*so).foff[j] as usize),
                                &*(*so).defs.add(col),
                                &(*so).fvec[j],
                                k,
                            );
                        }
                        itup_ptr = (*so).ftup;
                    }
                } else {
                    if !(*so).itup.is_null() {
                        pfree((*so).itup);
                    }
                    let off = (*so).pos as usize * (*so).natts as usize;
                    let (t, _, _) =
                        form_index_tuple(desc, (*so).vals.add(off), (*so).nulls.add(off))?;
                    (*so).itup = t;
                    itup_ptr = t;
                }
            }
            let mut r = SiftF1APgReq::sub(1)
                .i(1, 3)
                .p(0, scan)
                .p(1, itup_ptr)
                .u(0, blk)
                .u(1, u32::from(tid.ip_posid))
                .b(0, (*so).recheck)
                .b(1, want_itup);
            call1_infallible(0, &mut r);
        }
        Ok(())
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn r3_d_errctx_run_bitmap_try(
    scan: *mut c_void,
    tbm: *mut c_void,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to `sift_rs_col_getbitmap_inner`.
    unsafe { sift_rs_col_getbitmap_inner(scan, tbm, out, err) }
}

pub(crate) unsafe fn r3_d_errctx_run_tuple_try(
    scan: *mut c_void,
    dir: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to `sift_rs_col_gettuple_inner`.
    unsafe { sift_rs_col_gettuple_inner(scan, dir, out, err) }
}

/// Public C entrypoint `sift_col_ambeginscan`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ambeginscan(
    index: *mut c_void,
    nkeys: c_int,
    norderbys: c_int,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: `pg_rs_call` drops locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_ambeginscan(index, nkeys, norderbys, &mut out, eb)
        });
    }
    out
}

/// Public C entrypoint `sift_col_amrescan`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_amrescan(
    scan: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
    orderbys: *const c_void,
    norderbys: c_int,
) {
    // SAFETY: `pg_rs_call` drops locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_amrescan(scan, keys, nkeys, orderbys, norderbys, eb)
        });
    }
}

/// Public C entrypoint `sift_col_amendscan`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_amendscan(scan: *mut c_void) {
    // SAFETY: `pg_rs_call` drops locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_amendscan(scan, eb));
    }
}

/// Public C entrypoint `sift_col_amcanreturn`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_amcanreturn(index: *mut c_void, attno: c_int) -> bool {
    let mut out = false;
    // SAFETY: `pg_rs_call` drops locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_amcanreturn(index, attno, &mut out, eb)
        });
    }
    out
}

/// Public C entrypoint `sift_col_ammarkpos`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ammarkpos(scan: *mut c_void) {
    // SAFETY: `pg_rs_call` drops locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_ammarkpos(scan, eb));
    }
}

/// Public C entrypoint `sift_col_amrestrpos`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_amrestrpos(scan: *mut c_void) {
    // SAFETY: `pg_rs_call` drops locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_amrestrpos(scan, eb));
    }
}

/// Public C entrypoint `sift_col_amgetbitmap`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_amgetbitmap(scan: *mut c_void, tbm: *mut c_void) -> i64 {
    let mut out = 0i64;
    // SAFETY: `ctx` is POD (no `Drop`), matching C's `sift_errctx_push`/`pop` around `SIFT_RS_CALL`.
    unsafe {
        let idx = r3_d_ord_index_rel(scan);
        let mut r = SiftF1APgReq::default().p(0, idx);
        call3_infallible(1, &mut r);
        let mut ctx: CErrCtx = core::mem::zeroed();
        sift_errctx_push(&mut ctx, r.u32s[0]);
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_getbitmap_inner(scan, tbm, &mut out, eb)
        });
        sift_errctx_pop(&mut ctx);
    }
    out
}

/// Public C entrypoint `sift_col_amgettuple`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_amgettuple(scan: *mut c_void, dir: c_int) -> bool {
    let mut out = false;
    // SAFETY: `ctx` is POD (no `Drop`), matching C's `sift_errctx_push`/`pop` around `SIFT_RS_CALL`.
    unsafe {
        let idx = r3_d_ord_index_rel(scan);
        let mut r = SiftF1APgReq::default().p(0, idx);
        call3_infallible(1, &mut r);
        let mut ctx: CErrCtx = core::mem::zeroed();
        sift_errctx_push(&mut ctx, r.u32s[0]);
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_gettuple_inner(scan, dir, &mut out, eb)
        });
        sift_errctx_pop(&mut ctx);
    }
    out
}
