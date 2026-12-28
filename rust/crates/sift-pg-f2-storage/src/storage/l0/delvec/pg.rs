use crate::c::sift_host_free;
use crate::f2::manifest::fsm::release_guard::{
    CSiftUncommittedGuard, sift_rs_uncommitted_guard_track_blocks,
    sift_rs_uncommitted_guard_track_extents, sift_uncommitted_guard_disarm,
    sift_uncommitted_guard_finish, sift_uncommitted_guard_init,
};
use crate::f2::manifest::fsm::rt::{alloc_inner, alloc_stream_into_inner};
use crate::f2::manifest::fsm::rt_release::alloc_meta_page_top_inner;
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::manifest::mf::rt_parts::{new_gen_inner, read_parts_vec};
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::build::du::{
    DeleteMetadata, WriteDeletes, alloc_small_cx, maint_step_can_write_est, mf_find_entry_inner,
    part_change_lock_res, part_change_unlock, res_to_status, reset_mcxt, unit_to_status,
};
use crate::f2::storage::common::{corrupt_err, scope_alloc};
use crate::f2::storage::compact::runner::vac::maint_api::{
    sift_f2_pace_pay, sift_f2_step_budget, sift_maint_step_active, sift_maint_step_spent,
};
use crate::f2::storage::granule::part::part_ngranules;
use crate::f2::storage::l0::delvec::dv_delta_exports::sift_r3_dv_stamp;
use crate::f2::storage::l0::delvec::dv_exports::{
    sift_dv_gran_free, sift_dv_walk_end, sift_r3_dv_extents_push, sift_r3_dv_walk_begin,
    sift_r3_dv_walk_next,
};
use crate::f2::storage::l0::delvec::write::{
    CDvBuilder, sift_dvb_new, sift_r3_dvb_finish, sift_r3_dvb_gran, sift_r3_dvb_raw,
};
use crate::f2::storage::l0::delvec::{
    CChainStamp, CDvAppend, CDvGran, CDvHeaderData, CDvHorizon, CDvOps, CDvQPage, CDvStream,
    CDvWalk, CDvWriteFn, SIFT_DV_FLAG_DELTA_TAIL, SIFT_DV_MAGIC, SIFT_PART_FLAG_DV_SETTLED,
};
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::store::store_open_impl;
use crate::host::{
    sift_horizon_vacuum_read_end, sift_mem_end, sift_mem_pressure, sift_rs_r3_horizon_vac_acquire,
    sift_rs_r3_mem_init,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::host_result;
const SIFT_DV_CONSOLIDATE_TAIL_BYTES: u32 = 1024;
use crate::abi::SIFT_BUDGET_MAINT_MEM;
use crate::f2::storage::abi::consts::{
    SIFT_FSM_MAX_EXTENT, SIFT_PART_DESC_DV_TAIL_KNOWN, SIFT_PART_DESC_HAS_DELTA_TAIL,
};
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
    out: &mut u64,
) -> Result<(), SiftError> {
    let mut r = sift_pg_base::req!(WriteDeletes; relation: ops.cast_mut().cast(), oid: xmax);
    unsafe { r.delete_result() }?;
    *out = r.value;
    Ok(())
}
pub unsafe fn sift_r3_dv_ops_committed(
    ops: *const CDvOps,
    xmax: u32,
    out: &mut bool,
) -> Result<(), SiftError> {
    let mut r =
        sift_pg_base::req!(WriteDeletes; kind: 1, relation: ops.cast_mut().cast(), oid: xmax);
    unsafe { r.delete_result() }?;
    *out = r.value != 0;
    Ok(())
}
pub unsafe fn sift_r3_dv_meta_upgrade_v2(rel: *mut HostRel) -> Result<(), SiftError> {
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 2, relation: rel.cast());
    unsafe { r.delete_result() }
}
pub unsafe fn sift_r3_dv_test_fail_replace(dv_blk: u32) -> bool {
    let mut r = sift_pg_base::req!(DeleteMetadata; kind: 2, oid: dv_blk);
    unsafe { r.inspect(3) };
    r.mode != 0
}
pub unsafe fn sift_r3_dv_fsm_alloc_meta(
    rel: *mut HostRel,
    out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(alloc_meta_page_top_inner(rel), err) };
    if let Some(blk) = v {
        *out = blk;
    }
    st
}
pub unsafe fn sift_r3_dv_fsm_alloc(
    rel: *mut HostRel,
    npages: u32,
    out: &mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(alloc_inner(rel, npages), err) };
    if let Some(ext) = v {
        *out = CExtent {
            start: ext.start,
            nblocks: ext.nblocks,
        };
    }
    st
}
pub unsafe fn sift_r3_dv_fsm_alloc_stream(
    rel: *mut HostRel,
    npages: u32,
    exts: *mut CExtent,
    cap: c_int,
    out_n: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut n: c_int = 0;
        let res = alloc_stream_into_inner(
            rel,
            u64::from(npages),
            SIFT_FSM_MAX_EXTENT as u32,
            exts,
            cap,
            &mut n,
        );
        let st = unit_to_status(res, err);
        if st == SiftStatus::Ok {
            *out_n = n;
        }
        st
    }
}
pub unsafe fn sift_r3_dv_guard_track_blocks(
    g: *mut c_void,
    blks: &u32,
    n: c_int,
) -> Result<(), SiftError> {
    unsafe { sift_rs_uncommitted_guard_track_blocks(g.cast(), blks, n) }
}
pub unsafe fn sift_r3_dv_guard_track_extents(
    g: *mut c_void,
    exts: *const CExtent,
    n: c_int,
) -> Result<(), SiftError> {
    unsafe { sift_rs_uncommitted_guard_track_extents(g.cast(), exts, n) }
}
pub unsafe fn sift_r3_dv_write_fn_try(
    write_fn: CDvWriteFn,
    rel: *mut HostRel,
    q: *const CDvQPage,
    nq: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 3, mode: nq, relation: rel.cast(), snapshot: (write_fn as *const ()).cast_mut().cast(), page: q.cast_mut().cast());
    unsafe { r.delete(err) }
}
pub unsafe fn sift_r3_dv_settle_aux_try(
    op: c_int,
    rel: *mut HostRel,
    blk: u32,
    xid: u64,
    out_ptr: *mut *mut sift_pg_table::types::CSiftF2Store,
    out_i32: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if op == 0 {
            let (v, st) = { res_to_status(store_open_impl(rel), err) };
            if let Some(p) = v {
                {
                    *out_ptr = p
                };
            }
            return st;
        }
        let mut r = WriteDeletes {
            kind: if op == 1 { 7 } else { 8 },
            relation: rel.cast(),
            oid: blk,
            value: xid,
            ..Default::default()
        };
        let st = { r.delete(err) };
        if st == SiftStatus::Ok && op == 2 && !out_i32.is_null() {
            {
                *out_i32 = r.mode
            };
        }
        st
    }
}
pub unsafe fn sift_r3_dv_write_delta_try(
    rel: *mut HostRel,
    d: *const CPartDesc,
    append: *const CDvAppend,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 9, relation: rel.cast(), snapshot: d.cast_mut().cast(), page: append.cast_mut().cast());
    unsafe { r.delete(err) }
}
pub unsafe fn sift_r3_dv_phase_visit(which: c_int) {
    if (0..=3).contains(&which) {
        let mut r = sift_pg_base::req!(DeleteMetadata; kind: which);
        unsafe { r.inspect(2) };
    }
}
pub unsafe fn sift_r3_dv_count_image_walk() {
    let mut r = DeleteMetadata::default();
    unsafe { r.inspect(3) };
}
pub unsafe fn sift_r3_dv_conflict_out_try(
    rel: *mut HostRel,
    xmax: u32,
    snap: *mut sift_abi::HostSnap,
) -> Result<(), SiftError> {
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 6, relation: rel.cast(), snapshot: snap.cast(), oid: xmax);
    unsafe { r.delete_result() }
}
/// Boxed: `ops.ctx` points at the horizon itself, whose address must outlive every use of `ops`.
pub fn dv_horizon_open() -> Result<Box<CDvHorizon>, SiftError> {
    let mut hz = Box::new(unsafe { core::mem::zeroed::<CDvHorizon>() });
    let mut r =
        sift_pg_base::req!(WriteDeletes; kind: 5, relation: core::ptr::from_mut(&mut *hz).cast());
    unsafe { r.delete_result()? };
    Ok(hz)
}
pub unsafe fn sift_r3_dv_write_streams_try(
    rel: *mut HostRel,
    part_id: u32,
    streams: *const CDvStream,
    descs: *mut *mut CPartDesc,
    n: c_int,
    guard: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 4, mode: n, oid: part_id, relation: rel.cast(), snapshot: streams.cast_mut().cast(), page: descs.cast(), records: guard.cast());
    unsafe { r.delete(err) }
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
        unsafe { sift_horizon_vacuum_read_end(self.0.cast()) };
    }
}
struct DvPartLockGuard {
    rel: *mut HostRel,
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
            let mut r = sift_pg_base::req!(DeleteMetadata; kind: 3, relation: self.0.cast());
            unsafe { r.inspect(4) };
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
    rel: *mut HostRel,
    d: &CPartDesc,
    stamp: &mut CChainStamp,
) -> Result<bool, SiftError> {
    let sf = unsafe { *(d as *const CPartDesc).byte_add(228).cast::<u16>() };
    if d.dv_blk == INVALID_BLOCK_NUMBER
        || (d.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0
        || (sf & (SIFT_PART_DESC_DV_TAIL_KNOWN | SIFT_PART_DESC_HAS_DELTA_TAIL))
            == SIFT_PART_DESC_DV_TAIL_KNOWN
    {
        return Ok(false);
    }
    let mut h = CDvHeaderData::default();
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 14, relation: rel.cast(), snapshot: (&raw mut h).cast(), oid: d.dv_blk, value: d.dv_gen);
    unsafe { r.delete_result()? };
    let lsn = r.size;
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
    rel: *mut HostRel,
    fold: &DvFold,
    now: *const CPartDesc,
) -> Result<bool, SiftError> {
    unsafe {
        if now.is_null() {
            return Ok(false);
        }
        let n = &*now;
        if n.header_blk != fold.part.header_blk
            || n.dv_gen != fold.part.dv_gen
            || n.dv_blk != fold.part.dv_blk
            || n.dv_nblocks != fold.part.dv_nblocks
        {
            return Ok(false);
        }
        let mut st = CChainStamp::default();
        (sift_r3_dv_stamp(rel, n.dv_blk, &mut st))?;
        Ok(
            st.lsn == fold.stamp.lsn
                && st.pages == fold.stamp.pages
                && st.count == fold.stamp.count,
        )
    }
}
unsafe fn dv_folds_flush(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    folds: &mut Vec<DvFold>,
) -> Result<c_int, SiftError> {
    unsafe {
        if folds.is_empty() {
            return Ok(0);
        }
        let res = (|| -> Result<c_int, SiftError> {
            {
                part_change_lock_res(rel, part_id)?
            };
            let _lock = DvPartLockGuard { rel, part_id };
            let (found, _ver, entry) = { mf_find_entry_inner(rel, part_id, key_lo)? };
            if !found {
                return Ok(0);
            }
            let Some(parts) = read_parts_vec(rel, &entry, None, None, None, None)? else {
                return Ok(0);
            };
            let mut r = sift_pg_base::req!(WriteDeletes; kind: 10);
            r.snapshot = parts.as_ptr().cast_mut().cast();
            r.mode = parts.len() as i32;
            {
                r.delete_result()?
            };
            let gen_idx = GenIdxGuard(r.relation.cast());
            let mut updated: Vec<CPartDesc> = Vec::with_capacity(folds.len());
            let mut streams: Vec<CDvStream> = Vec::with_capacity(folds.len());
            let mut release = ptr::null_mut();
            let mut nrel: c_int = 0;
            for f in folds.iter() {
                let mut fr = sift_pg_base::req!(WriteDeletes; kind: 11, relation: gen_idx.0.cast(), value: f.part.part_gen);
                {
                    fr.delete_result()?
                };
                let now = fr.snapshot.cast::<CPartDesc>();
                if !{ dv_fold_current(rel, f, now)? } {
                    continue;
                }
                let mut u = { *now };
                u.dv_blk = INVALID_BLOCK_NUMBER;
                { sift_r3_dv_extents_push(rel, now, &mut release, &mut nrel) }?;
                updated.push(u);
                streams.push(f.stream);
            }
            let cnt = updated.len() as c_int;
            if cnt > 0 {
                let mut descs: Vec<*mut CPartDesc> =
                    updated.iter_mut().map(|u| u as *mut CPartDesc).collect();
                let mut ug = DvUncommittedGuard {
                    g: { core::mem::zeroed() },
                    committed: false,
                    armed: true,
                };
                {
                    sift_uncommitted_guard_init(&mut ug.g, rel)
                };
                let mut committed_flag = false;
                {
                    host_result!(sift_r3_dv_write_streams_try(
                        rel,
                        part_id as u32,
                        streams.as_ptr(),
                        descs.as_mut_ptr(),
                        cnt,
                        (&raw mut ug.g).cast()
                    ))
                }?;
                let mut edit = CSiftManifestEdit::default();
                edit.part_id = part_id;
                edit.key_lo = key_lo;
                edit.update_parts = updated.as_ptr().cast();
                edit.nupdate = cnt;
                edit.release = release;
                edit.nrelease = nrel;
                edit.committed = &mut committed_flag;
                let commit_res = manifest_commit_inner(rel, &edit);
                ug.committed = ptr::read_volatile(&committed_flag);
                if commit_res.is_ok() {
                    {
                        sift_uncommitted_guard_disarm(&mut ug.g)
                    };
                    ug.armed = false;
                }
                if !release.is_null() {
                    {
                        sift_host_free(release)
                    };
                }
                commit_res?;
            } else if !release.is_null() {
                {
                    sift_host_free(release)
                };
            }
            Ok(cnt)
        })();
        for f in folds.drain(..) {
            if !f.stream.bytes.is_null() {
                {
                    sift_host_free(f.stream.bytes)
                };
            }
        }
        res
    }
}
unsafe fn dv_fold_prepare(
    rel: *mut HostRel,
    part_id: u64,
    d: &CPartDesc,
    held: *mut sift_abi::HostMemCtx,
    scratch: *mut sift_abi::HostMemCtx,
    stamp: CChainStamp,
) -> Result<DvFold, SiftError> {
    unsafe {
        let old = { sift_r3_mcxt_current() };
        {
            sift_r3_mcxt_switch(scratch)
        };
        let res = (|| -> Result<DvFold, SiftError> {
            let part = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                sift_r3_part_open_desc(rel, d, part_id as u32, output, eb)
            })?;
            let dir = { WriteDeletes::granule_directory(rel, part.cast()) }?;
            let ngranules = part_ngranules(part);
            let grows =
                scope_alloc((ngranules.max(1) as usize) * size_of::<u16>(), false)?.cast::<u16>();
            for i in 0..ngranules as usize {
                {
                    *grows.add(i) = (*dir.add(i)).nrows
                };
            }
            let mut w = core::mem::zeroed::<CDvWalk>();
            sift_r3_dv_walk_begin(&mut w, rel, d, grows)?;
            let hz = dv_horizon_open()?;
            let dv_gen = new_gen_inner(rel, 1)?;
            let mut builder: *mut CDvBuilder = sift_dvb_new(&hz.ops, ngranules, d.part_gen, dv_gen);
            let mut g = { core::mem::zeroed::<CDvGran>() };
            let walk_res: Result<(), SiftError> = (|| {
                loop {
                    let mut has_next = false;
                    { sift_r3_dv_walk_next(&mut w, &mut g, &mut has_next) }?;
                    if !has_next {
                        break;
                    }
                    let step = if w.patched {
                        sift_r3_dvb_gran(&mut *builder, &g)
                    } else {
                        sift_r3_dvb_raw(&mut *builder, &*w.ent, w.bytes)
                    };
                    {
                        sift_dv_gran_free(&mut g)
                    };
                    step?;
                }
                Ok(())
            })();
            {
                sift_dv_walk_end(&mut w)
            };
            if let Err(e) = walk_res {
                {
                    drop(Box::from_raw(builder))
                };
                return Err(e);
            }
            {
                sift_r3_mcxt_switch(held)
            };
            let mut len: u32 = 0;
            let mut bytes = ptr::null_mut();
            let fin_res = { sift_r3_dvb_finish(builder, &mut len, &mut bytes) };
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
        {
            sift_r3_mcxt_switch(old)
        };
        res
    }
}
pub unsafe fn sift_r3_dv_consolidate_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    out_total: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<c_int, SiftError> {
            let mut total: c_int = 0;
            let budget = sift_f2_step_budget();
            let batch_limit = if sift_maint_step_active() {
                budget / 4
            } else {
                u64::MAX
            };
            { host_result!(sift_rs_r3_horizon_vac_acquire(rel, false)) }?;
            let _vac = DvVacReadGuard(rel.cast());
            let (found, _ver, entry) = { mf_find_entry_inner(rel, part_id, key_lo)? };
            if !found {
                return Ok(0);
            }
            let Some(parts) = read_parts_vec(rel, &entry, None, None, None, None)? else {
                return Ok(0);
            };
            let mem_t = sift_pg_base::guard::host_out(
                { core::mem::zeroed::<CMemTracker>() },
                |output, eb| {
                    sift_rs_r3_mem_init(
                        output,
                        c"f2_dv_consolidate".as_ptr(),
                        sift_r3_mcxt_current(),
                        true,
                        SIFT_BUDGET_MAINT_MEM,
                        1,
                        1,
                        eb,
                    )
                },
            )?;
            let mut mem = DvMemGuard(mem_t);
            let scratch =
                { alloc_small_cx(mem.0.root_cx.cast(), c"sift deletion vector fold".as_ptr())? };
            let mut folds: Vec<DvFold> = Vec::new();
            let mut bytes: u64 = 0;
            for p in &parts {
                if sift_maint_step_spent(budget) {
                    break;
                }
                let d = { &*(p as *const _ as *const CPartDesc) };
                let mut stamp = CChainStamp::default();
                if !{ dv_tail_stamp(rel, d, &mut stamp)? } {
                    continue;
                }
                let next =
                    { dv_fold_prepare(rel, part_id, d, mem.0.root_cx, scratch.cast(), stamp)? };
                let size = 2 * (2 + payload_pages(u64::from(next.stream.len))) * (BLCKSZ as u64);
                {
                    reset_mcxt(scratch.cast())
                };
                if !folds.is_empty()
                    && (bytes + size > batch_limit || { sift_mem_pressure(&mut mem.0, true) } != 0)
                {
                    if !{ maint_step_can_write_est(budget, bytes, folds.len() == 1) } {
                        if !next.stream.bytes.is_null() {
                            {
                                sift_host_free(next.stream.bytes)
                            };
                        }
                        break;
                    }
                    total += dv_folds_flush(rel, part_id, key_lo, &mut folds)?;
                    bytes = 0;
                    sift_f2_pace_pay();
                }
                folds.push(next);
                bytes += size;
            }
            if !folds.is_empty() && { maint_step_can_write_est(budget, bytes, folds.len() == 1) } {
                total += dv_folds_flush(rel, part_id, key_lo, &mut folds)?;
            } else {
                for f in folds.drain(..) {
                    if !f.stream.bytes.is_null() {
                        {
                            sift_host_free(f.stream.bytes)
                        };
                    }
                }
            }
            Ok(total)
        })();
        let (v, st) = { res_to_status(res, err) };
        if let Some(t) = v {
            *out_total = t;
        }
        st
    }
}
