//! Pure-Rust host leaf wrappers and consolidation orchestration for `delvec_ffi`,
//! replacing `src/host_pg/f2_del_pg.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2_fsm_manifest_ffi::fsm_rt_core::{alloc_inner, alloc_stream_into_inner};
use crate::f2_fsm_manifest_ffi::fsm_rt_release::alloc_meta_page_top_inner;
use crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::{new_gen_inner, read_parts_vec};
use crate::f2_fsm_manifest_ffi::mf_rt_write::manifest_commit_inner;
use crate::f2_storage::store::store_open_impl;
use crate::f2d_storage_ffi::abi::{CExtent, CGranuleDesc, CPartDesc};
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::{
    sift_f2_pace_pay, sift_f2_step_budget, sift_maint_step_active, sift_maint_step_spent,
};
use crate::guard::host_try;
use crate::r3_core_ffi::horizon::{sift_horizon_vacuum_read_end, sift_rs_r3_horizon_vac_acquire};
use crate::r3_core_ffi::memtrack::{
    CMemTracker, sift_mem_end, sift_mem_pressure, sift_rs_r3_mem_init,
};
use crate::r3_f2_fm_ffi::fsm_release_guard::{
    CSiftUncommittedGuard, sift_rs_uncommitted_guard_track_blocks,
    sift_rs_uncommitted_guard_track_extents, sift_uncommitted_guard_disarm,
    sift_uncommitted_guard_finish, sift_uncommitted_guard_init,
};
use crate::r3_f2_gp_ffi::delvec_ffi::dv_delta_exports::sift_r3_dv_stamp;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::{
    sift_dv_gran_free, sift_dv_walk_end, sift_r3_dv_extents_push, sift_r3_dv_walk_begin,
    sift_r3_dv_walk_next,
};
use crate::r3_f2_gp_ffi::delvec_ffi::write::{
    CDvBuilder, sift_dvb_new, sift_r3_dvb_finish, sift_r3_dvb_gran, sift_r3_dvb_raw,
};
use crate::r3_f2_gp_ffi::delvec_ffi::{
    CChainStamp, CDvAppend, CDvGran, CDvHeaderData, CDvHorizon, CDvOps, CDvQPage, CDvStream,
    CDvWalk, CDvWriteFn, SIFT_DV_FLAG_DELTA_TAIL, SIFT_DV_MAGIC, SIFT_PART_FLAG_DV_SETTLED,
};
use crate::r3_f2_gp_ffi::du_pg::{
    SiftF2DuReq, alloc_small_cx, du_fast, du_op, du_op_res, maint_step_can_write_est,
    mf_find_entry_inner, part_change_lock_res, part_change_unlock, res_to_status, reset_mcxt,
    unit_to_status,
};
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open_desc;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::granule_part_ffi::part_ngranules;
use crate::r3_f2_gp_ffi::{corrupt_err, scope_alloc};

const SIFT_DV_CONSOLIDATE_TAIL_BYTES: u32 = 1024;
use crate::abi::SIFT_BUDGET_MAINT_MEM;
use crate::f2::storage::abi::consts::SIFT_FSM_MAX_EXTENT;
use crate::f2::storage::abi::consts::SIFT_PART_DESC_DV_TAIL_KNOWN;
use crate::f2::storage::abi::consts::SIFT_PART_DESC_HAS_DELTA_TAIL;

#[inline]
fn payload_bytes(nblocks: u32) -> u64 {
    u64::from(nblocks) * (SIFT_PAGE_PAYLOAD as u64)
}

#[inline]
fn payload_pages(bytes: u64) -> u64 {
    bytes.div_ceil(SIFT_PAGE_PAYLOAD as u64)
}

pub unsafe fn sift_r3_dv_ops_fxid(
    ops: *const CDvOps,
    xmax: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 0;
    r.p[0] = ops.cast_mut().cast();
    r.u32s[0] = xmax;
    let st = unsafe { du_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.u64s[0] };
    }
    st
}

pub unsafe fn sift_r3_dv_ops_committed(
    ops: *const CDvOps,
    xmax: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 1;
    r.p[0] = ops.cast_mut().cast();
    r.u32s[0] = xmax;
    let st = unsafe { du_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.u64s[0] != 0 };
    }
    st
}

pub unsafe fn sift_r3_dv_meta_upgrade_v2(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 2;
    r.p[0] = rel;
    unsafe { du_op(1, &mut r, err) }
}

pub unsafe fn sift_r3_dv_test_fail_replace(dv_blk: u32) -> bool {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 2;
    r.u32s[0] = dv_blk;
    unsafe { du_fast(3, &mut r) };
    r.i32s[1] != 0
}

pub unsafe fn sift_r3_dv_fsm_alloc_meta(
    rel: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(alloc_meta_page_top_inner(rel), err) };
    if let Some(blk) = v {
        unsafe { *out = blk };
    }
    st
}

pub unsafe fn sift_r3_dv_fsm_alloc(
    rel: *mut c_void,
    npages: u32,
    out: *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(alloc_inner(rel, npages), err) };
    if let Some(ext) = v {
        unsafe {
            *out = CExtent {
                start: ext.start,
                nblocks: ext.nblocks,
            };
        }
    }
    st
}

pub unsafe fn sift_r3_dv_fsm_alloc_stream(
    rel: *mut c_void,
    npages: u32,
    exts: *mut CExtent,
    cap: c_int,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut n: c_int = 0;
    let res = unsafe {
        alloc_stream_into_inner(
            rel,
            u64::from(npages),
            SIFT_FSM_MAX_EXTENT,
            exts.cast(),
            cap,
            &mut n,
        )
    };
    let st = unsafe { unit_to_status(res, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_n = n };
    }
    st
}

pub unsafe fn sift_r3_dv_guard_track_blocks(
    g: *mut c_void,
    blks: *const u32,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_uncommitted_guard_track_blocks(g.cast(), blks, n, err) }
}

pub unsafe fn sift_r3_dv_guard_track_extents(
    g: *mut c_void,
    exts: *const CExtent,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_uncommitted_guard_track_extents(g.cast(), exts.cast(), n, err) }
}

pub unsafe fn sift_r3_dv_write_fn_try(
    write_fn: CDvWriteFn,
    rel: *mut c_void,
    q: *const CDvQPage,
    nq: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 3;
    r.i32s[1] = nq;
    r.p[0] = rel;
    r.p[1] = write_fn as *mut c_void;
    r.p[2] = q.cast_mut().cast();
    unsafe { du_op(1, &mut r, err) }
}

pub unsafe fn sift_r3_dv_settle_aux_try(
    op: c_int,
    rel: *mut c_void,
    blk: u32,
    xid: u64,
    out_ptr: *mut *mut c_void,
    out_i32: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if op == 0 {
        let (v, st) = unsafe { res_to_status(store_open_impl(rel), err) };
        if let Some(p) = v {
            unsafe { *out_ptr = p.cast() };
        }
        return st;
    }
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = if op == 1 { 7 } else { 8 };
    r.p[0] = rel;
    r.u32s[0] = blk;
    r.u64s[0] = xid;
    let st = unsafe { du_op(1, &mut r, err) };
    if st == SiftStatus::Ok && op == 2 && !out_i32.is_null() {
        unsafe { *out_i32 = r.i32s[1] };
    }
    st
}

pub unsafe fn sift_r3_dv_write_delta_try(
    rel: *mut c_void,
    d: *const CPartDesc,
    append: *const CDvAppend,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 9;
    r.p[0] = rel;
    r.p[1] = d.cast_mut().cast();
    r.p[2] = append.cast_mut().cast();
    unsafe { du_op(1, &mut r, err) }
}

pub unsafe fn sift_r3_dv_phase_visit(which: c_int) {
    if (0..=3).contains(&which) {
        let mut r = SiftF2DuReq::default();
        r.i32s[0] = which;
        unsafe { du_fast(2, &mut r) };
    }
}

pub unsafe fn sift_r3_dv_count_image_walk() {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 0;
    unsafe { du_fast(3, &mut r) };
}

pub unsafe fn sift_r3_dv_conflict_out_try(
    rel: *mut c_void,
    xmax: u32,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 6;
    r.p[0] = rel;
    r.p[1] = snap;
    r.u32s[0] = xmax;
    unsafe { du_op(1, &mut r, err) }
}

pub unsafe fn sift_r3_dv_horizon_open_try(hz: *mut CDvHorizon, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 5;
    r.p[0] = hz.cast();
    unsafe { du_op(1, &mut r, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_dv_write_streams_try(
    rel: *mut c_void,
    part_id: u32,
    streams: *const CDvStream,
    descs: *mut *mut CPartDesc,
    n: c_int,
    guard: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = n;
    r.u32s[0] = part_id;
    r.p[0] = rel;
    r.p[1] = streams.cast_mut().cast();
    r.p[2] = descs.cast();
    r.p[3] = guard;
    unsafe { du_op(1, &mut r, err) }
}

/* ---- Pure-Rust DV consolidation orchestration (replaces f2_del_pg.c) ---- */

struct DvFold {
    part: CPartDesc,
    stream: CDvStream,
    stamp: CChainStamp,
}

struct DvVacReadGuard(*mut c_void);
impl Drop for DvVacReadGuard {
    fn drop(&mut self) {
        unsafe { sift_horizon_vacuum_read_end(self.0) };
    }
}

struct DvPartLockGuard {
    rel: *mut c_void,
    part_id: u64,
}
impl Drop for DvPartLockGuard {
    fn drop(&mut self) {
        unsafe { part_change_unlock(self.rel, self.part_id) };
    }
}

struct DvMemGuard(CMemTracker);
impl Drop for DvMemGuard {
    fn drop(&mut self) {
        unsafe { sift_mem_end(&mut self.0) };
    }
}

struct GenIdxGuard(*mut c_void);
impl Drop for GenIdxGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let mut r = SiftF2DuReq::default();
            r.i32s[0] = 3;
            r.p[0] = self.0;
            unsafe { du_fast(4, &mut r) };
        }
    }
}

struct DvUncommittedGuard {
    g: CSiftUncommittedGuard,
    committed: bool,
    armed: bool,
}
impl Drop for DvUncommittedGuard {
    fn drop(&mut self) {
        if self.armed {
            unsafe { sift_uncommitted_guard_finish(&mut self.g, self.committed) };
        }
    }
}

unsafe fn dv_tail_stamp(
    rel: *mut c_void,
    d: &CPartDesc,
    stamp: &mut CChainStamp,
) -> Result<bool, SiftError> {
    let sf = unsafe { *(d as *const CPartDesc).cast::<u8>().add(228).cast::<u16>() };
    if d.dv_blk == INVALID_BLOCK_NUMBER
        || (d.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0
        || (sf & (SIFT_PART_DESC_DV_TAIL_KNOWN | SIFT_PART_DESC_HAS_DELTA_TAIL))
            == SIFT_PART_DESC_DV_TAIL_KNOWN
    {
        return Ok(false);
    }
    let mut h = CDvHeaderData::default();
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 14;
    r.p[0] = rel;
    r.p[1] = (&raw mut h).cast();
    r.u32s[0] = d.dv_blk;
    r.u64s[0] = d.dv_gen;
    unsafe { du_op_res(1, &mut r)? };
    let lsn = r.u64s[1];
    let ver_ok = h.version == 1 || h.version == 2;
    let delta_tail = (h.flags & SIFT_DV_FLAG_DELTA_TAIL) != 0;
    if h.magic != SIFT_DV_MAGIC
        || !ver_ok
        || (delta_tail
            && (h.pad < size_of::<CDvHeaderData>() as u32
                || h.pad > h.stream_len
                || (h.pad & 3) != 0))
    {
        return Err(corrupt_err(format!(
            "Block {}: the deletion vector has the wrong magic or a tail outside its stream.",
            d.dv_blk
        )));
    }
    let tail = delta_tail
        && (h.stream_len - h.pad >= SIFT_DV_CONSOLIDATE_TAIL_BYTES
            || u64::from(h.stream_len) > payload_bytes(d.dv_nblocks) / 4 * 3);
    *stamp = CChainStamp {
        lsn,
        count: h.ndead_total,
        pages: h.stream_len,
        _pad: 0,
        max_xid: h.xid_max,
    };
    Ok(tail)
}

unsafe fn dv_fold_current(
    rel: *mut c_void,
    fold: &DvFold,
    now: *const CPartDesc,
) -> Result<bool, SiftError> {
    if now.is_null() {
        return Ok(false);
    }
    let n = unsafe { &*now };
    if n.header_blk != fold.part.header_blk
        || n.dv_gen != fold.part.dv_gen
        || n.dv_blk != fold.part.dv_blk
        || n.dv_nblocks != fold.part.dv_nblocks
    {
        return Ok(false);
    }
    let mut st = CChainStamp::default();
    host_try(|eb| unsafe { sift_r3_dv_stamp(rel, n.dv_blk, &mut st, eb) })?;
    Ok(st.lsn == fold.stamp.lsn && st.pages == fold.stamp.pages && st.count == fold.stamp.count)
}

unsafe fn dv_folds_flush(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    folds: &mut Vec<DvFold>,
) -> Result<c_int, SiftError> {
    if folds.is_empty() {
        return Ok(0);
    }
    let res = (|| -> Result<c_int, SiftError> {
        unsafe { part_change_lock_res(rel, part_id)? };
        let _lock = DvPartLockGuard { rel, part_id };
        let (found, _ver, entry) = unsafe { mf_find_entry_inner(rel, part_id, key_lo)? };
        if !found {
            return Ok(0);
        }
        let Some(parts) = read_parts_vec(rel, &entry, None, None, None, None)? else {
            return Ok(0);
        };
        let mut r = SiftF2DuReq::default();
        r.i32s[0] = 10;
        r.p[1] = parts.as_ptr().cast_mut().cast();
        r.i32s[1] = parts.len() as i32;
        unsafe { du_op_res(1, &mut r)? };
        let gen_idx = GenIdxGuard(r.p[0]);
        let mut updated: Vec<CPartDesc> = Vec::with_capacity(folds.len());
        let mut streams: Vec<CDvStream> = Vec::with_capacity(folds.len());
        let mut release: *mut CExtent = ptr::null_mut();
        let mut nrel: c_int = 0;
        for f in folds.iter() {
            let mut fr = SiftF2DuReq::default();
            fr.i32s[0] = 11;
            fr.p[0] = gen_idx.0;
            fr.u64s[0] = f.part.part_gen;
            unsafe { du_op_res(1, &mut fr)? };
            let now = fr.p[1].cast::<CPartDesc>();
            if !unsafe { dv_fold_current(rel, f, now)? } {
                continue;
            }
            let mut u = unsafe { *now };
            u.dv_blk = INVALID_BLOCK_NUMBER;
            host_try(|eb| unsafe {
                sift_r3_dv_extents_push(rel, now, &mut release, &mut nrel, eb)
            })?;
            updated.push(u);
            streams.push(f.stream);
        }
        let cnt = updated.len() as c_int;
        if cnt > 0 {
            let mut descs: Vec<*mut CPartDesc> =
                updated.iter_mut().map(|u| u as *mut CPartDesc).collect();
            let mut ug = DvUncommittedGuard {
                g: unsafe { core::mem::zeroed() },
                committed: false,
                armed: true,
            };
            unsafe { sift_uncommitted_guard_init(&mut ug.g, rel) };
            let mut committed_flag = false;
            host_try(|eb| unsafe {
                sift_r3_dv_write_streams_try(
                    rel,
                    part_id as u32,
                    streams.as_ptr(),
                    descs.as_mut_ptr(),
                    cnt,
                    (&raw mut ug.g).cast(),
                    eb,
                )
            })?;
            let mut edit = CSiftManifestEdit::default();
            edit.part_id = part_id;
            edit.key_lo = key_lo;
            edit.update_parts = updated.as_ptr().cast();
            edit.nupdate = cnt;
            edit.release = release.cast();
            edit.nrelease = nrel;
            edit.committed = &mut committed_flag;
            let commit_res = manifest_commit_inner(rel, &edit);
            ug.committed = unsafe { ptr::read_volatile(&committed_flag) };
            if commit_res.is_ok() {
                unsafe { sift_uncommitted_guard_disarm(&mut ug.g) };
                ug.armed = false;
            }
            if !release.is_null() {
                unsafe { sift_host_free(release.cast()) };
            }
            commit_res?;
        } else if !release.is_null() {
            unsafe { sift_host_free(release.cast()) };
        }
        Ok(cnt)
    })();
    for f in folds.drain(..) {
        if !f.stream.bytes.is_null() {
            unsafe { sift_host_free(f.stream.bytes.cast()) };
        }
    }
    res
}

unsafe fn dv_fold_prepare(
    rel: *mut c_void,
    part_id: u64,
    d: &CPartDesc,
    held: *mut c_void,
    scratch: *mut c_void,
    stamp: CChainStamp,
) -> Result<DvFold, SiftError> {
    let old = unsafe { sift_r3_mcxt_current() };
    unsafe { sift_r3_mcxt_switch(scratch) };
    let res = (|| -> Result<DvFold, SiftError> {
        let mut part: *mut c_void = ptr::null_mut();
        host_try(|eb| unsafe { sift_r3_part_open_desc(rel, d, part_id as u32, &mut part, eb) })?;
        let mut gr = SiftF2DuReq::default();
        gr.i32s[0] = 12;
        gr.p[0] = rel;
        gr.p[1] = part;
        unsafe { du_op_res(1, &mut gr)? };
        let dir = gr.p[1].cast::<CGranuleDesc>();
        let ngranules = part_ngranules(part);
        let grows =
            scope_alloc((ngranules.max(1) as usize) * size_of::<u16>(), false)?.cast::<u16>();
        for i in 0..ngranules as usize {
            unsafe { *grows.add(i) = (*dir.add(i)).nrows };
        }
        let mut w = unsafe { core::mem::zeroed::<CDvWalk>() };
        host_try(|eb| unsafe { sift_r3_dv_walk_begin(&mut w, rel, d, grows, eb) })?;
        let mut hz = unsafe { core::mem::zeroed::<CDvHorizon>() };
        host_try(|eb| unsafe { sift_r3_dv_horizon_open_try(&mut hz, eb) })?;
        let dv_gen = new_gen_inner(rel, 1)?;
        let mut builder: *mut CDvBuilder = sift_dvb_new(&hz.ops, ngranules, d.part_gen, dv_gen);
        let mut g = unsafe { core::mem::zeroed::<CDvGran>() };
        let walk_res: Result<(), SiftError> = (|| {
            loop {
                let mut has_next = false;
                host_try(|eb| unsafe { sift_r3_dv_walk_next(&mut w, &mut g, &mut has_next, eb) })?;
                if !has_next {
                    break;
                }
                let step = if w.patched {
                    host_try(|eb| unsafe { sift_r3_dvb_gran(builder, &g, eb) })
                } else {
                    host_try(|eb| unsafe { sift_r3_dvb_raw(builder, w.ent, w.bytes, eb) })
                };
                unsafe { sift_dv_gran_free(&mut g) };
                step?;
            }
            Ok(())
        })();
        unsafe { sift_dv_walk_end(&mut w) };
        if let Err(e) = walk_res {
            unsafe { drop(Box::from_raw(builder)) };
            return Err(e);
        }
        unsafe { sift_r3_mcxt_switch(held) };
        let mut len: u32 = 0;
        let mut bytes: *mut core::ffi::c_char = ptr::null_mut();
        let fin_res =
            host_try(|eb| unsafe { sift_r3_dvb_finish(builder, &mut len, &mut bytes, eb) });
        builder = ptr::null_mut();
        let _ = builder;
        fin_res?;
        Ok(DvFold {
            part: *d,
            stream: CDvStream {
                bytes,
                len,
                _pad: 0,
                dv_gen,
            },
            stamp,
        })
    })();
    unsafe { sift_r3_mcxt_switch(old) };
    res
}

pub unsafe fn sift_r3_dv_consolidate_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    out_total: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<c_int, SiftError> {
        let mut total: c_int = 0;
        let budget = sift_f2_step_budget();
        let batch_limit = if sift_maint_step_active() {
            budget / 4
        } else {
            u64::MAX
        };
        host_try(|eb| unsafe { sift_rs_r3_horizon_vac_acquire(rel, false, eb) })?;
        let _vac = DvVacReadGuard(rel);
        let (found, _ver, entry) = unsafe { mf_find_entry_inner(rel, part_id, key_lo)? };
        if !found {
            return Ok(0);
        }
        let Some(parts) = read_parts_vec(rel, &entry, None, None, None, None)? else {
            return Ok(0);
        };
        let mut mem_t = unsafe { core::mem::zeroed::<CMemTracker>() };
        host_try(|eb| unsafe {
            sift_rs_r3_mem_init(
                &mut mem_t,
                c"f2_dv_consolidate".as_ptr(),
                sift_r3_mcxt_current(),
                true,
                SIFT_BUDGET_MAINT_MEM,
                1,
                1,
                eb,
            )
        })?;
        let mut mem = DvMemGuard(mem_t);
        let scratch =
            unsafe { alloc_small_cx(mem.0.root_cx, c"sift deletion vector fold".as_ptr())? };
        let mut folds: Vec<DvFold> = Vec::new();
        let mut bytes: u64 = 0;
        for p in &parts {
            if sift_maint_step_spent(budget) {
                break;
            }
            let d = unsafe { &*(p as *const _ as *const CPartDesc) };
            let mut stamp = CChainStamp::default();
            if !unsafe { dv_tail_stamp(rel, d, &mut stamp)? } {
                continue;
            }
            let next = unsafe { dv_fold_prepare(rel, part_id, d, mem.0.root_cx, scratch, stamp)? };
            let size = 2 * (2 + payload_pages(u64::from(next.stream.len))) * (BLCKSZ as u64);
            unsafe { reset_mcxt(scratch) };
            if !folds.is_empty()
                && (bytes + size > batch_limit
                    || unsafe { sift_mem_pressure(&mut mem.0, true) } != 0)
            {
                if !unsafe { maint_step_can_write_est(budget, bytes, folds.len() == 1) } {
                    if !next.stream.bytes.is_null() {
                        unsafe { sift_host_free(next.stream.bytes.cast()) };
                    }
                    break;
                }
                total += unsafe { dv_folds_flush(rel, part_id, key_lo, &mut folds)? };
                bytes = 0;
                sift_f2_pace_pay();
            }
            folds.push(next);
            bytes += size;
        }
        if !folds.is_empty() && unsafe { maint_step_can_write_est(budget, bytes, folds.len() == 1) }
        {
            total += unsafe { dv_folds_flush(rel, part_id, key_lo, &mut folds)? };
        } else {
            for f in folds.drain(..) {
                if !f.stream.bytes.is_null() {
                    unsafe { sift_host_free(f.stream.bytes.cast()) };
                }
            }
        }
        Ok(total)
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(t) = v {
        unsafe { *out_total = t };
    }
    st
}
