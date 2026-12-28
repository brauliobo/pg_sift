pub(super) use crate::abi::consts::UUID_LEN;
use crate::abi::pg_req::{RootOptions, RootPage};
pub(super) use crate::abi::ws::{BT_EQUAL_STRATEGY, SK_ISNULL};
use crate::amscan::ordered::sift_col_ordered_type;
use crate::amscan::{ColScanOpaqueC, INDEX_MAX_KEYS, SiftOrdMergeC, key_to_tid_d};
use crate::leaf::pg;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, NO_LOCK, mcxt_switch, palloc_cur, rel_meta_info, table_close, table_open,
};
pub(super) use crate::scan::{
    SIFT_COLO_NOCHECKS, SIFT_COLO_NOWBUF, SIFT_COLO_POINT_LAZY, SIFT_COLO_POINT_TIDS,
    SIFT_COLO_POINTS,
};
use crate::store::eng_tbl::sift_col_maint_tick;
use crate::table::col::api::SiftColDef;
use crate::table::col::gorder::meta::sift_cgord_str_order;
pub(super) use crate::track::SIFT_TOMB_LOCK;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg_leaf;
pub(super) const SIFT_TOMB_DELETES: i32 = 1;
#[inline]
pub fn status_from_res(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || res) }
}
#[inline]
pub(super) fn inv_err(msg: &str) -> SiftError {
    SiftError::invariant(msg)
}
#[inline]
pub(super) unsafe fn scan_fields(
    scan: *const sift_abi::HostIndexScan,
) -> (
    *mut ColScanOpaqueC,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    i32,
    bool,
    bool,
) {
    let r = unsafe { pg::scan_fields(scan.cast_mut()) };
    (
        r.0.cast(),
        r.1.cast(),
        r.2.cast(),
        r.3.cast(),
        r.4.cast(),
        r.5,
        r.6,
        r.7,
    )
}
#[inline]
pub(super) unsafe fn tdesc_attr(
    desc: *const sift_abi::PgTupleDesc,
    att_idx: i32,
    align_off: usize,
) -> (u32, i32, bool, usize) {
    let r = unsafe { pg::att_align_nominal(desc.cast_mut().cast(), att_idx, align_off as u64) };
    (r.0, r.1, r.2, r.3 as usize)
}
#[inline]
pub(super) unsafe fn form_index_tuple(
    desc: *mut sift_abi::PgTupleDesc,
    vals: *const usize,
    nulls: *const bool,
) -> Result<(*mut c_void, usize, usize), SiftError> {
    let r = unsafe {
        pg::index_form_tuple(desc.cast(), vals.cast_mut().cast(), nulls.cast_mut().cast())
    }?;
    Ok((r.0.cast(), r.1 as usize, r.2 as usize))
}
#[inline]
fn int_key_pg(typid: u32, datum: usize) -> Result<i64, SiftError> {
    let r = unsafe { pg::int_key(typid, datum as u64) }?;
    Ok(r)
}
#[inline]
fn int_datum_of(otype: u32, v: i64) -> usize {
    match otype {
        INT2OID => (v as i16) as u16 as usize,
        INT4OID | DATEOID => (v as i32) as u32 as usize,
        _ => v as usize,
    }
}
#[inline]
unsafe fn ord_key_put(otype: u32, dst: *mut u8, key: i64) {
    unsafe {
        match otype {
            INT2OID => {
                let x = key as i16;
                ptr::copy_nonoverlapping(ptr::from_ref(&x).cast::<u8>(), dst, size_of::<i16>());
            }
            INT4OID | DATEOID => {
                let x = key as i32;
                ptr::copy_nonoverlapping(ptr::from_ref(&x).cast::<u8>(), dst, size_of::<i32>());
            }
            _ => {
                ptr::copy_nonoverlapping(ptr::from_ref(&key).cast::<u8>(), dst, size_of::<i64>());
            }
        }
    }
}
#[inline]
pub(super) unsafe fn col_rel_scan_info(
    index: *mut HostRel,
) -> Result<
    (
        *const SiftColDef,
        *const c_int,
        *const c_int,
        *const bool,
        *const bool,
        c_int,
        c_int,
        bool,
    ),
    SiftError,
> {
    let r = unsafe { pg_leaf!(RootOptions; i32s_0: 4, p0: index).try_run()? };
    Ok((
        r.p1.cast(),
        r.p2.cast(),
        r.p3.cast(),
        r.p4.cast(),
        r.p5.cast(),
        r.i32s_2,
        r.i32s_3,
        r.b0,
    ))
}
pub(crate) fn gbuf_register() {
    unsafe {
        {
            let _ = pg::scan_cache_register();
        }
    };
}
pub(crate) unsafe fn ordm_register_release_try(
    cxt: *mut HostMemCtx,
    g: *mut SiftOrdMergeC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        unsafe {
            Ok::<_, sift_host::SiftError>(pg::memory_context_register_reset_callback(
                g.cast(),
                cxt.cast(),
            ))
        },
        err,
    )
}
pub(crate) fn noskip_enabled() -> bool {
    unsafe { pg::no_skip() }
}
pub(crate) fn gdead_stat_add(delta: u64) {
    let _ = unsafe { pg::count_dead(delta) };
}
pub(crate) unsafe fn cgord_str_order_try(
    a: *const c_char,
    alen: u32,
    b: *const c_char,
    blen: u32,
    collid: u32,
    out: &mut c_int,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = sift_cgord_str_order(a, alen, b, blen, collid) };
    SiftStatus::Ok
}
pub(crate) struct OrdTuplesPgTryArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub(crate) scan: *mut sift_abi::HostIndexScan,
    pub(crate) pair: bool,
    pub(crate) out_type: &'a0 mut u32,
    pub(crate) out_gtype: &'a1 mut u32,
    pub(crate) out_ktup: &'a2 mut *mut c_void,
    pub(crate) out_ntup: &'a3 mut *mut c_void,
    pub(crate) out_koff: &'a4 mut usize,
    pub(crate) out_goff: &'a5 mut usize,
    pub(crate) out_goffn: &'a6 mut usize,
    pub(crate) err: &'a7 mut SiftErrBuf,
}
pub(crate) unsafe fn ord_tuples_pg_try(
    OrdTuplesPgTryArgs {
        scan,
        pair,
        out_type,
        out_gtype,
        out_ktup,
        out_ntup,
        out_koff,
        out_goff,
        out_goffn,
        err,
    }: OrdTuplesPgTryArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (_, _, _, desc, _, _, _, _) = unsafe { scan_fields(scan) };
        let (otype, attlen, _, _) = unsafe { tdesc_attr(desc.cast(), i32::from(pair), 0) };
        let mut vals = [0usize; INDEX_MAX_KEYS];
        let mut nulls = [true; INDEX_MAX_KEYS];
        let probe: i64 = 0x0102_0304_0506_0708;
        let gprobe: i64 = 0x1112_1314_1516_1718;
        let d = int_datum_of(otype, probe);
        *out_type = otype;
        let group = if pair {
            let (gtype, gattlen, _, _) = unsafe { tdesc_attr(desc.cast(), 0, 0) };
            *out_gtype = gtype;
            nulls[0] = false;
            vals[0] = int_datum_of(gtype, gprobe);
            Some((gtype, gattlen))
        } else {
            None
        };
        let (ntup, goffn, _) =
            unsafe { form_index_tuple(desc.cast(), vals.as_ptr(), nulls.as_ptr())? };
        let key = usize::from(pair);
        nulls[key] = false;
        vals[key] = d;
        let (ktup, start, ksz) =
            unsafe { form_index_tuple(desc.cast(), vals.as_ptr(), nulls.as_ptr())? };
        let koff = match group {
            Some((_, len)) => unsafe { tdesc_attr(desc.cast(), 1, start + len as usize).3 },
            None => start,
        };
        unsafe {
            let bytes = core::slice::from_raw_parts(ktup.cast::<u8>(), ksz);
            let mut chk = bytes.to_vec();
            chk[start..koff + attlen as usize].fill(0);
            if let Some((gtype, _)) = group {
                ord_key_put(gtype, chk.as_mut_ptr().add(start), gprobe);
            }
            ord_key_put(otype, chk.as_mut_ptr().add(koff), probe);
            if bytes != chk.as_slice() {
                return Err(inv_err(if pair {
                    "the index tuple of an ordered pair scan has its values elsewhere"
                } else {
                    "the index tuple of an ordered scan has its first value elsewhere"
                }));
            }
            *out_ktup = ktup;
            *out_ntup = ntup;
            *out_koff = koff;
            *out_goff = if pair { start } else { 0 };
            *out_goffn = if pair { goffn } else { 0 };
        }
        Ok(())
    })();
    status_from_res(res, err)
}
pub(crate) unsafe fn ord_open_heap_first_pg_try(
    scan: *mut sift_abi::HostIndexScan,
    so: *mut ColScanOpaqueC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let (_, idx, _, _, _, _, _, _) = scan_fields(scan);
            let rm = rel_meta_info(idx.cast())?;
            if (*so).heap.is_null() {
                (*so).heap = table_open(rm.indrelid, ACCESS_SHARE_LOCK)?;
            }
            if (*so).first.is_null() {
                let (_, first, _, _, _, natts, _, _) = col_rel_scan_info(idx.cast())?;
                let n = (natts + 1) as usize;
                let old = mcxt_switch((*so).cxt);
                let mem_res = palloc_cur(n * size_of::<c_int>(), false);
                mcxt_switch(old);
                let dst = mem_res?.cast::<c_int>();
                ptr::copy_nonoverlapping(first, dst, n);
                (*so).first = dst;
            }
            Ok(())
        })();
        status_from_res(res, err)
    }
}
pub(super) unsafe fn fetch_heap_tuple(
    so: &mut ColScanOpaqueC,
    snap: *mut sift_abi::HostSnap,
    tid: &CItemPointerData,
) -> Result<bool, SiftError> {
    unsafe {
        if so.fetch.is_null() {
            let old = mcxt_switch(so.cxt);
            let res = (|| -> Result<(), SiftError> {
                let rf = pg_leaf!(RootPage; i32s_0: 8, p0: so.heap).try_run()?;
                so.fetch = rf.p1;
                let rs = pg_leaf!(RootPage; i32s_0: 8, p0: so.heap, b1: true).try_run()?;
                so.slot = rs.p1.cast();
                Ok(())
            })();
            mcxt_switch(old);
            res?;
        }
        let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
        let req = pg_leaf!(RootPage; i32s_0: 9, p0: so.fetch, p1: snap, p2: so.slot, u32s_0: blk, u32s_1: u32::from(tid.ip_posid)).try_run()?;
        Ok(req.b0)
    }
}
pub(crate) struct OrdHeapKeyPgTryArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) scan: *mut sift_abi::HostIndexScan,
    pub(crate) so: *mut ColScanOpaqueC,
    pub(crate) pair: bool,
    pub(crate) otype: u32,
    pub(crate) gtype: u32,
    pub(crate) gcur: i64,
    pub(crate) t: &'a0 CItemPointerData,
    pub(crate) key: &'a1 mut i64,
    pub(crate) isnull: &'a2 mut bool,
    pub(crate) out: &'a3 mut bool,
    pub(crate) err: &'a4 mut SiftErrBuf,
}
pub(crate) unsafe fn ord_heap_key_pg_try(
    OrdHeapKeyPgTryArgs {
        scan,
        so,
        pair,
        otype,
        gtype,
        gcur,
        t,
        key,
        isnull,
        out,
        err,
    }: OrdHeapKeyPgTryArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let (_, idx, snap, _, _, _, _, _) = scan_fields(scan);
            let rm = rel_meta_info(idx.cast())?;
            if !fetch_heap_tuple(&mut *so, snap.cast(), t)? {
                *out = false;
                return Ok(());
            }
            let mut ok = true;
            if pair {
                let att0 = (*rm.indkey) as i32;
                let mut rg = pg_leaf!(RootPage; i32s_0: 10, p0:  (*so).slot , i32s_2: att0);
                rg.try_call()?;
                if rg.b0 || int_key_pg(gtype, rg.u64s_0 as usize)? != gcur {
                    ok = false;
                }
            }
            if ok {
                let att = (*rm.indkey.add(usize::from(pair))) as i32;
                let rg = pg_leaf!(RootPage; i32s_0: 10, p0:  (*so).slot , i32s_2: att).try_run()?;
                let isn = rg.b0;
                *isnull = isn;
                *key = if isn {
                    0
                } else {
                    int_key_pg(otype, rg.u64s_0 as usize)?
                };
            }
            *out = ok;
            Ok(())
        })();
        status_from_res(res, err)
    }
}
pub(crate) fn ord_work_mem_kb() -> usize {
    let r = unsafe { pg::col_am_oid() }.unwrap_or_default();
    r.0 as usize
}
pub(crate) fn ord_spill_visit() {
    unsafe {
        {
            let _ = pg::scan_phase_visit();
        }
    };
}
pub(crate) struct OrdSortBeginPgTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) cxt: *mut HostMemCtx,
    pub(crate) desc: bool,
    pub(crate) pair: bool,
    pub(crate) mem_kb: usize,
    pub(crate) sort_out: &'a0 mut *mut sift_abi::handles::Tuplesortstate,
    pub(crate) sput_out: &'a1 mut *mut sift_abi::HostSlot,
    pub(crate) sget_out: &'a2 mut *mut sift_abi::HostSlot,
    pub(crate) err: &'a3 mut SiftErrBuf,
}
pub(crate) unsafe fn ord_sort_begin_pg_try(
    OrdSortBeginPgTryArgs {
        cxt,
        desc,
        pair,
        mem_kb,
        sort_out,
        sput_out,
        sget_out,
        err,
    }: OrdSortBeginPgTryArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    let mut r = Default::default();
    let res = {
        unsafe { pg::ord_sort_create(desc, pair, cxt.cast(), mem_kb as u64) }.map(|value| {
            r = (value.0.cast(), value.1.cast(), value.2.cast());
        })
    };
    if res.is_ok() {
        *sort_out = r.2;
        *sput_out = r.0;
        *sget_out = r.1;
    }
    status_from_res(res, err)
}
pub(crate) unsafe fn ord_sort_put_pg_try(
    sort: *mut sift_abi::handles::Tuplesortstate,
    sput: *mut sift_abi::HostSlot,
    g: i64,
    k: i64,
    knull: bool,
    tid: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        unsafe { pg::ord_sort_put(sput.cast(), g, k, tid, knull, sort.cast()) },
        err,
    )
}
pub(crate) unsafe fn ord_sort_perform_pg_try(
    sort: *mut sift_abi::handles::Tuplesortstate,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(unsafe { pg::ord_sort_perform(sort.cast()) }, err)
}
pub(crate) struct OrdSortNextPgTryArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) sort: *mut sift_abi::handles::Tuplesortstate,
    pub(crate) sget: *mut sift_abi::HostSlot,
    pub(crate) g: &'a0 mut i64,
    pub(crate) k: &'a1 mut i64,
    pub(crate) knull: &'a2 mut bool,
    pub(crate) tid: &'a3 mut CItemPointerData,
    pub(crate) out: &'a4 mut bool,
    pub(crate) err: &'a5 mut SiftErrBuf,
}
pub(crate) unsafe fn ord_sort_next_pg_try(
    OrdSortNextPgTryArgs {
        sort,
        sget,
        g,
        k,
        knull,
        tid,
        out,
        err,
    }: OrdSortNextPgTryArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    let mut r: (bool, i64, bool, i64, u64) = Default::default();
    let res = {
        unsafe { pg::ord_sort_next(sget.cast(), sort.cast()) }.map(|value| {
            r = value;
        })
    };
    if res.is_ok() {
        {
            *out = r.0;
            if r.0 {
                *g = r.1;
                *knull = r.2;
                *k = r.3;
                *tid = key_to_tid_d(r.4);
            }
        }
    }
    status_from_res(res, err)
}
pub(crate) unsafe fn ord_sort_end_pg(
    sort: *mut sift_abi::handles::Tuplesortstate,
    sput: *mut sift_abi::HostSlot,
    sget: *mut sift_abi::HostSlot,
) {
    let mut r2 = pg_leaf!(RootPage; i32s_0: 7, p0: sput, b1: true);
    let mut r3 = pg_leaf!(RootPage; i32s_0: 7, p0: sget, b1: true);
    unsafe {
        {
            let _ = pg::ord_sort_end(sort.cast());
        };
        let _ = r2.try_call();
        let _ = r3.try_call();
    }
}
pub(crate) unsafe fn ord_pair_key_pg_try(
    scan: *mut sift_abi::HostIndexScan,
    gtype: u32,
    has_key: &mut bool,
    is_null: &mut bool,
    only: &mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let (_, _, _, _, _, nkeys, _, _) = scan_fields(scan);
            *has_key = nkeys > 0;
            *is_null = false;
            *only = 0;
            if nkeys > 0 {
                let r = pg::sk_argument(scan, 0);
                let (attno, strat, flags, arg) = (r.0, r.1, r.2, r.3 as usize);
                if nkeys != 1
                    || attno != 1
                    || strat != BT_EQUAL_STRATEGY as i32
                    || (flags & !SK_ISNULL as i32) != 0
                {
                    return Err(inv_err(
                        "an ordered pair scan with a condition that is not g = value",
                    ));
                }
                if (flags & SK_ISNULL as i32) != 0 {
                    *is_null = true;
                } else {
                    let v = int_key_pg(gtype, arg)?;
                    *only = v;
                }
            }
            Ok(())
        })();
        status_from_res(res, err)
    }
}
pub(crate) unsafe fn ord_check_open_pg_try(
    scan: *mut sift_abi::HostIndexScan,
    ordpair: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (_, _, _, desc, _, nkeys, _, _) = unsafe { scan_fields(scan) };
    let (typid, _, _, _) = unsafe { tdesc_attr(desc.cast(), 0, 0) };
    let ok = (nkeys == 0 || (ordpair && nkeys == 1)) && sift_col_ordered_type(typid);
    if !ok {
        return status_from_res(
            Err(inv_err(
                "an ordered scan with an index condition or a column it cannot order",
            )),
            err,
        );
    }
    SiftStatus::Ok
}
pub(crate) struct OrdFillPgArgs {
    pub(crate) scan: *mut sift_abi::HostIndexScan,
    pub(crate) ktup: *mut c_void,
    pub(crate) ntup: *mut c_void,
    pub(crate) otype: u32,
    pub(crate) gtype: u32,
    pub(crate) koff: usize,
    pub(crate) goff: usize,
    pub(crate) goffn: usize,
    pub(crate) pair: bool,
    pub(crate) g: i64,
    pub(crate) key: i64,
    pub(crate) isnull: bool,
    pub(crate) tid: *const CItemPointerData,
}
pub(crate) unsafe fn ord_fill_pg(
    OrdFillPgArgs {
        scan,
        ktup,
        ntup,
        otype,
        gtype,
        koff,
        goff,
        goffn,
        pair,
        g,
        key,
        isnull,
        tid,
    }: OrdFillPgArgs,
) {
    let t = if isnull { ntup } else { ktup };
    unsafe {
        if !isnull {
            ord_key_put(otype, t.cast::<u8>().add(koff), key);
        }
        if pair {
            ord_key_put(
                gtype,
                t.cast::<u8>().add(if isnull { goffn } else { goff }),
                g,
            );
        }
        let td = &*tid;
        let blk = ((td.bi_hi as u32) << 16) | (td.bi_lo as u32);
        {
            let _ = pg::scan_tuple(scan, blk, u32::from(td.ip_posid), false, true, t.cast());
        };
    }
}
pub(crate) unsafe fn ord_want_itup(scan: *const sift_abi::HostIndexScan) -> bool {
    unsafe { scan_fields(scan).6 }
}
pub(crate) unsafe fn ord_index_rel(scan: *const sift_abi::HostIndexScan) -> *mut c_void {
    unsafe { scan_fields(scan).1 }
}
pub(crate) unsafe fn ord_snapshot(scan: *const sift_abi::HostIndexScan) -> *mut sift_abi::HostSnap {
    unsafe { scan_fields(scan).2.cast() }
}
pub(crate) unsafe fn scan_opaque(scan: *const sift_abi::HostIndexScan) -> *mut ColScanOpaqueC {
    unsafe { scan_fields(scan).0 }
}
pub(crate) unsafe fn ambeginscan_pg_try(
    index: *mut HostRel,
    nkeys: c_int,
    norderbys: c_int,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r: *mut c_void = Default::default();
    let res = {
        unsafe { pg::scan_begin(index.cast(), nkeys, norderbys) }.map(|value| {
            r = value.cast();
        })
    };
    if res.is_ok() {
        unsafe { *out = r };
    }
    status_from_res(res, err)
}
pub(crate) unsafe fn fetch_end_pg(so: *mut ColScanOpaqueC) {
    unsafe {
        if !(*so).slot.is_null() {
            let mut r = pg_leaf!(RootPage; i32s_0: 7, p0: (*so).slot, b1: true);
            let _ = r.try_call();
            (*so).slot = ptr::null_mut();
        }
        if !(*so).fetch.is_null() {
            let mut r = pg_leaf!(RootPage; i32s_0: 7, p0: (*so).fetch, b0: true);
            let _ = r.try_call();
            (*so).fetch = ptr::null_mut();
        }
    }
}
pub(crate) unsafe fn amrescan_copy_keys(scan: *mut sift_abi::HostIndexScan, keys: *const c_void) {
    unsafe {
        {
            let _ = pg::scan_keys(scan, keys.cast_mut());
        }
    };
}
pub(crate) unsafe fn amendscan_finish_pg_try(
    scan: *mut sift_abi::HostIndexScan,
    so: *mut ColScanOpaqueC,
    dirty_rows: i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let (_, idx, _, _, _, _, _, _) = scan_fields(scan);
            let rm = rel_meta_info(idx.cast())?;
            {
                let (scx, cxt) = ((*so).scx, (*so).cxt);
                if !(*so).heap.is_null() {
                    table_close((*so).heap, NO_LOCK)?;
                }
                crate::root::pg_callbacks::mcxt_delete(scx);
                crate::root::pg_callbacks::mcxt_delete(cxt);
                sift_col_maint_tick(rm.oid, dirty_rows);
            }
            Ok(())
        })();
        status_from_res(res, err)
    }
}
