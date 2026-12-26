//! Rust-owned parallel scan streaming, plan building, and morsel orchestration
//! (replaces `par_*`, `MorselCx`, and `op 90..98` in `f2_root_pg_ext.c`).

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry};
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::scope::sift_scope_router_wants;
use crate::f2_fsm_manifest_ffi::CSiftPartTailView;
use crate::f2_fsm_manifest_ffi::mf_io::{
    CSiftSourceCursor, CSiftSourcePage, CSiftStructRead, free_opt,
};
use crate::f2_fsm_manifest_ffi::mf_rt_aux::{
    sift_source_begin, sift_source_close, source_next_inner,
};
use crate::f2_fsm_manifest_ffi::mf_rt_read::{
    open_walk_from_read, struct_read_end_inner, struct_read_push_inner, walk_entries_inner,
};
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_captured_inner;
use crate::f2d_storage_ffi::abi::pg_free;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    sift_f2s3_chk_mcxt_switch, sift_f2s3_tail_mcxt_bytes, sift_f2s3_tail_mcxt_current,
};
use crate::f2d_storage_ffi::part_vis_ffi::sift_vis_part_inserts_settled;
use crate::f2d_storage_ffi::prune_ffi::ext::{sift_f2_entry_meets_time, sift_f2_part_meets_time};
use crate::f2d_storage_ffi::pull_prune_ffi::sift_f2_time_window_clean_flags;
use crate::f2e_f2agg_ffi::f2_root_ffi::sift_f2rs_par_part_flags;
use crate::f2e_f2agg_ffi::scan_zones::batch::sift_f2_entry_meets_keys;
use crate::guard::{host_try, run_ffi};
use crate::r3_f2_gp_ffi::l0_ffi::hot::sift_r3_l0_slab_units;
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::{
    sift_r3_stage_dead, sift_r3_stage_flush, sift_r3_stage_stream_dead,
};
use crate::r3_f2_gp_ffi::l0_ffi::stage_exports::sift_stage_has_pending;
use crate::r3_f2_pc_ffi::{pg_alloc_cur, pg_mcxt_delete, pg_mcxt_reset};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_CDLA_INDEXED_DIR;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PAR_PART_L0_SLAB;
use crate::f2::storage::abi::consts::SIFT_PAR_VIEW_MAGIC;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct CSiftParPartHdr {
    pub ngranules: u32,
    pub flags: u16,
    pub child_idx: u16,
    pub est_work: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CSiftParPartRef {
    pub hdr: CSiftParPartHdr,
    pub desc: SiftPartDesc,
    pub part_id: u64,
    pub manifest_gen: u64,
    pub manifest_ver: u64,
    pub col_delta: SiftColDeltaAnchor,
    pub l0_slab_blk: u32,
    pub pend_del_blk: u32,
    pub g_base: u32,
    pub entry_flags: u32,
    pub manifest_blk: u32,
    pub l0_head: u32,
    pub pd_head: u32,
    pub key_lo: [u8; 40],
    pub cd_view_off: u32,
}

const _: () = assert!(size_of::<CSiftParPartHdr>() == 16);
const _: () = assert!(size_of::<CSiftParPartRef>() == 456);

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftParPlan {
    pub refs: *mut c_void,
    pub ref_bytes: usize,
    pub nrefs: u32,
    pub staged_dead: *mut u64,
    pub nstaged: u32,
    pub cdview: *const c_void,
    pub cdview_bytes: u32,
}

#[repr(C)]
struct CPlanStream {
    emit: *const c_void,
    arg: *mut c_void,
    caller: *mut c_void,
    cx: *mut c_void,
    bytes: usize,
    peak: usize,
    cd_view_off: u32,
    cdview_len: u32,
}

const PAR_STREAM_FIXED: usize = size_of::<CPlanStream>()
    + size_of::<CSiftSourceCursor>()
    + size_of::<CSiftSourcePage>()
    + size_of::<CSiftParPartRef>()
    + 64
    + size_of::<SiftPartDesc>();

pub(super) unsafe fn par_stream_fixed_rs() -> usize {
    PAR_STREAM_FIXED
}

fn par_charge_rs(s: &mut CPlanStream, alloc: usize) -> Result<(), SiftError> {
    s.peak = s.peak.max(alloc + PAR_STREAM_FIXED);
    if s.peak > s.bytes {
        return Err(SiftError::limit(
            "parallel scan metadata exceeds its reserved window",
            "Increase work_mem or disable parallel aggregation.",
        ));
    }
    Ok(())
}

unsafe fn par_emit_rs(s: &mut CPlanStream, page: &CSiftParPlan) -> Result<(), SiftError> {
    let old = unsafe { sift_f2s3_chk_mcxt_switch(s.caller) };
    let res = (|| {
        let alloc = unsafe { sift_f2s3_tail_mcxt_bytes(s.cx, true) };
        par_charge_rs(s, alloc)?;
        let mut c = F2rCall::new();
        c.i[0] = 1;
        c.p[0] = s.emit.cast_mut();
        c.p[1] = s.arg;
        c.p[2] = ptr::from_ref(page).cast_mut().cast();
        host_try(|eb| unsafe { c.e(93, eb) })
    })();
    unsafe { sift_f2s3_chk_mcxt_switch(old) };
    res
}

pub(super) unsafe fn par_stream_ref_rs(
    #[allow(dead_code)] stream: *mut c_void,
    r: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let page = CSiftParPlan {
                refs: r.cast_mut(),
                ref_bytes: size_of::<CSiftParPartRef>(),
                nrefs: 1,
                staged_dead: ptr::null_mut(),
                nstaged: 0,
                cdview: ptr::null(),
                cdview_bytes: 0,
            };
            par_emit_rs(&mut *stream.cast::<CPlanStream>(), &page)
        })
    }
}

struct ParMcxtGuard {
    caller: *mut c_void,
    scx: *mut c_void,
}

impl Drop for ParMcxtGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.caller.is_null() {
                sift_f2s3_chk_mcxt_switch(self.caller);
            }
            if !self.scx.is_null() {
                pg_mcxt_delete(self.scx);
            }
        }
    }
}

struct ParStructGuard(CSiftStructRead);
impl Drop for ParStructGuard {
    fn drop(&mut self) {
        struct_read_end_inner(&self.0);
    }
}

struct WalkInlDrop(*mut SiftPartitionEntry);
impl Drop for WalkInlDrop {
    fn drop(&mut self) {
        unsafe { free_opt(self.0) };
    }
}

struct SourceCurGuard(CSiftSourceCursor);
impl Drop for SourceCurGuard {
    fn drop(&mut self) {
        unsafe { sift_source_close(&mut self.0) };
    }
}

struct StagedEmitCtx {
    #[allow(dead_code)]
    stream: *mut CPlanStream,
    chunks: Vec<(*mut u64, c_int)>,
}

unsafe extern "C" fn par_staged_collect_cb(arg: *mut c_void, ids: *mut u64, n: c_int) {
    let ctx = unsafe { &mut *arg.cast::<StagedEmitCtx>() };
    ctx.chunks.push((ids, n));
}

#[allow(clippy::too_many_arguments)]
unsafe fn stream_parts_inner<FM, FV>(
    rel: *mut c_void,
    snap: *mut c_void,
    bytes: usize,
    min_bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    has_match: bool,
    mut match_cb: FM,
    mut visit_cb: FV,
) -> Result<usize, SiftError>
where
    FM: FnMut(&SiftPartitionEntry) -> Result<bool, SiftError>,
    FV: FnMut(
        &mut CPlanStream,
        &SiftPartitionEntry,
        &CSiftPartTailView,
        u64,
        Option<&SiftPartDesc>,
    ) -> Result<(), SiftError>,
{
    if bytes < min_bytes {
        return Err(SiftError::limit(
            "parallel scan window cannot hold one manifest page and its cursor",
            "Increase work_mem or disable parallel aggregation.",
        ));
    }
    let caller = unsafe { sift_f2s3_tail_mcxt_current() };
    let mut mc = F2rCall::new();
    mc.i[0] = 0;
    mc.p[0] = rel;
    mc.p[1] = caller;
    host_try(|eb| unsafe { mc.e(93, eb) })?;
    let scx = mc.p[2];
    let part_cx = mc.p[3];
    let in_rec = mc.b[0];
    let _mg = ParMcxtGuard { caller, scx };
    unsafe { sift_f2s3_chk_mcxt_switch(scx) };

    let mut stream = CPlanStream {
        emit,
        arg,
        caller,
        cx: scx,
        bytes,
        peak: 0,
        cd_view_off: 0,
        cdview_len: size_of::<u64>() as u32,
    };
    if !in_rec && unsafe { sift_stage_has_pending(rel) } {
        host_try(|eb| unsafe { sift_r3_stage_flush(rel, eb) })?;
    }
    let mut sctx = StagedEmitCtx {
        stream: &raw mut stream,
        chunks: Vec::new(),
    };
    host_try(|eb| unsafe {
        sift_r3_stage_stream_dead(rel, snap, par_staged_collect_cb, (&raw mut sctx).cast(), eb)
    })?;
    for (ids, n) in sctx.chunks {
        let page = CSiftParPlan {
            refs: ptr::null_mut(),
            ref_bytes: size_of::<CSiftParPartRef>(),
            nrefs: 0,
            staged_dead: ids,
            nstaged: n.max(0) as u32,
            cdview: ptr::null(),
            cdview_bytes: 0,
        };
        unsafe { par_emit_rs(&mut stream, &page)? };
    }

    let mut rd: CSiftStructRead = unsafe { zeroed() };
    struct_read_push_inner(rel, &mut rd, false)?;
    let sr = ParStructGuard(rd);
    let walk = open_walk_from_read(rel, &sr.0)?;
    let _wi = WalkInlDrop(walk.inl);
    let ver = walk.version;
    walk_entries_inner(&walk, |e| {
        if has_match && !match_cb(e)? {
            return Ok(false);
        }
        let mut tv = CSiftPartTailView::none(false);
        part_tail_read_captured_inner(rel, e, ver, &mut tv)?;
        let mut vc = F2rCall::new();
        vc.i[0] = 4;
        vc.b[0] = has_match;
        vc.p[0] = (&raw const tv).cast_mut().cast();
        unsafe { vc.e_void(93) };

        stream.cd_view_off = 0;
        if tv.has_col_delta && (tv.col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
            let mut dc = F2rCall::new();
            dc.i[0] = 3;
            dc.p[0] = rel;
            dc.p[1] = (&raw const tv).cast_mut().cast();
            dc.u[0] = e.part_id;
            dc.u[1] = ver;
            host_try(|eb| unsafe { dc.e(93, eb) })?;
            let clen = dc.u[2] as u32;
            let cdata = dc.p[2];
            if clen > 0 && !cdata.is_null() {
                stream.cd_view_off = stream.cdview_len;
                stream.cdview_len = stream.cdview_len.wrapping_add(clen);
                let page = CSiftParPlan {
                    refs: ptr::null_mut(),
                    ref_bytes: size_of::<CSiftParPartRef>(),
                    nrefs: 0,
                    staged_dead: ptr::null_mut(),
                    nstaged: 0,
                    cdview: cdata,
                    cdview_bytes: clen,
                };
                let er = unsafe { par_emit_rs(&mut stream, &page) };
                unsafe { pg_free(cdata) };
                er?;
            }
        }
        let mut cur = SourceCurGuard(unsafe { zeroed() });
        unsafe { sift_source_begin(&mut cur.0, e) };
        let mut spage: CSiftSourcePage = unsafe { zeroed() };
        while source_next_inner(rel, e, &mut cur.0, &mut spage)? {
            let pm = unsafe { sift_f2s3_tail_mcxt_bytes(part_cx, false) };
            par_charge_rs(&mut stream, cur.0.peak + pm)?;
            for i in 0..(spage.n as usize) {
                let prev = unsafe { sift_f2s3_chk_mcxt_switch(part_cx) };
                let r = visit_cb(&mut stream, e, &tv, ver, Some(&spage.parts[i]));
                unsafe {
                    sift_f2s3_chk_mcxt_switch(prev);
                    pg_mcxt_reset(part_cx);
                }
                r?;
            }
        }
        if tv.l0_head != INVALID_BLOCK_NUMBER {
            let prev = unsafe { sift_f2s3_chk_mcxt_switch(part_cx) };
            let r = visit_cb(&mut stream, e, &tv, ver, None);
            unsafe {
                sift_f2s3_chk_mcxt_switch(prev);
                pg_mcxt_reset(part_cx);
            }
            r?;
        }
        Ok(false)
    })?;
    drop(_wi);
    drop(sr);
    Ok(stream.peak)
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn par_stream_parts_rs(
    rel: *mut c_void,
    snap: *mut c_void,
    bytes: usize,
    min_bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    match_fn: *const c_void,
    visit: *const c_void,
    state: *mut c_void,
    peak_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let peak = stream_parts_inner(
                rel,
                snap,
                bytes,
                min_bytes,
                emit,
                arg,
                !match_fn.is_null(),
                |e| {
                    let mut c = F2rCall::new();
                    c.i[0] = 2;
                    c.b[0] = true;
                    c.p[0] = match_fn.cast_mut();
                    c.p[1] = ptr::from_ref(e).cast_mut().cast();
                    c.p[2] = state;
                    host_try(|eb| c.e(93, eb))?;
                    Ok(c.b[1])
                },
                |stream, e, tv, ver, d| {
                    let mut c = F2rCall::new();
                    c.i[0] = 2;
                    c.b[0] = false;
                    c.p[0] = visit.cast_mut();
                    c.p[1] = state;
                    c.p[2] = ptr::from_mut(stream).cast();
                    c.p[3] = ptr::from_ref(e).cast_mut().cast();
                    c.p[4] = ptr::from_ref(tv).cast_mut().cast();
                    c.p[5] = d.map_or(ptr::null_mut(), |x| ptr::from_ref(x).cast_mut().cast());
                    c.u[0] = ver;
                    host_try(|eb| c.e(93, eb))
                },
            )?;
            *peak_out = peak;
            Ok(())
        })
    }
}

fn par_est_work(d: &SiftPartDesc, ng: u32) -> u64 {
    let denom = u64::from(if d.ngranules > 0 {
        d.ngranules
    } else {
        ng.max(1)
    });
    let n = u64::from(ng);
    let rows = (d.nrows / denom) * n + (d.nrows % denom) * n / denom;
    let bytes = (d.nbytes / denom) * n + (d.nbytes % denom) * n / denom;
    n.max(rows + bytes / 64)
}

fn par_ref_from_entry(
    e: &SiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    ver: u64,
) -> CSiftParPartRef {
    let mut r: CSiftParPartRef = unsafe { zeroed() };
    r.part_id = e.part_id;
    r.key_lo = e.key_lo;
    r.l0_slab_blk = e.l0_slab_blk;
    r.pend_del_blk = e.pend_del_blk;
    r.entry_flags = if let Some(t) = tv {
        (e.flags & !SIFT_PARTENTRY_HAS_COL_DELTA)
            | if t.has_col_delta {
                SIFT_PARTENTRY_HAS_COL_DELTA
            } else {
                0
            }
    } else {
        e.flags
    };
    r.manifest_gen = e.manifest_gen;
    r.manifest_ver = ver;
    r.manifest_blk = e.manifest_blk;
    r.l0_head = tv.map_or(e.l0_slab_blk, |t| t.l0_head);
    r.pd_head = tv.map_or(e.pend_del_blk, |t| t.pd_head);
    r.col_delta = tv.map_or(SiftColDeltaAnchor::default(), |t| t.col_delta);
    r
}

struct ParPlanAcc {
    refs: Vec<CSiftParPartRef>,
    stream: *mut CPlanStream,
    shared_si: *mut c_void,
    last_cd_part_id: u64,
    last_cd_off: u32,
    heard_xmin: u64,
    f: *const c_void,
    scan_s: *mut c_void,
    npreds: i32,
    union_keys: bool,
    router: *const c_void,
}

impl ParPlanAcc {
    unsafe fn add(&mut self, r: &CSiftParPartRef) -> Result<(), SiftError> {
        if !self.stream.is_null() {
            let page = CSiftParPlan {
                refs: ptr::from_ref(r).cast_mut().cast(),
                ref_bytes: size_of::<CSiftParPartRef>(),
                nrefs: 1,
                staged_dead: ptr::null_mut(),
                nstaged: 0,
                cdview: ptr::null(),
                cdview_bytes: 0,
            };
            return unsafe { par_emit_rs(&mut *self.stream, &page) };
        }
        self.refs.push(*r);
        Ok(())
    }

    unsafe fn add_span(
        &mut self,
        r: &mut CSiftParPartRef,
        mut first: u32,
        end: u32,
    ) -> Result<(), SiftError> {
        while first < end {
            if !self.router.is_null()
                && !unsafe { sift_scope_router_wants(self.router.cast(), r.desc.part_gen, first) }
            {
                first += 1;
                continue;
            }
            let mut next = end;
            if !self.router.is_null() {
                next = first + 1;
                while next < end
                    && unsafe { sift_scope_router_wants(self.router.cast(), r.desc.part_gen, next) }
                {
                    next += 1;
                }
            }
            r.g_base = first;
            r.hdr.ngranules = next - first;
            r.hdr.est_work = par_est_work(&r.desc, r.hdr.ngranules);
            unsafe { self.add(r)? };
            first = next;
        }
        Ok(())
    }

    unsafe fn plan_unit(
        &mut self,
        rel: *mut c_void,
        e: &SiftPartitionEntry,
        tv: &CSiftPartTailView,
        ver: u64,
        d: Option<&SiftPartDesc>,
    ) -> Result<(), SiftError> {
        let mut r = par_ref_from_entry(e, Some(tv), ver);
        if !self.stream.is_null() && unsafe { (*self.stream).cd_view_off } != 0 {
            r.cd_view_off = unsafe { (*self.stream).cd_view_off };
        } else if !self.shared_si.is_null() && tv.ncd_entries > 0 {
            if self.last_cd_off == 0 || self.last_cd_part_id != e.part_id {
                self.last_cd_part_id = e.part_id;
                let mut ac = F2rCall::new();
                ac.i[0] = 4;
                ac.p[0] = self.shared_si;
                ac.p[1] = ptr::from_ref(tv).cast_mut().cast();
                host_try(|eb| unsafe { ac.e(94, eb) })?;
                self.last_cd_off = ac.u[0] as u32;
            }
            r.cd_view_off = self.last_cd_off;
        }
        let Some(desc) = d else {
            r.hdr.ngranules = 1;
            r.hdr.flags = SIFT_PAR_PART_L0_SLAB;
            let mut heads: Vec<u32> = Vec::new();
            unsafe extern "C" fn push_head(ctx: *mut c_void, h: u32) {
                unsafe { (*ctx.cast::<Vec<u32>>()).push(h) };
            }
            host_try(|eb| unsafe {
                sift_r3_l0_slab_units(
                    rel,
                    e.part_id,
                    r.l0_head,
                    push_head,
                    (&raw mut heads).cast(),
                    eb,
                )
            })?;
            for h in heads {
                r.l0_head = h;
                unsafe { self.add(&r)? };
            }
            return Ok(());
        };
        r.desc = *desc;
        let settled =
            unsafe { sift_vis_part_inserts_settled(ptr::from_ref(desc).cast(), self.heard_xmin) };
        r.hdr.flags |= sift_f2rs_par_part_flags(
            settled,
            desc.dv_blk != INVALID_BLOCK_NUMBER,
            tv.pd_head != INVALID_BLOCK_NUMBER,
            tv.has_col_delta,
        ) as u16;
        if desc.ngranules != 0 && self.npreds == 0 && !self.union_keys {
            return unsafe { self.add_span(&mut r, 0, desc.ngranules) };
        }
        let mut sc = F2rCall::new();
        sc.i[0] = 1;
        sc.p[0] = rel;
        sc.p[1] = self.scan_s;
        sc.p[2] = self.f.cast_mut();
        sc.p[3] = ptr::from_ref(desc).cast_mut().cast();
        sc.u[0] = e.part_id;
        host_try(|eb| unsafe { sc.e(94, eb) })?;
        let nspans = sc.i[1].max(0) as usize;
        let items: *const [u32; 2] = sc.p[4].cast();
        let res = (|| {
            for i in 0..nspans {
                let sp = unsafe { *items.add(i) };
                unsafe { self.add_span(&mut r, sp[0], sp[1])? };
            }
            Ok(())
        })();
        if !items.is_null() {
            unsafe { pg_free(items.cast_mut().cast()) };
        }
        res
    }
}

struct CollectedUnit {
    e: SiftPartitionEntry,
    d: Option<SiftPartDesc>,
    tv: CSiftPartTailView,
    ver: u64,
}

#[repr(C)]
struct CF2Unit {
    e: *const SiftPartitionEntry,
    d: *const SiftPartDesc,
    _px: *const c_void,
    tv: *const CSiftPartTailView,
    ver: u64,
}

unsafe extern "C" fn collect_unit_cb(
    _s: *mut c_void,
    _rel: *mut c_void,
    u: *const CF2Unit,
    arg: *mut c_void,
) {
    unsafe {
        let ur = &*u;
        (*arg.cast::<Vec<CollectedUnit>>()).push(CollectedUnit {
            e: *ur.e,
            d: if ur.d.is_null() { None } else { Some(*ur.d) },
            tv: *ur.tv,
            ver: ur.ver,
        });
    }
}

pub(super) unsafe fn par_plan_build_rs(
    scan: *mut c_void,
    out_raw: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let out = &mut *out_raw.cast::<CSiftParPlan>();
            *out = CSiftParPlan {
                refs: pg_alloc_cur(16 * size_of::<CSiftParPartRef>(), false)?.cast(),
                ref_bytes: size_of::<CSiftParPartRef>(),
                nrefs: 0,
                staged_dead: ptr::null_mut(),
                nstaged: 0,
                cdview: ptr::null(),
                cdview_bytes: 0,
            };
            let mut pc = F2rCall::new();
            pc.i[0] = 0;
            pc.p[0] = scan;
            host_try(|eb| pc.e(94, eb))?;
            if !pc.b[0] {
                return Ok(());
            }
            let irel = pc.p[1];
            let snap = pc.p[2];
            let scan_s = pc.p[3];
            let f = pc.p[4];
            let router = pc.p[5];
            let in_rec = pc.b[3];
            if !in_rec && sift_stage_has_pending(irel) {
                host_try(|eb| sift_r3_stage_flush(irel, eb))?;
            }
            let mut ns: c_int = 0;
            let mut staged: *mut u64 = ptr::null_mut();
            host_try(|eb| sift_r3_stage_dead(irel, snap, &mut ns, &mut staged, eb))?;
            let mut units: Vec<CollectedUnit> = Vec::new();
            let mut wc = F2rCall::new();
            wc.i[0] = 2;
            wc.p[0] = irel;
            wc.p[1] = scan_s;
            wc.p[2] = snap;
            wc.p[3] = staged.cast();
            wc.i[1] = i64::from(ns);
            wc.p[4] = collect_unit_cb as *mut c_void;
            wc.p[5] = (&raw mut units).cast();
            wc.u[0] = SIFT_PAR_VIEW_MAGIC;
            let wr = host_try(|eb| wc.e(94, eb));
            if !staged.is_null() {
                pg_free(staged.cast());
            }
            wr?;
            let shared_si = wc.p[6];
            let mut acc = ParPlanAcc {
                refs: Vec::with_capacity(units.len().max(16)),
                stream: ptr::null_mut(),
                shared_si,
                last_cd_part_id: 0,
                last_cd_off: 0,
                heard_xmin: pc.u[0],
                f,
                scan_s,
                npreds: pc.i[1] as i32,
                union_keys: pc.b[1],
                router,
            };
            for u in &units {
                acc.plan_unit(irel, &u.e, &u.tv, u.ver, u.d.as_ref())?;
            }
            let mut fc = F2rCall::new();
            fc.i[0] = 5;
            fc.p[0] = shared_si;
            host_try(|eb| fc.e(94, eb))?;
            out.staged_dead = fc.p[1].cast();
            out.nstaged = fc.u[0] as u32;
            if !acc.refs.is_empty() {
                let bytes = acc.refs.len() * size_of::<CSiftParPartRef>();
                let dst: *mut c_void = pg_alloc_cur(bytes, false)?.cast();
                ptr::copy_nonoverlapping(acc.refs.as_ptr().cast::<u8>(), dst.cast::<u8>(), bytes);
                pg_free(out.refs);
                out.refs = dst;
                out.nrefs = acc.refs.len() as u32;
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn par_plan_stream_rs(
    scan: *mut c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    peak_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let mut pc = F2rCall::new();
            pc.i[0] = 0;
            pc.p[0] = scan;
            host_try(|eb| pc.e(94, eb))?;
            if !pc.b[0] {
                *peak_out = 0;
                return Ok(());
            }
            let irel = pc.p[1];
            let snap = pc.p[2];
            let scan_s = pc.p[3];
            let f = pc.p[4];
            let router = pc.p[5];
            let keys = pc.p[6];
            let time = pc.p[7];
            let survey = pc.b[2];
            let mut acc = ParPlanAcc {
                refs: Vec::new(),
                stream: ptr::null_mut(),
                shared_si: ptr::null_mut(),
                last_cd_part_id: 0,
                last_cd_off: 0,
                heard_xmin: pc.u[0],
                f,
                scan_s,
                npreds: pc.i[1] as i32,
                union_keys: pc.b[1],
                router,
            };
            let min_bytes = super::par::sift_f2_plan_window();
            let peak = stream_parts_inner(
                irel,
                snap,
                bytes,
                min_bytes,
                emit,
                arg,
                true,
                |e| {
                    Ok(sift_f2_entry_meets_keys(
                        ptr::from_ref(e).cast(),
                        keys.cast(),
                    ))
                },
                |stream, e, tv, ver, d| {
                    if !sift_f2_entry_meets_keys(ptr::from_ref(e).cast(), keys.cast()) {
                        return Ok(());
                    }
                    let cd_fl = if tv.has_col_delta {
                        tv.col_delta.flags
                    } else {
                        0
                    };
                    let win = sift_f2_time_window_clean_flags(cd_fl, time.cast());
                    if let Some(desc) = d {
                        if !sift_f2_entry_meets_time(ptr::from_ref(e).cast(), &win)
                            || !sift_f2_part_meets_time(ptr::from_ref(desc).cast(), &win)
                        {
                            return Ok(());
                        }
                    } else if survey {
                        return Ok(());
                    }
                    let mut wc = F2rCall::new();
                    wc.i[0] = 3;
                    wc.p[0] = irel;
                    wc.p[1] = scan_s;
                    wc.p[2] = ptr::from_ref(e).cast_mut().cast();
                    wc.p[3] = ptr::from_ref(tv).cast_mut().cast();
                    if let Some(desc) = d {
                        wc.p[4] = ptr::from_ref(desc).cast_mut().cast();
                    }
                    host_try(|eb| wc.e(94, eb))?;
                    if !wc.b[0] {
                        return Ok(());
                    }
                    acc.stream = ptr::from_mut(stream);
                    acc.plan_unit(irel, e, tv, ver, d)
                },
            )?;
            *peak_out = peak;
            Ok(())
        })
    }
}
