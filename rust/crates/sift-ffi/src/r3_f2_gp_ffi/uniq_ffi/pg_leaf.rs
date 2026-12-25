//! Pure-Rust host leaf wrappers and unique-index orchestration,
//! replacing `src/host_pg/f2_uniq_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

pub(super) use sift_abi::agg::SIFT_CELL_INT;
pub(super) use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR};
pub(super) use sift_abi::pg::NUMERICOID;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_OID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2d_storage_ffi::abi::{CColValue, CPartDesc};
use crate::f2d_storage_ffi::abi_structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2d_storage_ffi::f2_cache_ffi::{CSiftPlanSnapshot, sift_f2_manifest_meta};
use crate::guard::host_try;
use crate::r3_core_ffi::memtrack::sift_mem_budget_bytes;
use crate::r3_f2_gp_ffi::du_pg::{
    SiftF2DuReq, du_fast, du_op, du_op_res, res_to_status, reset_mcxt, unit_to_status,
};
use crate::r3_f2_gp_ffi::gbuf_ffi::CPinPtr;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::granule_part_ffi::part_ngranules;
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_ctx_delete;
use crate::r3_f2_gp_ffi::uniq_ffi::parts::sift_r3_uniq_parts_prune;
use crate::r3_f2_gp_ffi::uniq_ffi::shm::{
    sift_r3_uniq_shm_probe, sift_uniq_key_add, sift_uniq_key_begin, sift_uniq_shm_release,
};
use crate::r3_f2_gp_ffi::uniq_ffi::slab::sift_r3_uniq_slab_prune;
use crate::r3_f2_gp_ffi::uniq_ffi::unique::sift_f2_unique_key_exact;
use crate::r3_f2_gp_ffi::uniq_ffi::{
    CF2KeyRange, CItemPointerData, CRelFileLocator, CUniqConflict, CUniqFpPutFn, CUniqHits,
    CUniqKey, CUniqLookup, CUniqSlabKeyFn, SIFT_UNIQ_HITS, SIZEOF_PART_TAIL_VIEW,
    SIZEOF_PARTITION_ENTRY, plan_npartitions, plan_partitions, plan_partlists, plan_tails,
    sift_r3_uniq_rel_locator, sift_r3_uniq_stage_flush_try, sift_r3_uniq_xid_is_current,
    tv_l0_head, uniq_bloom_tag,
};

pub(super) const INDEX_MAX_KEYS: usize = 32;
pub(super) const SK_ISNULL: i32 = 0x0001;
const SK_SEARCHNULL: i32 = 0x0040;
pub(super) const BTEQUAL_STRATEGY: i32 = 3;
pub(super) const SNAPSHOT_DIRTY: i32 = 4;
pub(super) const SIFT_BUDGET_MAINT_MEM: c_int = 2;

pub(super) unsafe fn du_drop_fetch_slot(fetch: *mut c_void, slot: *mut c_void) {
    let mut er = SiftF2DuReq::default();
    er.i32s[0] = 2;
    er.p[0] = fetch;
    er.p[1] = slot;
    let _ = unsafe { du_op_res(13, &mut er) };
}

#[repr(C)]
pub(super) struct R3UniqueKey {
    pub(super) n: c_int,
    pub(super) nulls_not_distinct: bool,
    pub(super) subtype: [u32; INDEX_MAX_KEYS],
    pub(super) collation: [u32; INDEX_MAX_KEYS],
    pub(super) lt: [u32; INDEX_MAX_KEYS],
    pub(super) eq_fn_oid: [u32; INDEX_MAX_KEYS],
    pub(super) typlen: [i16; INDEX_MAX_KEYS],
    pub(super) typbyval: [bool; INDEX_MAX_KEYS],
    pub(super) fmgr_buf: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct R3Row {
    pub(super) index: *mut c_void,
    pub(super) info: *mut c_void,
    pub(super) estate: *mut c_void,
}

#[repr(C)]
pub(super) struct R3UniqueInsert {
    pub(super) k: R3UniqueKey,
    pub(super) row: R3Row,
    pub(super) probe_cx: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct R3PublishedProbe {
    pub(super) parts: *const c_void,
    pub(super) range: CF2KeyRange,
    pub(super) version: u64,
    pub(super) scope_gen: u64,
}

const _: () = assert!(size_of::<R3PublishedProbe>() <= 24 * size_of::<u64>());

#[repr(C)]
pub(super) struct R3UniqueBuild {
    pub(super) heap: *mut c_void,
    pub(super) index: *mut c_void,
    pub(super) key: R3UniqueKey,
    pub(super) desc: *mut c_void,
    pub(super) sort: *mut c_void,
    pub(super) put: *mut c_void,
}

struct R3SlabKey {
    k: *mut R3UniqueKey,
    row: *const R3Row,
    err: *mut SiftErrBuf,
    status: SiftStatus,
}

struct R3PartTags {
    tag: *mut u32,
    n: u32,
    cap: u32,
}

#[inline]
pub(super) fn item_ptr_eq(a: CItemPointerData, b: CItemPointerData) -> bool {
    a.bi_hi == b.bi_hi && a.bi_lo == b.bi_lo && a.ip_posid == b.ip_posid
}

#[inline]
fn tid_set(dst: &mut CItemPointerData, tid64: u64) {
    let blk = (tid64 >> 16) as u32;
    dst.bi_hi = (blk >> 16) as u16;
    dst.bi_lo = (blk & 0xFFFF) as u16;
    dst.ip_posid = (tid64 & 0xFFFF) as u16;
}

#[inline]
fn xid_valid(xid: u32) -> bool {
    xid != 0
}

pub(super) unsafe fn index_meta(index: *mut c_void, k: i32) -> SiftF2DuReq {
    let mut r = SiftF2DuReq::default();
    r.p[0] = index;
    r.i32s[0] = k;
    unsafe { du_fast(5, &mut r) };
    r
}

pub(super) unsafe fn key_init(k: &mut R3UniqueKey, index: *mut c_void) -> Result<(), SiftError> {
    let m0 = unsafe { index_meta(index, -1) };
    let n = m0.i32s[1];
    k.n = n;
    k.nulls_not_distinct = m0.i32s[2] != 0;
    for i in 0..n as usize {
        let mi = unsafe { index_meta(index, i as i32) };
        k.collation[i] = mi.u32s[1];
        k.typbyval[i] = mi.i32s[5] != 0;
    }
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = n;
    r.p[0] = index;
    r.p[1] = k.subtype.as_mut_ptr().cast();
    r.p[2] = k.lt.as_mut_ptr().cast();
    r.p[3] = k.eq_fn_oid.as_mut_ptr().cast();
    r.p[4] = k.typlen.as_mut_ptr().cast();
    unsafe { du_op_res(11, &mut r)? };
    k.fmgr_buf = r.p[5];
    Ok(())
}

pub(super) unsafe fn key_has_null(k: &R3UniqueKey, isnull: *const bool) -> bool {
    for i in 0..k.n as usize {
        if unsafe { *isnull.add(i) } {
            return true;
        }
    }
    false
}

pub(super) unsafe fn key_equal(
    k: &R3UniqueKey,
    a: *const usize,
    an: *const bool,
    b: *const usize,
    bn: *const bool,
) -> Result<bool, SiftError> {
    for i in 0..k.n as usize {
        let ai = unsafe { *an.add(i) };
        let bi = unsafe { *bn.add(i) };
        if ai || bi {
            if ai != bi {
                return Ok(false);
            }
            continue;
        }
        let mut r = SiftF2DuReq::default();
        r.i32s[0] = 1;
        r.i32s[1] = i as i32;
        r.p[0] = k.fmgr_buf;
        r.u32s[0] = k.collation[i];
        r.u64s[0] = unsafe { *a.add(i) } as u64;
        r.u64s[1] = unsafe { *b.add(i) } as u64;
        unsafe { du_op_res(11, &mut r)? };
        if r.u64s[2] == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) unsafe fn key_hash(
    k: &R3UniqueKey,
    values: *const usize,
    isnull: *const bool,
) -> Result<u32, SiftError> {
    let mut h: u32 = 0;
    let n = k.n as usize;
    for i in 0..n {
        if !unsafe { *isnull.add(i) } {
            let mut r = SiftF2DuReq::default();
            r.i32s[0] = 2;
            r.i32s[1] = (n + i) as i32;
            r.p[0] = k.fmgr_buf;
            r.u32s[0] = k.collation[i];
            r.u32s[2] = h;
            r.u64s[0] = unsafe { *values.add(i) } as u64;
            unsafe { du_op_res(11, &mut r)? };
            h = r.u32s[2];
        }
    }
    Ok(h)
}

pub(super) unsafe fn registry_key(
    k: &R3UniqueKey,
    index: *mut c_void,
    hash: u32,
    values: *const usize,
    isnull: *const bool,
    rk: *mut CUniqKey,
) -> Result<(), SiftError> {
    let loc = unsafe { sift_r3_uniq_rel_locator(index) };
    unsafe { sift_uniq_key_begin(rk, &loc, hash, k.n) };
    let n = k.n as usize;
    for i in 0..n {
        let nl = unsafe { *isnull.add(i) };
        let val = unsafe { *values.add(i) };
        let h64 = if nl {
            0
        } else {
            let mut r = SiftF2DuReq::default();
            r.i32s[0] = 1;
            r.i32s[1] = (2 * n + i) as i32;
            r.p[0] = k.fmgr_buf;
            r.u32s[0] = k.collation[i];
            r.u64s[0] = val as u64;
            r.u64s[1] = 0;
            unsafe { du_op_res(11, &mut r)? };
            r.u64s[2]
        };
        unsafe { sift_uniq_key_add(rk, val, nl, k.typlen[i], k.typbyval[i], h64) };
    }
    Ok(())
}

unsafe fn row_key(
    row: &R3Row,
    slot: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
) -> Result<(), SiftError> {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 3;
    r.p[0] = row.index;
    r.p[1] = row.info;
    r.p[2] = slot;
    r.p[3] = row.estate;
    r.p[4] = values.cast();
    r.p[5] = isnull.cast();
    unsafe { du_op_res(12, &mut r) }
}

unsafe fn reset_estate(estate: *mut c_void) -> Result<(), SiftError> {
    if estate.is_null() {
        return Ok(());
    }
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 2;
    r.p[0] = estate;
    unsafe { du_op_res(12, &mut r) }
}

pub(super) unsafe fn row_has_key(
    k: &R3UniqueKey,
    row: &R3Row,
    slot: *mut c_void,
    values: *const usize,
    isnull: *const bool,
) -> Result<bool, SiftError> {
    let mut have = [0usize; INDEX_MAX_KEYS];
    let mut have_null = [false; INDEX_MAX_KEYS];
    unsafe { row_key(row, slot, have.as_mut_ptr(), have_null.as_mut_ptr())? };
    let eq = unsafe { key_equal(k, have.as_ptr(), have_null.as_ptr(), values, isnull)? };
    unsafe { reset_estate(row.estate)? };
    Ok(eq)
}

unsafe extern "C" fn slab_key_fp_cb(arg: *mut c_void, slot: *mut c_void) -> u64 {
    let s = unsafe { &mut *arg.cast::<R3SlabKey>() };
    if s.status != SiftStatus::Ok {
        return 0;
    }
    let mut values = [0usize; INDEX_MAX_KEYS];
    let mut isnull = [false; INDEX_MAX_KEYS];
    let mut rk = CUniqKey::default();
    let res = (|| -> Result<u64, SiftError> {
        let k = unsafe { &*s.k };
        let row = unsafe { &*s.row };
        unsafe { row_key(row, slot, values.as_mut_ptr(), isnull.as_mut_ptr())? };
        unsafe { registry_key(k, row.index, 0, values.as_ptr(), isnull.as_ptr(), &mut rk)? };
        unsafe { reset_estate(row.estate)? };
        Ok(
            if unsafe { key_has_null(k, isnull.as_ptr()) } && !k.nulls_not_distinct {
                0
            } else {
                rk.fp64
            },
        )
    })();
    match res {
        Ok(fp) => fp,
        Err(e) => {
            if let Some(eb) = unsafe { s.err.as_mut() } {
                e.write_to_buf(eb);
            }
            s.status = e.status();
            0
        }
    }
}

pub(super) unsafe fn eq_keys(
    k: &R3UniqueKey,
    values: *const usize,
    isnull: *const bool,
    keys_buf: *mut u8,
) -> Result<(), SiftError> {
    for i in 0..k.n as usize {
        let nl = unsafe { *isnull.add(i) };
        let mut r = SiftF2DuReq::default();
        r.i32s[0] = 4;
        r.i32s[1] = if nl { SK_ISNULL | SK_SEARCHNULL } else { 0 };
        r.i32s[2] = (i + 1) as i32;
        r.u32s[0] = k.subtype[i];
        r.u32s[1] = k.collation[i];
        r.u32s[2] = if nl { INVALID_OID } else { k.eq_fn_oid[i] };
        r.u64s[0] = if nl {
            0
        } else {
            (unsafe { *values.add(i) }) as u64
        };
        r.p[0] = keys_buf.cast();
        unsafe { du_op_res(13, &mut r)? };
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn warm_probe(
    k: *mut R3UniqueKey,
    row: *const R3Row,
    heap: *mut c_void,
    rk: *const CUniqKey,
    values: *const usize,
    isnull: *const bool,
    allow_cover: bool,
    cx: *mut c_void,
) -> Result<R3PublishedProbe, SiftError> {
    let mut keys_buf = [0u64; INDEX_MAX_KEYS * 10];
    let old = unsafe { sift_r3_mcxt_current() };
    unsafe { sift_r3_mcxt_switch(cx) };
    let range_res = (|| -> Result<CF2KeyRange, SiftError> {
        unsafe { eq_keys(&*k, values, isnull, keys_buf.as_mut_ptr().cast())? };
        let mut range = unsafe { core::mem::zeroed::<CF2KeyRange>() };
        let mut lr = SiftF2DuReq::default();
        lr.i32s[0] = 1;
        lr.i32s[1] = unsafe { (*k).n };
        lr.p[0] = unsafe { (*row).index };
        lr.p[1] = keys_buf.as_mut_ptr().cast();
        lr.p[2] = (&raw mut range).cast();
        unsafe { du_op_res(10, &mut lr)? };
        Ok(range)
    })();
    unsafe { sift_r3_mcxt_switch(old) };
    let range = range_res?;
    let mut pr = SiftF2DuReq::default();
    pr.i32s[0] = 5;
    pr.p[0] = unsafe { (*row).index };
    pr.p[1] = cx;
    pr.p[2] = (&raw const range).cast_mut().cast();
    unsafe { du_op_res(10, &mut pr)? };
    let plan = pr.p[1];
    let snap = unsafe { &*plan.cast::<CSiftPlanSnapshot>() };
    let mut eb = SiftErrBuf::zeroed();
    let mut sk = R3SlabKey {
        k,
        row,
        err: &mut eb,
        status: SiftStatus::Ok,
    };
    let mut parts: *const c_void = ptr::null();
    host_try(|err| unsafe {
        sift_r3_uniq_parts_prune(
            (*row).index,
            heap,
            plan,
            &range,
            (*rk).fp64,
            slab_key_fp_cb,
            (&raw mut sk).cast(),
            allow_cover,
            cx,
            &mut parts,
            err,
        )
    })?;
    if sk.status != SiftStatus::Ok {
        return Err(crate::r3_f2_gp_ffi::err_from_buf(sk.status, &eb));
    }
    Ok(R3PublishedProbe {
        parts,
        range,
        version: snap.manifest_version,
        scope_gen: snap.scope_dir_gen,
    })
}

pub(super) unsafe fn published_plan(
    k: *mut R3UniqueKey,
    row: *const R3Row,
    heap: *mut c_void,
    rk: *const CUniqKey,
    probe: &R3PublishedProbe,
    cx: *mut c_void,
) -> Result<*const c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut sk = R3SlabKey {
        k,
        row,
        err: &mut eb,
        status: SiftStatus::Ok,
    };
    let lo = if probe.range.has_lo {
        probe.range.lo.as_ptr()
    } else {
        ptr::null()
    };
    let hi = if probe.range.has_hi {
        probe.range.hi.as_ptr()
    } else {
        ptr::null()
    };
    let mut out: *const c_void = ptr::null();
    host_try(|err| unsafe {
        sift_r3_uniq_slab_prune(
            (*row).index,
            heap,
            probe.parts,
            lo,
            hi,
            (*rk).fp64,
            slab_key_fp_cb,
            (&raw mut sk).cast(),
            cx,
            &mut out,
            err,
        )
    })?;
    if sk.status != SiftStatus::Ok {
        return Err(crate::r3_f2_gp_ffi::err_from_buf(sk.status, &eb));
    }
    Ok(out)
}

pub(super) unsafe fn probe_staged(
    index: *mut c_void,
    rk: *const CUniqKey,
    hits: *mut CUniqHits,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_r3_uniq_shm_probe(rk, hits, eb) })?;
    let mut own: c_int = 0;
    let h = unsafe { &*hits };
    for i in 0..h.n as usize {
        if unsafe { sift_r3_uniq_xid_is_current((*h.hit.add(i)).xid) } {
            own += 1;
        }
    }
    if own > SIFT_UNIQ_HITS {
        unsafe { sift_host_free(h.hit.cast()) };
        host_try(|eb| unsafe { sift_r3_uniq_stage_flush_try(index, eb) })?;
        let loc = unsafe { sift_r3_uniq_rel_locator(index) };
        unsafe { sift_uniq_shm_release(&loc) };
        host_try(|eb| unsafe { sift_r3_uniq_shm_probe(rk, hits, eb) })?;
    }
    Ok(())
}

pub(super) unsafe fn judge(
    c: &mut CUniqConflict,
    dirty_buf: *mut c_void,
    at: CItemPointerData,
    in_stage: bool,
) {
    let mut dr = SiftF2DuReq::default();
    dr.i32s[0] = 1;
    dr.p[0] = dirty_buf;
    unsafe { du_fast(8, &mut dr) };
    let xwait = if xid_valid(dr.u32s[0]) {
        dr.u32s[0]
    } else {
        dr.u32s[1]
    };
    c.xwait = xwait;
    c.token = dr.u32s[2];
    c.at = at;
    c.in_stage = in_stage;
    c.found = if xid_valid(xwait) { 2 } else { 1 };
}

/* ---- Public hook replacements for `uniq_ffi/mod.rs` ---- */

pub unsafe fn sift_r3_uniq_register_shm_cbs_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 0;
    unsafe { du_op(10, &mut r, err) }
}

pub unsafe fn sift_r3_uniq_lru_find(
    is_parts: bool,
    loc: *const CRelFileLocator,
    part_id: u64,
    entry_out: *mut *mut c_void,
    used_out: *mut u64,
) -> *mut c_void {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 9;
    r.i32s[1] = i32::from(is_parts);
    r.p[0] = loc.cast_mut().cast();
    r.u64s[0] = part_id;
    let mut eb = SiftErrBuf::zeroed();
    if unsafe { du_op(10, &mut r, &mut eb) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    if !r.p[1].is_null() {
        if !entry_out.is_null() {
            unsafe { *entry_out = r.p[2] };
        }
        if !used_out.is_null() {
            unsafe { *used_out = r.u64s[1] };
        }
    }
    r.p[1]
}

pub unsafe fn sift_r3_uniq_lru_enter_try(
    is_parts: bool,
    loc: *const CRelFileLocator,
    part_id: u64,
    filter: *mut c_void,
    entry_out: *mut *mut c_void,
    used_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = i32::from(is_parts);
    r.p[0] = loc.cast_mut().cast();
    r.p[1] = filter;
    r.u64s[0] = part_id;
    let st = unsafe { du_op(10, &mut r, err) };
    if st == SiftStatus::Ok {
        if !entry_out.is_null() {
            unsafe { *entry_out = r.p[2] };
        }
        if !used_out.is_null() {
            unsafe { *used_out = r.u64s[1] };
        }
    }
    st
}

pub unsafe fn sift_r3_uniq_lru_forget(is_parts: bool, loc: *const CRelFileLocator) {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 7;
    r.i32s[1] = i32::from(is_parts);
    r.p[0] = loc.cast_mut().cast();
    unsafe { du_fast(4, &mut r) };
}

pub unsafe fn sift_r3_uniq_parts_lru_set_filter(entry: *mut c_void, filter: *mut c_void) {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 8;
    r.p[0] = entry;
    r.p[1] = filter;
    unsafe { du_fast(4, &mut r) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_uniq_fold_tids_try(
    heap: *mut c_void,
    tids: *const CItemPointerData,
    n: u32,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
    put: CUniqFpPutFn,
    put_arg: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<bool, SiftError> {
        let mut br = SiftF2DuReq::default();
        br.i32s[0] = 0;
        br.p[0] = heap;
        unsafe { du_op_res(13, &mut br)? };
        let fetch = br.p[1];
        let slot = br.p[2];
        let mut room = true;
        let step = (|| -> Result<(), SiftError> {
            for i in 0..n as usize {
                if !room {
                    break;
                }
                let mut tid = unsafe { *tids.add(i) };
                let mut fr = SiftF2DuReq::default();
                fr.i32s[0] = 1;
                fr.p[0] = fetch;
                fr.p[1] = (&raw mut tid).cast();
                fr.p[2] = ptr::null_mut();
                fr.p[3] = slot;
                unsafe { du_op_res(13, &mut fr)? };
                if fr.i32s[1] != 0 {
                    let fp = unsafe { key_fp(arg, slot) };
                    room = fp == 0 || unsafe { put(put_arg, fp) };
                }
            }
            Ok(())
        })();
        unsafe { du_drop_fetch_slot(fetch, slot) };
        step?;
        Ok(room)
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(ok) = v {
        unsafe { *out = ok };
    }
    st
}

pub unsafe fn sift_r3_uniq_rel_spec_snap_try(
    index: *mut c_void,
    need_snap: bool,
    spec_out: *mut *const c_void,
    snap_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 7;
    r.p[0] = index;
    let st = unsafe { du_op(10, &mut r, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { *spec_out = r.p[1] };
    if need_snap {
        let mut sr = SiftF2DuReq::default();
        sr.i32s[0] = 3;
        let st2 = unsafe { du_op(10, &mut sr, err) };
        if st2 != SiftStatus::Ok {
            return st2;
        }
        unsafe { *snap_out = sr.p[1] };
    }
    SiftStatus::Ok
}

pub unsafe fn sift_r3_uniq_plan_hydrated_get_try(
    index: *mut c_void,
    cx: *mut c_void,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 6;
    r.p[0] = index;
    r.p[1] = cx;
    let st = unsafe { du_op(10, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[1] };
    }
    st
}

unsafe extern "C" fn part_tag_put_cb(arg: *mut c_void, fp: u64) -> bool {
    let t = unsafe { &mut *arg.cast::<R3PartTags>() };
    if t.n == t.cap {
        return false;
    }
    unsafe { *t.tag.add(t.n as usize) = uniq_bloom_tag(fp) };
    t.n += 1;
    true
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_uniq_read_part_tags_try(
    index: *mut c_void,
    heap: *mut c_void,
    partition_id: u64,
    d: *const CPartDesc,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
    tags_buf: *mut u32,
    cap: u32,
    n_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(u32, bool), SiftError> {
        let mut pr = crate::r3_f2_gp_ffi::du_pg::du_req(8, 0, index, d.cast_mut().cast());
        pr.u32s[0] = partition_id as u32;
        unsafe { du_op_res(13, &mut pr)? };
        let pin = pr.p[2];
        let mut cxr = crate::r3_f2_gp_ffi::du_pg::du_req(
            0,
            4,
            unsafe { sift_r3_mcxt_current() },
            c"sift unique part keys".as_ptr().cast_mut().cast(),
        );
        let cx_res = unsafe { du_op_res(12, &mut cxr) };
        if let Err(e) = cx_res {
            let mut ur = SiftF2DuReq::default();
            ur.i32s[0] = 9;
            ur.p[0] = pin;
            let _ = unsafe { du_op_res(13, &mut ur) };
            return Err(e);
        }
        let cx = cxr.p[1];
        let old = unsafe { sift_r3_mcxt_current() };
        unsafe { sift_r3_mcxt_switch(cx) };
        let mut pt = R3PartTags {
            tag: tags_buf,
            n: 0,
            cap,
        };
        let mut room = true;
        let loop_res = (|| -> Result<(), SiftError> {
            let pp = CPinPtr(pin.cast());
            let part = unsafe { pp.part() };
            let gdir = unsafe { pp.gdir() };
            let ng = unsafe { part_ngranules(part) };
            for g in 0..ng {
                if !room {
                    break;
                }
                let nrows = u32::from(unsafe { (*gdir.add(g as usize)).nrows });
                let mut tr = SiftF2DuReq::default();
                tr.i32s[0] = 10;
                tr.p[0] = index;
                tr.p[1] = part;
                tr.p[2] = gdir.cast_mut().cast();
                tr.u32s[0] = g;
                unsafe { du_op_res(13, &mut tr)? };
                let addr = tr.p[2].cast::<u64>();
                let mut tids = vec![CItemPointerData::default(); nrows.max(1) as usize];
                for i in 0..nrows as usize {
                    tid_set(&mut tids[i], unsafe { *addr.add(i) });
                }
                host_try(|eb| unsafe {
                    sift_r3_uniq_fold_tids_try(
                        heap,
                        tids.as_ptr(),
                        nrows,
                        key_fp,
                        arg,
                        part_tag_put_cb,
                        (&raw mut pt).cast(),
                        &mut room,
                        eb,
                    )
                })?;
                unsafe { reset_mcxt(cx) };
            }
            Ok(())
        })();
        let mut ur = SiftF2DuReq::default();
        ur.i32s[0] = 9;
        ur.p[0] = pin;
        let _ = unsafe { du_op_res(13, &mut ur) };
        unsafe {
            sift_r3_mcxt_switch(old);
            sift_r3_rb_ctx_delete(cx);
        }
        loop_res?;
        Ok((pt.n, room))
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some((n, ok)) = v {
        unsafe {
            *n_out = n;
            *ok_out = ok;
        }
    }
    st
}

pub unsafe fn sift_r3_uniq_read_part_sec_try(
    index: *mut c_void,
    partition_id: u64,
    d: *const CPartDesc,
    len_out: *mut u64,
    raw_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(u64, *mut c_void), SiftError> {
        let mut pr = SiftF2DuReq::default();
        pr.i32s[0] = 8;
        pr.p[0] = index;
        pr.p[1] = d.cast_mut().cast();
        pr.u32s[0] = partition_id as u32;
        unsafe { du_op_res(13, &mut pr)? };
        let pin = pr.p[2];
        let pp = CPinPtr(pin.cast());
        let mut sr = SiftF2DuReq::default();
        sr.i32s[0] = 11;
        sr.p[0] = index;
        sr.p[1] = unsafe { pp.part() };
        let sres = unsafe { du_op_res(13, &mut sr) };
        let mut ur = SiftF2DuReq::default();
        ur.i32s[0] = 9;
        ur.p[0] = pin;
        let _ = unsafe { du_op_res(13, &mut ur) };
        sres?;
        Ok((sr.u64s[0], sr.p[2]))
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some((len, raw)) = v {
        unsafe {
            *len_out = len;
            *raw_out = raw;
        }
    }
    st
}

pub use super::pg_ops::*;
