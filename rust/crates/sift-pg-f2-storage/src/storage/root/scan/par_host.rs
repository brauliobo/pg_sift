//! Rust-owned parallel scan streaming, plan building, and morsel orchestration

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry};
use sift_host::SiftError;

use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::mf_io::{CSiftSourceCursor, CSiftSourcePage, CSiftStructRead, free_opt};
use crate::f2::manifest::mf_rt_aux::{sift_source_begin, sift_source_close, source_next_inner};
use crate::f2::manifest::mf_rt_read::{
    open_walk_from_read, struct_read_end_inner, struct_read_push_inner, walk_entries_inner,
};
use crate::f2::manifest::mf_rt_tail::part_tail_read_captured_inner;
use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::common::{pg_alloc_cur, pg_mcxt_delete, pg_mcxt_reset};
use crate::f2::storage::cube::scope::sift_scope_router_wants;
use crate::f2::storage::l0::ops::hot::sift_r3_l0_slab_units;
use crate::f2::storage::l0::ops::stage::stage_exports::{
    sift_r3_stage_dead, sift_r3_stage_flush, sift_r3_stage_stream_dead,
};
use crate::f2::storage::l0::ops::stage_exports::sift_stage_has_pending;
use crate::f2::storage::part::prune::time_bounds::{
    sift_f2_entry_meets_time, sift_f2_part_meets_time,
};
use crate::f2::storage::part::pull_prune::sift_f2_time_window_clean_flags;
use crate::f2::storage::part::vis::sift_vis_part_inserts_settled;

use crate::f2::storage::root::tail::prims::{
    sift_f2s3_chk_mcxt_switch, sift_f2s3_tail_mcxt_bytes, sift_f2s3_tail_mcxt_current,
};
use crate::f2::storage::source_root::sift_f2rs_par_part_flags;
use crate::guard::{host_try, run_ffi};
use crate::host::sift_f2_entry_meets_keys;

use crate::abi::consts::SIFT_CDLA_INDEXED_DIR;
use crate::f2::consts::SIFT_PAR_PART_L0_SLAB;
use crate::f2::storage::abi::consts::{SIFT_PAR_VIEW_MAGIC, SIFT_PARTENTRY_HAS_COL_DELTA};

pub use sift_pg_agg_exec::abi::par::CSiftParPartHdr;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParPartRef {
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

pub use sift_pg_agg_exec::abi::par::CSiftParPlan;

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

        unsafe {
            host_try(|eb| {
                f2e_stream_emit(
                    s.emit.cast_mut(),
                    s.arg,
                    ptr::from_ref(page).cast_mut().cast(),
                    eb,
                )
            })
        }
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
                _pad0: 0,
                staged_dead: ptr::null_mut(),
                nstaged: 0,
                _pad1: 0,
                cdview: ptr::null_mut(),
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

type StagedChunks = Vec<(*mut u64, c_int)>;

unsafe extern "C" fn par_staged_collect_cb(arg: *mut c_void, ids: *mut u64, n: c_int) {
    let chunks = unsafe { &mut *arg.cast::<StagedChunks>() };
    chunks.push((ids, n));
}

#[allow(clippy::too_many_arguments)]
unsafe fn stream_parts_inner<FM, FV>(
    rel: *mut HostRel,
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
    let mut scx = ptr::null_mut();
    let mut part_out = ptr::null_mut();
    let mut recovery_out = false;
    unsafe {
        host_try(|eb| f2e_stream_begin(caller, &mut scx, &mut part_out, &mut recovery_out, eb))
    }?;

    let part_cx = part_out;
    let in_rec = recovery_out;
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
    let mut chunks = StagedChunks::new();
    host_try(|eb| unsafe {
        sift_r3_stage_stream_dead(
            rel,
            snap,
            par_staged_collect_cb,
            (&raw mut chunks).cast(),
            eb,
        )
    })?;
    for (ids, n) in chunks {
        let page = CSiftParPlan {
            refs: ptr::null_mut(),
            ref_bytes: size_of::<CSiftParPartRef>(),
            nrefs: 0,
            _pad0: 0,
            staged_dead: ids,
            nstaged: n.max(0) as u32,
            _pad1: 0,
            cdview: ptr::null_mut(),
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

        unsafe { f2e_stream_note((&raw const tv).cast_mut().cast(), has_match) };

        stream.cd_view_off = 0;
        if tv.has_col_delta && (tv.col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
            let mut data_out = ptr::null_mut();
            let mut clen = 0;
            unsafe {
                host_try(|eb| {
                    f2e_stream_delta(
                        rel,
                        (&raw const tv).cast_mut().cast(),
                        e.part_id as u32,
                        ver,
                        &mut data_out,
                        &mut clen,
                        eb,
                    )
                })
            }?;

            let cdata = data_out;
            if clen > 0 && !cdata.is_null() {
                stream.cd_view_off = stream.cdview_len;
                stream.cdview_len = stream.cdview_len.wrapping_add(clen);
                let page = CSiftParPlan {
                    refs: ptr::null_mut(),
                    ref_bytes: size_of::<CSiftParPartRef>(),
                    nrefs: 0,
                    _pad0: 0,
                    staged_dead: ptr::null_mut(),
                    nstaged: 0,
                    _pad1: 0,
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
    rel: *mut HostRel,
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
                    let mut matched_out = false;
                    host_try(|eb| {
                        f2e_stream_match(
                            match_fn.cast_mut(),
                            ptr::from_ref(e).cast_mut().cast(),
                            state,
                            &mut matched_out,
                            eb,
                        )
                    })?;
                    Ok(matched_out)
                },
                |stream, e, tv, ver, d| {
                    host_try(|eb| {
                        f2e_stream_visit(
                            visit.cast_mut(),
                            state,
                            ptr::from_mut(stream).cast(),
                            ptr::from_ref(e).cast_mut().cast(),
                            ptr::from_ref(tv).cast_mut().cast(),
                            ver,
                            d.map_or(ptr::null_mut(), |x| ptr::from_ref(x).cast_mut().cast()),
                            eb,
                        )
                    })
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
                _pad0: 0,
                staged_dead: ptr::null_mut(),
                nstaged: 0,
                _pad1: 0,
                cdview: ptr::null_mut(),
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
        rel: *mut HostRel,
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
                let mut offset_out = 0;
                unsafe {
                    host_try(|eb| {
                        f2e_parallel_append(
                            self.shared_si,
                            ptr::from_ref(tv).cast_mut().cast(),
                            &mut offset_out,
                            eb,
                        )
                    })
                }?;
                self.last_cd_off = offset_out;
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
            unsafe {
                sift_r3_l0_slab_units(
                    rel,
                    e.part_id,
                    r.l0_head,
                    push_head,
                    (&raw mut heads).cast(),
                )
            }?;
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
        let mut count_out = 0;
        let mut items_out = ptr::null_mut();
        unsafe {
            host_try(|eb| {
                f2e_parallel_spans(
                    rel,
                    self.scan_s,
                    self.f.cast_mut(),
                    ptr::from_ref(desc).cast_mut().cast(),
                    e.part_id as u32,
                    &mut count_out,
                    &mut items_out,
                    eb,
                )
            })
        }?;
        let nspans = count_out.max(0) as usize;
        let items: *const [u32; 2] = items_out.cast();
        let res = (|| {
            for &sp in unsafe { sift_pg_base::guard::opt_slice(items, nspans) } {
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

use crate::f2::storage::build::scan::types::CF2Unit;

unsafe extern "C" fn collect_unit_cb(
    _s: *mut c_void,
    _rel: *mut c_void,
    u: *const CF2Unit,
    arg: *mut c_void,
) {
    unsafe {
        let ur = &*u;
        (*arg.cast::<Vec<CollectedUnit>>()).push(CollectedUnit {
            e: *ur.e.cast(),
            d: if ur.d.is_null() {
                None
            } else {
                Some(*ur.d.cast())
            },
            tv: *ur.tv,
            ver: ur.manifest_ver,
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
                _pad0: 0,
                staged_dead: ptr::null_mut(),
                nstaged: 0,
                _pad1: 0,
                cdview: ptr::null_mut(),
                cdview_bytes: 0,
            };
            let mut prepared = PreparedScan::default();
            host_try(|eb| f2e_parallel_prepare(scan, &mut prepared, eb))?;
            let PreparedScan {
                irel,
                snap,
                scan_s,
                f,
                router,
                possible,
                union_keys,
                npreds,
                heard_xmin,
                recovery,
                ..
            } = prepared;
            if !possible {
                return Ok(());
            }

            if !recovery && sift_stage_has_pending(irel.cast()) {
                host_try(|eb| sift_r3_stage_flush(irel.cast(), eb))?;
            }
            let mut ns: c_int = 0;
            let mut staged: *mut u64 = ptr::null_mut();
            sift_r3_stage_dead(irel.cast(), snap, &mut ns, &mut staged)?;
            let mut units: Vec<CollectedUnit> = Vec::new();
            let mut shared_si = ptr::null_mut();
            let wr = host_try(|eb| {
                f2e_parallel_units(
                    irel.cast(),
                    scan_s,
                    snap,
                    staged,
                    ns,
                    collect_unit_cb,
                    (&raw mut units).cast(),
                    SIFT_PAR_VIEW_MAGIC,
                    &mut shared_si,
                    eb,
                )
            });
            if !staged.is_null() {
                pg_free(staged.cast());
            }
            wr?;

            let mut acc = ParPlanAcc {
                refs: Vec::with_capacity(units.len().max(16)),
                stream: ptr::null_mut(),
                shared_si,
                last_cd_part_id: 0,
                last_cd_off: 0,
                heard_xmin,
                f,
                scan_s,
                npreds,
                union_keys,
                router,
            };
            for u in &units {
                acc.plan_unit(irel.cast(), &u.e, &u.tv, u.ver, u.d.as_ref())?;
            }
            let mut data_out = ptr::null_mut();
            let mut words = 0;
            host_try(|eb| f2e_parallel_finish(shared_si, &mut data_out, &mut words, eb))?;
            out.staged_dead = data_out.cast();
            out.nstaged = words;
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
            let mut prepared = PreparedScan::default();
            host_try(|eb| f2e_parallel_prepare(scan, &mut prepared, eb))?;
            let PreparedScan {
                irel,
                snap,
                scan_s,
                f,
                router,
                possible,
                union_keys,
                npreds,
                heard_xmin,
                keys,
                time,
                survey,
                ..
            } = prepared;
            if !possible {
                *peak_out = 0;
                return Ok(());
            }

            let mut acc = ParPlanAcc {
                refs: Vec::new(),
                stream: ptr::null_mut(),
                shared_si: ptr::null_mut(),
                last_cd_part_id: 0,
                last_cd_off: 0,
                heard_xmin,
                f,
                scan_s,
                npreds,
                union_keys,
                router,
            };
            let min_bytes = super::par::sift_f2_plan_window();
            let peak = stream_parts_inner(
                irel.cast(),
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
                    let mut wanted = false;
                    host_try(|eb| {
                        f2e_parallel_wanted(
                            irel.cast(),
                            scan_s,
                            ptr::from_ref(e).cast_mut().cast(),
                            ptr::from_ref(tv).cast_mut().cast(),
                            d.map_or(ptr::null_mut(), |desc| {
                                ptr::from_ref(desc).cast_mut().cast()
                            }),
                            &mut wanted,
                            eb,
                        )
                    })?;
                    if !wanted {
                        return Ok(());
                    }
                    acc.stream = ptr::from_mut(stream);
                    acc.plan_unit(irel.cast(), e, tv, ver, d)
                },
            )?;
            *peak_out = peak;
            Ok(())
        })
    }
}

use super::parallel_ffi::*;
