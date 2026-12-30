use crate::abi::engine::CErrCtx;
use crate::abi::pg_req::{RootPage, RootRelation};
use crate::abi::ws::{SiftColSelC, SiftColUnitC, SiftColVecC};
use crate::amscan::core::{
    sift_rs_col_amendscan, sift_rs_col_ammarkpos, sift_rs_col_amrescan, sift_rs_col_amrestrpos,
    sift_rs_col_getbitmap_inner, sift_rs_col_gettuple_inner,
};
use crate::amscan::pg::{
    SIFT_COLO_NOCHECKS, SIFT_COLO_NOWBUF, SIFT_COLO_POINT_LAZY, SIFT_COLO_POINT_TIDS,
    SIFT_COLO_POINTS, SIFT_TOMB_DELETES, SIFT_TOMB_LOCK, UUID_LEN, col_rel_scan_info,
    fetch_heap_tuple, form_index_tuple, inv_err, ord_index_rel, scan_fields, status_from_res,
    tdesc_attr,
};
use crate::amscan::{COL_LAZY_MAX, ColScanOpaqueC, INDEX_MAX_KEYS, key_to_tid_d, tid_to_key_d};
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::host::{sift_errctx_pop, sift_errctx_push, sift_index_known_out};
use crate::leaf::pg;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, mcxt_reset, palloc_cur, pfree, rel_meta_info, repalloc, table_open,
};
use crate::root::tomblog::sift_rs_col_log;
use crate::scan::point_scope::{
    sift_col_point_lazy, sift_col_point_tids, sift_col_wbuf_lookup_ok, sift_rs_col_wbuf_lookup,
};
use crate::scan::read::ops::{sift_rs_col_read, sift_rs_col_read_text};
use crate::scan::source::ops::{
    SiftRsColOpenArgs, sift_col_covers, sift_rs_col_close, sift_rs_col_current, sift_rs_col_open,
};
use crate::store::eng_tbl::sift_col_key_range;
use crate::table::col::api::SiftColDef;
use crate::table::col_am::preds::sift_col_preds_keep;
use crate::tomb::entry::sift_tomb_find;
use crate::tomb::runtime::sift_tomb_empty;
use crate::track::track::sift_rs_col_track_own;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostIndexScan;
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLT_DATE,
    SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8,
    SIFT_COLT_NUMERIC, SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_UUID,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::{TEXTOID, UUIDOID, VARCHAROID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::copy_opt;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::types::{sift_flip7_types_key_numeric, sift_flip7_types_nan_numeric};
unsafe fn am_scan_source(
    so: &mut ColScanOpaqueC,
    idx: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    flags: u32,
    keys: *const SiftKeyRangeC,
) -> Result<*mut crate::abi::src::SiftColSourceC, SiftError> {
    unsafe {
        if !so.src.is_null() {
            let mut cur = false;
            let mut eb = SiftErrBuf::default();
            let st = sift_rs_col_current(so.src, &mut cur, &mut eb);
            crate::common::check_host_st(st, &eb)?;
            if so.sflags != flags || so.ssnap != snap || !cur || !sift_col_covers(so.src, keys) {
                let st2 = sift_rs_col_close(so.src.cast(), &mut eb);
                crate::common::check_host_st(st2, &eb)?;
                so.src = ptr::null_mut();
                mcxt_reset(so.scx);
            }
        }
        if so.src.is_null() {
            let mut out = ptr::null_mut();
            let mut eb = SiftErrBuf::default();
            let st = sift_rs_col_open(SiftRsColOpenArgs {
                heap: so.heap,
                index: idx,
                snapshot: snap,
                mcxt: so.scx,
                flags,
                view: ptr::null(),
                keys,
                out: &mut out,
                err: &mut eb,
            });
            crate::common::check_host_st(st, &eb)?;
            so.src = out.cast();
            so.sflags = flags;
            so.ssnap = snap;
        }
        Ok(so.src)
    }
}
pub(crate) unsafe fn scan_begin_pg_try(
    scan: *mut sift_abi::HostIndexScan,
    lazy: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (so, idx, snap, _, _, nkeys, want_itup, is_mvcc) = unsafe { scan_fields(scan) };
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch((*so).cxt) };
        let body = (|| -> Result<(), SiftError> {
            let (cols, first_src, _, _, _, natts, ncols, rowkey) =
                unsafe { col_rel_scan_info(idx.cast())? };
            let rm = unsafe { rel_meta_info(idx.cast())? };
            unsafe {
                let first_len = natts.max(0) as usize + 1;
                let first_bytes = sift_pg_base::pg::mem::checked_array_bytes::<c_int>(first_len)?;
                let first_dst = palloc_cur(first_bytes, false)?.cast::<c_int>();
                sift_pg_base::guard::copy_opt(first_src, first_dst, first_len);
                (*so).first = first_dst;
                (*so).natts = natts;
                let defs_len = ncols.max(0) as usize;
                let defs_bytes =
                    sift_pg_base::pg::mem::checked_array_bytes::<SiftColDef>(defs_len.max(1))?;
                let defs_dst = palloc_cur(defs_bytes, false)?.cast::<SiftColDef>();
                sift_pg_base::guard::copy_opt(cols, defs_dst, defs_len);
                (*so).defs = defs_dst;
                let preds_bytes = sift_pg_base::pg::mem::checked_array_bytes::<SiftColPredC>(
                    nkeys.max(1) as usize,
                )?;
                (*so).preds = palloc_cur(preds_bytes, false)?.cast::<SiftColPredC>();
                if (*so).heap.is_null() {
                    (*so).heap = table_open(rm.indrelid, ACCESS_SHARE_LOCK)?;
                }
                pg::invalidate(idx.cast())?;
                let rp = pg::scan_preds(
                    (*so).defs.cast(),
                    ncols,
                    (*so).first.cast(),
                    idx.cast(),
                    scan,
                    (*so).preds.cast(),
                )?;
                let sat = rp.0;
                let mut recheck = rp.1;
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
                        if sift_col_wbuf_lookup_ok(ptr::from_ref(def), ptr::from_ref(pr))
                            && (wl < 0 || pr.nvals < (*(*so).preds.add(wl as usize)).nvals)
                        {
                            wl = i;
                        }
                    }
                }
                (*so).log = ptr::null_mut();
                if !pg::no_hide() && rowkey && is_mvcc {
                    let mut log_p = ptr::null_mut();
                    sift_rs_col_log(idx.cast(), true, &mut log_p)?;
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
                        idx.cast(),
                        (*so).preds.cast(),
                        (*so).npreds,
                        ptr::addr_of_mut!((*so).keys).cast(),
                    );
                let kr_ptr = if has_kr {
                    ptr::addr_of!((*so).keys)
                } else {
                    ptr::null()
                };
                (*so).src = am_scan_source(&mut *(so), idx.cast(), snap.cast(), flags, kr_ptr)?;
                if sat {
                    let mut wt = ptr::null_mut();
                    let mut nw: u32 = 0;
                    if wl >= 0 {
                        sift_rs_col_wbuf_lookup(
                            (*so).src,
                            (*so).preds.add(wl as usize),
                            (*so).cxt,
                            &mut nw,
                            &mut wt,
                        )?;
                    }
                    pg::col_begin((*so).src, (*so).preds.cast(), (*so).npreds)?;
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
                        let new_n = (*so).ndtids.checked_add(nw).ok_or_else(|| {
                            SiftError::oom(
                                "column scan point TID buffer overflow",
                                "Narrow scan predicates.",
                            )
                        })?;
                        let tot = sift_pg_base::pg::mem::checked_array_bytes::<CItemPointerData>(
                            new_n as usize,
                        )?;
                        let dst = if (*so).dtids.is_null() {
                            palloc_cur(tot, false)?
                        } else {
                            repalloc((*so).dtids.cast(), tot)?
                        }
                        .cast::<CItemPointerData>();
                        sift_pg_base::guard::copy_opt(
                            wt,
                            dst.add((*so).ndtids as usize),
                            nw as usize,
                        );
                        (*so).dtids = dst;
                        (*so).ndtids = new_n;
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
        drop(_old_mcxt);
        body?;
        unsafe { pg::pgstat_count_index_scan(idx.cast(), (*so).src, scan) }?;
        Ok(())
    })();
    status_from_res(res, err)
}
pub(crate) unsafe fn tomb_hides_pg_try(
    so: *mut ColScanOpaqueC,
    snap: *mut sift_abi::HostSnap,
    tid: *const CItemPointerData,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mut n: c_int = 0;
            let ents = sift_tomb_find((*so).log.cast(), tid_to_key_d(&*tid), &mut n);
            let mut hides = false;
            for e in sift_pg_base::guard::opt_slice(ents, n.max(0) as usize) {
                if e.kind != SIFT_TOMB_LOCK {
                    let rv = pg::tomb_verdict(snap, ptr::from_ref(e).cast_mut().cast())?;
                    if rv == SIFT_TOMB_DELETES {
                        let _ = pg::count_hidden();
                        hides = true;
                        break;
                    }
                }
            }
            *out = hides;
            Ok(())
        })();
        status_from_res(res, err)
    }
}
pub(crate) unsafe fn tbm_add_tuples_try(
    tbm: *mut c_void,
    tids: *const CItemPointerData,
    ntids: c_int,
    recheck: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        unsafe { pg::tbm_add_tuples(tbm.cast(), tids.cast_mut().cast(), ntids, recheck) },
        err,
    )
}
pub(crate) unsafe fn returns_str_pg(
    desc: *const sift_abi::PgTupleDesc,
    a: c_int,
    nleaves: c_int,
    json: bool,
) -> bool {
    let (t, _, _, _) = unsafe { tdesc_attr(desc, a - 1, 0) };
    !json && nleaves == 1 && (t == TEXTOID || t == VARCHAROID || t == UUIDOID)
}
pub(crate) unsafe fn amcanreturn_pg_try(
    index: *mut HostRel,
    attno: c_int,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mut ans = false;
            if !sift_index_known_out(index) {
                let (cols, first, nleaves, name, ret, _, _, _) = col_rel_scan_info(index)?;
                let a = attno as usize;
                let (nl, is_name, is_ret, def) = {
                    let f = *first.add(a) as usize;
                    (*nleaves.add(a), *name.add(a), *ret.add(a), &*cols.add(f))
                };
                let no_path = def.path.is_null() || *def.path == 0;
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
            *out = ans;
            Ok(())
        })();
        status_from_res(res, err)
    }
}
fn am_str_datum(def: &SiftColDef, v: &SiftColVecC, k: usize) -> Result<usize, SiftError> {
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
            sift_pg_base::guard::copy_opt(s.cast::<u8>(), u, UUID_LEN);
            return Ok(u as usize);
        }
        let r = pg::f4_datum(
            0,
            false,
            0.0,
            true,
            s.cast_mut().cast(),
            len as u32,
            false,
            0,
        )?;
        Ok(r as usize)
    }
}
fn am_vec_datum(def: &SiftColDef, v: &SiftColVecC, k: usize) -> Result<usize, SiftError> {
    unsafe {
        match def.col_type {
            SIFT_COLT_INT2 => Ok((*v.i.add(k) as i16) as u16 as usize),
            SIFT_COLT_INT4 | SIFT_COLT_DATE => Ok((*v.i.add(k) as i32) as u32 as usize),
            SIFT_COLT_INT8 | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ => {
                Ok(*v.i.add(k) as usize)
            }
            SIFT_COLT_BOOL => Ok(usize::from(*v.i.add(k) != 0)),
            SIFT_COLT_FLOAT4 => {
                let r = pg::f4_datum(
                    0,
                    true,
                    *v.f.add(k),
                    false,
                    core::ptr::null_mut(),
                    0,
                    false,
                    0,
                )?;
                Ok(r as usize)
            }
            SIFT_COLT_FLOAT8 => Ok((*v.f.add(k)).to_bits() as usize),
            SIFT_COLT_NUMERIC => Ok(sift_flip7_types_key_numeric(
                c_int::from(def.scale),
                *v.i.add(k),
            )),
            t => Err(inv_err(&format!(
                "sift_col: no value of type {t} to return"
            ))),
        }
    }
}
unsafe fn am_heap_str(
    scan: *mut sift_abi::HostIndexScan,
    so: *mut ColScanOpaqueC,
    attno: c_int,
    tid: &CItemPointerData,
) -> Result<(usize, bool), SiftError> {
    unsafe {
        let (_, idx, snap, desc, _, _, _, _) = scan_fields(scan);
        let rm = rel_meta_info(idx.cast())?;
        let (_, attlen, attbyval, _) = tdesc_attr(desc.cast(), attno - 1, 0);
        let hattr = (*rm.indkey.add((attno - 1) as usize)) as i32;
        if !fetch_heap_tuple(&mut *so, snap.cast(), tid)? {
            return Ok((0, true));
        }
        let rg = pg_leaf!(RootPage; i32s_0: 10, p0:  (*so).slot , i32s_2: hattr).try_run()?;
        let isn = rg.b0;
        let mut v = rg.u64s_0 as usize;
        if !isn {
            let rc = pg::f4_datum(
                v as u64,
                false,
                0.0,
                false,
                core::ptr::null_mut(),
                0,
                attbyval,
                attlen,
            )?;
            v = rc as usize;
        }
        {
            let _ = pg::exec_clear_tuple((*so).slot.cast());
        };
        Ok((v, isn))
    }
}
unsafe fn am_fast_put(dst: *mut u8, def: &SiftColDef, v: &SiftColVecC, k: usize) {
    unsafe {
        match def.col_type {
            SIFT_COLT_INT2 => {
                let x = *v.i.add(k) as i16;
                sift_pg_base::guard::copy_opt(
                    ptr::from_ref(&x).cast::<u8>(),
                    dst,
                    size_of::<i16>(),
                );
            }
            SIFT_COLT_INT4 | SIFT_COLT_DATE => {
                let x = *v.i.add(k) as i32;
                sift_pg_base::guard::copy_opt(
                    ptr::from_ref(&x).cast::<u8>(),
                    dst,
                    size_of::<i32>(),
                );
            }
            SIFT_COLT_BOOL => {
                *dst = u8::from(*v.i.add(k) != 0);
            }
            SIFT_COLT_FLOAT4 => {
                let x = *v.f.add(k) as f32;
                copy_opt(ptr::from_ref(&x).cast::<u8>(), dst, size_of::<f32>());
            }
            SIFT_COLT_FLOAT8 => {
                let x = *v.f.add(k);
                copy_opt(ptr::from_ref(&x).cast::<u8>(), dst, size_of::<f64>());
            }
            _ => {
                let x = *v.i.add(k);
                copy_opt(ptr::from_ref(&x).cast::<u8>(), dst, size_of::<i64>());
            }
        }
    }
}
#[inline]
unsafe fn bms_member(bms: *mut sift_abi::PgBitmapset, x: i32) -> bool {
    unsafe { pg::bms_is_member(x, bms.cast()) }
}
unsafe fn am_can_return_bool(index: *mut HostRel, attno: c_int) -> Result<bool, SiftError> {
    let mut ans = false;
    let mut eb = SiftErrBuf::default();
    let st = unsafe { amcanreturn_pg_try(index, attno, &mut ans, &mut eb) };
    crate::common::check_host_st(st, &eb)?;
    Ok(ans)
}
unsafe fn am_fast_init(scan: *mut sift_abi::HostIndexScan) -> Result<(), SiftError> {
    let (so, idx, _, desc, _, _, _, _) = unsafe { scan_fields(scan) };
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch((*so).cxt) };
    let body = (|| -> Result<(), SiftError> {
        let vals = [0usize; INDEX_MAX_KEYS];
        let mut chk = [0usize; INDEX_MAX_KEYS];
        let mut nulls = [true; INDEX_MAX_KEYS];
        unsafe {
            (*so).nfast = 0;
            (*so).fast = -1;
            for a in 1..=(*so).natts {
                if !am_can_return_bool(idx.cast(), a)?
                    || ((*so).project && !bms_member((*so).want.cast(), a))
                {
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
                let (_, _, byval, _) = tdesc_attr(desc.cast(), a - 1, 0);
                if !byval {
                    return Ok(());
                }
                let nf = (*so).nfast as usize;
                (*so).fatt[nf] = a;
                (*so).nfast += 1;
                nulls[(a - 1) as usize] = false;
            }
            let (ftup, mut off, fsz) =
                form_index_tuple(desc.cast(), vals.as_ptr(), nulls.as_ptr())?;
            (*so).ftup = ftup;
            let mut tmp = vec![0u8; fsz];
            sift_pg_base::guard::copy_opt(ftup.cast::<u8>(), tmp.as_mut_ptr(), fsz);
            for j in 0..(*so).nfast as usize {
                let attno = (*so).fatt[j];
                let (_, attlen, _, aligned) = tdesc_attr(desc.cast(), attno - 1, off);
                off = aligned;
                (*so).foff[j] = off as u16;
                let fill = (j + 1) as u8;
                sift_pg_base::zero::fill_bytes(tmp.as_mut_ptr().add(off), fill, attlen as usize);
                sift_pg_base::zero::fill_bytes(
                    ptr::addr_of_mut!(chk[(attno - 1) as usize]).cast::<u8>(),
                    fill,
                    size_of::<usize>(),
                );
                off += attlen as usize;
            }
            let (probe, _, psz) = form_index_tuple(desc.cast(), chk.as_ptr(), nulls.as_ptr())?;
            if psz == fsz && crate::guard::opt_slice(probe.cast::<u8>(), psz) == tmp.as_slice() {
                (*so).fast = 1;
            }
            pfree(probe);
        }
        Ok(())
    })();
    drop(_old_mcxt);
    body
}
pub(crate) unsafe fn fill_batch_itup_pg_try(
    scan: *mut sift_abi::HostIndexScan,
    so: *mut ColScanOpaqueC,
    unit: &SiftColUnitC,
    sel: &SiftColSelC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (_, idx, _, _, _, _, _, _) = unsafe { scan_fields(scan) };
        unsafe {
            if (*so).fast == 0 {
                am_fast_init(scan)?;
            }
            if (*so).fast > 0 {
                let mut ovf = false;
                let mut eb = SiftErrBuf::default();
                for j in 0..(*so).nfast as usize {
                    let col = *(*so).first.add((*so).fatt[j] as usize);
                    let st =
                        sift_rs_col_read(unit, col, sel, ptr::addr_of_mut!((*so).fvec[j]), &mut eb);
                    crate::common::check_host_st(st, &eb)?;
                    ovf |= !(*so).fvec[j].ovf.is_null();
                }
                (*so).funit = !ovf;
            }
            if !(*so).funit {
                let total = (*so).n as usize * (*so).natts as usize;
                (*so).vals = palloc_cur(total * size_of::<usize>(), true)?.cast::<usize>();
                (*so).nulls = palloc_cur(total * size_of::<bool>(), false)?.cast::<bool>();
                sift_pg_base::zero::fill_bytes((*so).nulls, 1, total);
                let mut eb = SiftErrBuf::default();
                for a in 1..=(*so).natts {
                    if !am_can_return_bool(idx.cast(), a)?
                        || ((*so).project && !bms_member((*so).want.cast(), a))
                    {
                        continue;
                    }
                    let col = *(*so).first.add(a as usize);
                    let def = &*(*so).defs.add(col as usize);
                    let isstr = def.store == SIFT_COLS_STR;
                    let mut vec = SiftColVecC::default();
                    let st = if isstr {
                        sift_rs_col_read_text(unit, col, sel, &mut vec, &mut eb)
                    } else {
                        sift_rs_col_read(unit, col, sel, &mut vec, &mut eb)
                    };
                    crate::common::check_host_st(st, &eb)?;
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
                            *(*so).vals.add(slot_i) = sift_flip7_types_nan_numeric();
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
pub(crate) unsafe fn emit_tuple_pg_try(
    scan: *mut sift_abi::HostIndexScan,
    so: *mut ColScanOpaqueC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (_, _, _, desc, _, _, want_itup, _) = unsafe { scan_fields(scan) };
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
                            (*so).itup = ptr::null_mut();
                        }
                        let (t, _, _) =
                            form_index_tuple(desc.cast(), vals.as_ptr(), nulls.as_ptr())?;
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
                        (*so).itup = ptr::null_mut();
                    }
                    let off = (*so).pos as usize * (*so).natts as usize;
                    let (t, _, _) =
                        form_index_tuple(desc.cast(), (*so).vals.add(off), (*so).nulls.add(off))?;
                    (*so).itup = t;
                    itup_ptr = t;
                }
            }
            {
                let _ = pg::scan_tuple(
                    scan,
                    blk,
                    u32::from(tid.ip_posid),
                    (*so).recheck,
                    want_itup,
                    itup_ptr.cast(),
                );
            };
        }
        Ok(())
    })();
    status_from_res(res, err)
}
pub unsafe extern "C" fn sift_col_ambeginscan(
    index: *mut HostRel,
    nkeys: c_int,
    norderbys: c_int,
) -> *mut HostIndexScan {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = pg::scan_begin(index.cast(), nkeys, norderbys)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_amrescan(
    scan: *mut sift_abi::HostIndexScan,
    keys: *const sift_abi::handles::ScanKeyData,
    nkeys: c_int,
    orderbys: *const sift_abi::handles::ScanKeyData,
    norderbys: c_int,
) {
    unsafe {
        pg_global::call(|eb| {
            sift_rs_col_amrescan(scan, keys.cast(), nkeys, orderbys.cast(), norderbys, eb)
        });
    }
}
pub unsafe extern "C" fn sift_col_amendscan(scan: *mut sift_abi::HostIndexScan) {
    unsafe { pg_global::call(|eb| sift_rs_col_amendscan(scan, eb)) };
}
pub unsafe extern "C" fn sift_col_amcanreturn(index: *mut HostRel, attno: c_int) -> bool {
    unsafe {
        pg_global::call_out(false, |out, eb| {
            crate::amscan::amcanreturn_pg_try(index, attno, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_col_ammarkpos(scan: *mut sift_abi::HostIndexScan) {
    unsafe { pg_global::call(|eb| sift_rs_col_ammarkpos(scan, eb)) };
}
pub unsafe extern "C" fn sift_col_amrestrpos(scan: *mut sift_abi::HostIndexScan) {
    unsafe { pg_global::call(|eb| sift_rs_col_amrestrpos(scan, eb)) };
}
unsafe fn scan_with_context(
    scan: *mut sift_abi::HostIndexScan,
    run: impl FnOnce(&mut SiftErrBuf) -> SiftStatus,
) {
    unsafe {
        let mut relation = pg_leaf!(RootRelation; p0: ord_index_rel(scan));
        let _ = relation.try_call();
        let mut ctx: CErrCtx = FromZeros::new_zeroed();
        sift_errctx_push(&mut ctx, relation.u32s_0);
        pg_global::call(run);
        sift_errctx_pop(&mut ctx);
    }
}
pub unsafe extern "C" fn sift_col_amgetbitmap(
    scan: *mut sift_abi::HostIndexScan,
    tbm: *mut sift_abi::handles::TIDBitmap,
) -> i64 {
    let mut out = 0i64;
    unsafe {
        scan_with_context(scan, |eb| {
            sift_rs_col_getbitmap_inner(scan, tbm.cast(), &mut out, eb)
        });
    }
    out
}
pub unsafe extern "C" fn sift_col_amgettuple(
    scan: *mut sift_abi::HostIndexScan,
    dir: c_int,
) -> bool {
    let mut out = false;
    unsafe {
        scan_with_context(scan, |eb| {
            sift_rs_col_gettuple_inner(scan, dir, &mut out, eb)
        });
    }
    out
}
