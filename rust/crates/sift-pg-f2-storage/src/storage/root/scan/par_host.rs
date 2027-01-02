use super::HostCallback;
use crate::abi::consts::SIFT_CDLA_INDEXED_DIR;
use crate::f2::consts::SIFT_PAR_PART_L0_SLAB;
use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::mf::io::{CSiftSourceCursor, CSiftSourcePage, free_opt};
use crate::f2::manifest::mf::rt_parts::{sift_source_begin, sift_source_close, source_next_inner};
use crate::f2::manifest::mf::rt_read::{StructReadGuard, open_walk_from_read, walk_entries_inner};
use crate::f2::manifest::mf::rt_tail::part_tail_read_captured_inner;
use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::consts::{SIFT_PAR_VIEW_MAGIC, SIFT_PARTENTRY_HAS_COL_DELTA};
use crate::f2::storage::common::{pg_alloc_cur, pg_mcxt_delete, pg_mcxt_reset};
use crate::f2::storage::cube::scope::sift_scope_router_wants;
use crate::f2::storage::l0::ops::shard_dir::walk::slab_heads;
use crate::f2::storage::l0::ops::stage::stage_exports::{
    sift_r3_stage_dead, sift_r3_stage_flush, sift_r3_stage_stream_dead,
};
use crate::f2::storage::l0::ops::stage_exports::sift_stage_has_pending;
use crate::f2::storage::part::prune::time_bounds::{sift_f2_entry_meets_time, sift_f2_part_meets_time};
use crate::f2::storage::part::pull_prune::sift_f2_time_window_clean_flags;
use crate::f2::storage::part::vis::sift_vis_part_inserts_settled;
use crate::f2::storage::root::tail::prims::{sift_f2s3_tail_mcxt_bytes, sift_f2s3_tail_mcxt_current};
use crate::f2::storage::source_root::sift_f2rs_par_part_flags;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, HostSnap};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry};
use sift_host::SiftError;
pub use sift_pg_base::abi::agg_types::CSiftParPartHdr;
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::zero::FromZeros;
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
sift_pg_base::from_zeros!(CSiftParPartRef);
const _: () = assert!(size_of::<CSiftParPartHdr>() == 16);
const _: () = assert!(size_of::<CSiftParPartRef>() == 456);
pub use sift_pg_base::abi::agg_types::CSiftParPlan;
#[repr(C)]
#[derive(Debug)]
pub struct CPlanStream {
    emit: *const c_void,
    arg: *mut c_void,
    caller: *mut sift_abi::HostMemCtx,
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
    peak: usize,
    pub cd_view_off: u32,
    cdview_len: u32,
}
const PAR_STREAM_FIXED: usize = size_of::<CPlanStream>()
    + size_of::<CSiftSourceCursor>()
    + size_of::<CSiftSourcePage>()
    + size_of::<CSiftParPartRef>()
    + 64
    + size_of::<SiftPartDesc>();
pub(super) fn par_stream_fixed_rs() -> usize {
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
fn par_emit_rs(s: &mut CPlanStream, page: &CSiftParPlan) -> Result<(), SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.caller);
        let res = (|| {
            let alloc = sift_f2s3_tail_mcxt_bytes(s.cx, true);
            par_charge_rs(s, alloc)?;
            let (emit, arg) = (s.emit, s.arg);
            crate::storage::compact::runner::pg_try::pg_try_void(move || {
                let f: unsafe extern "C" fn(*mut u8, *const CSiftParPlan) = *(&raw const emit).cast();
                f(arg.cast(), page);
            })
        })();
        drop(_mcxt);
        res
    }
}
pub(super) fn par_stream_ref_rs(stream: &mut CPlanStream, r: &CSiftParPartRef) -> Result<(), SiftError> {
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
    par_emit_rs(stream, &page)
}
struct ParMcxtGuard {
    mcxt: Option<sift_pg_base::pg::PgMcxtGuard>,
    scx: *mut sift_abi::HostMemCtx,
}
impl Drop for ParMcxtGuard {
    fn drop(&mut self) {
        self.mcxt.take();
        unsafe {
            if !self.scx.is_null() {
                pg_mcxt_delete(self.scx);
            }
        }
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
        sift_source_close(&mut self.0);
    }
}
fn stream_parts_inner<FM, FV>(
    rel: &HostRel,
    snap: Option<&HostSnap>,
    bytes: usize,
    min_bytes: usize,
    emit: HostCallback,
    mut match_cb: Option<FM>,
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
    unsafe {
        if bytes < min_bytes {
            return Err(SiftError::limit(
                "parallel scan window cannot hold one manifest page and its cursor",
                "Increase work_mem or disable parallel aggregation.",
            ));
        }
        let caller = sift_f2s3_tail_mcxt_current();
        let mut scx = ptr::null_mut();
        let mut part_out = ptr::null_mut();
        let mut recovery_out = false;
        sift_pg_base::host_result!(f2e_stream_begin(caller, &mut scx, &mut part_out, &mut recovery_out))?;
        let part_cx = part_out;
        let in_rec = recovery_out;
        let _mg = ParMcxtGuard { mcxt: Some(sift_pg_base::pg::PgMcxtGuard::switch(scx)), scx };
        let mut stream = CPlanStream {
            emit: emit.function,
            arg: emit.argument,
            caller,
            cx: scx,
            bytes,
            peak: 0,
            cd_view_off: 0,
            cdview_len: size_of::<u64>() as u32,
        };
        if !in_rec && sift_stage_has_pending(rel.as_ptr()) {
            sift_r3_stage_flush(rel)?;
        }
        sift_r3_stage_stream_dead(rel, snap, |ids| {
            let page = CSiftParPlan {
                refs: ptr::null_mut(),
                ref_bytes: size_of::<CSiftParPartRef>(),
                nrefs: 0,
                _pad0: 0,
                staged_dead: ids.as_mut_ptr(),
                nstaged: ids.len() as u32,
                _pad1: 0,
                cdview: ptr::null_mut(),
                cdview_bytes: 0,
            };
            par_emit_rs(&mut stream, &page)
        })?;
        let sr = StructReadGuard::begin(rel)?;
        let walk = open_walk_from_read(rel, sr.as_ref())?;
        let _wi = WalkInlDrop(walk.inl);
        let ver = walk.version;
        walk_entries_inner(&walk, |e| {
            if let Some(matches) = &mut match_cb
                && !matches(e)?
            {
                return Ok(false);
            }
            let mut tv = CSiftPartTailView::none(false);
            part_tail_read_captured_inner(rel, e, ver, &mut tv)?;
            f2e_stream_note((&raw const tv).cast_mut().cast(), match_cb.is_some());
            stream.cd_view_off = 0;
            if tv.has_col_delta && (tv.col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
                let mut data_out = ptr::null_mut();
                let mut clen = 0;
                host_result!(f2e_stream_delta(
                    rel.as_ptr(),
                    (&raw const tv).cast_mut().cast(),
                    e.part_id as u32,
                    ver,
                    &mut data_out,
                    &mut clen
                ))?;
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
                        cdview: cdata.cast(),
                        cdview_bytes: clen,
                    };
                    let er = par_emit_rs(&mut stream, &page);
                    pg_free(cdata);
                    er?;
                }
            }
            let mut cur = SourceCurGuard(FromZeros::new_zeroed());
            sift_source_begin(&mut cur.0, e);
            let mut spage: CSiftSourcePage = FromZeros::new_zeroed();
            while source_next_inner(rel, e, &mut cur.0, &mut spage)? {
                let pm = sift_f2s3_tail_mcxt_bytes(part_cx.cast(), false);
                par_charge_rs(&mut stream, cur.0.peak + pm)?;
                for i in 0..(spage.n as usize) {
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(part_cx.cast());
                    let r = visit_cb(&mut stream, e, &tv, ver, Some(&spage.parts[i]));
                    drop(_mcxt);
                    pg_mcxt_reset(part_cx.cast());
                    r?;
                }
            }
            if tv.l0_head != INVALID_BLOCK_NUMBER {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(part_cx.cast());
                let r = visit_cb(&mut stream, e, &tv, ver, None);
                drop(_mcxt);
                pg_mcxt_reset(part_cx.cast());
                r?;
            }
            Ok(false)
        })?;
        drop(_wi);
        drop(sr);
        Ok(stream.peak)
    }
}

pub(super) fn par_stream_parts_rs(
    rel: &HostRel,
    snap: Option<&HostSnap>,
    bytes: usize,
    min_bytes: usize,
    emit: HostCallback,
    visit: HostCallback,
) -> Result<usize, sift_host::SiftError> {
    unsafe {
        stream_parts_inner(
            rel,
            snap,
            bytes,
            min_bytes,
            emit,
            None::<fn(&SiftPartitionEntry) -> Result<bool, SiftError>>,
            |stream, e, tv, ver, d| {
                let (vf, va) = (visit.function, visit.argument);
                let d_ptr = d.map_or(ptr::null(), ptr::from_ref);
                crate::storage::compact::runner::pg_try::pg_try_void(move || {
                    let f: unsafe extern "C" fn(
                        *mut u8,
                        *mut CPlanStream,
                        *const SiftPartitionEntry,
                        *const CSiftPartTailView,
                        u64,
                        *const SiftPartDesc,
                    ) = *(&raw const vf).cast();
                    f(va.cast(), stream, e, tv, ver, d_ptr);
                })
            },
        )
    }
}
fn par_est_work(d: &SiftPartDesc, ng: u32) -> u64 {
    let denom = u64::from(if d.ngranules > 0 { d.ngranules } else { ng.max(1) });
    let n = u64::from(ng);
    let rows = (d.nrows / denom) * n + (d.nrows % denom) * n / denom;
    let bytes = (d.nbytes / denom) * n + (d.nbytes % denom) * n / denom;
    n.max(rows + bytes / 64)
}
fn par_ref_from_entry(e: &SiftPartitionEntry, tv: Option<&CSiftPartTailView>, ver: u64) -> CSiftParPartRef {
    let mut r: CSiftParPartRef = FromZeros::new_zeroed();
    r.part_id = e.part_id;
    r.key_lo = e.key_lo;
    r.l0_slab_blk = e.l0_slab_blk;
    r.pend_del_blk = e.pend_del_blk;
    r.entry_flags = if let Some(t) = tv {
        (e.flags & !SIFT_PARTENTRY_HAS_COL_DELTA) | if t.has_col_delta { SIFT_PARTENTRY_HAS_COL_DELTA } else { 0 }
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
impl PreparedScan {
    fn prepare(scan: &sift_abi::HostIndexScan) -> Result<Self, SiftError> {
        sift_pg_base::guard::host_out(Self::default(), |out, eb| unsafe {
            f2e_parallel_prepare(scan.as_ptr().cast(), out, eb)
        })
    }
    fn accumulator(&self, capacity: usize) -> ParPlanAcc {
        ParPlanAcc {
            refs: Vec::with_capacity(capacity),
            stream: ptr::null_mut(),
            shared_si: ptr::null_mut(),
            last_cd_part_id: 0,
            last_cd_off: 0,
            heard_xmin: self.heard_xmin,
            f: self.f,
            scan_s: self.scan_s,
            npreds: self.npreds,
            union_keys: self.union_keys,
            router: self.router,
        }
    }
}
impl ParPlanAcc {
    fn add(&mut self, r: &CSiftParPartRef) -> Result<(), SiftError> {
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
    fn add_span(&mut self, r: &mut CSiftParPartRef, mut first: u32, end: u32) -> Result<(), SiftError> {
        unsafe {
            while end > first {
                if !self.router.is_null()
                    && !{
                        sift_scope_router_wants(
                            self.router.cast::<crate::storage::cube::scope::SiftScopeRouter>().as_ref(),
                            r.desc.part_gen,
                            first,
                        )
                    }
                {
                    first += 1;
                    continue;
                }
                let next = if self.router.is_null() {
                    end
                } else {
                    first
                        + 1
                        + ((first + 1)..end)
                            .take_while(|&g| {
                                sift_scope_router_wants(
                                    self.router.cast::<crate::storage::cube::scope::SiftScopeRouter>().as_ref(),
                                    r.desc.part_gen,
                                    g,
                                )
                            })
                            .count() as u32
                };
                r.g_base = first;
                r.hdr.ngranules = next - first;
                r.hdr.est_work = par_est_work(&r.desc, r.hdr.ngranules);
                self.add(r)?;
                first = next;
            }
            Ok(())
        }
    }
    fn plan_unit(
        &mut self,
        rel: &HostRel,
        e: &SiftPartitionEntry,
        tv: &CSiftPartTailView,
        ver: u64,
        d: Option<&SiftPartDesc>,
    ) -> Result<(), SiftError> {
        unsafe {
            let mut r = par_ref_from_entry(e, Some(tv), ver);
            if !self.stream.is_null() && (*self.stream).cd_view_off != 0 {
                r.cd_view_off = (*self.stream).cd_view_off;
            } else if !self.shared_si.is_null() && tv.ncd_entries > 0 {
                if self.last_cd_off == 0 || self.last_cd_part_id != e.part_id {
                    self.last_cd_part_id = e.part_id;
                    let mut offset_out = 0;
                    host_result!(sift_pg_table::cd::api::sift_rs_cdview_append(
                        self.shared_si.cast(),
                        ptr::from_ref(tv).cast(),
                        &mut offset_out
                    ))?;
                    self.last_cd_off = offset_out;
                }
                r.cd_view_off = self.last_cd_off;
            }
            let Some(desc) = d else {
                r.hdr.ngranules = 1;
                r.hdr.flags = SIFT_PAR_PART_L0_SLAB;
                for h in slab_heads(&*rel, e.part_id as u32, r.l0_head)? {
                    r.l0_head = h;
                    self.add(&r)?;
                }
                return Ok(());
            };
            r.desc = *desc;
            let settled = sift_vis_part_inserts_settled(&*ptr::from_ref(desc).cast(), self.heard_xmin);
            r.hdr.flags |= sift_f2rs_par_part_flags(
                settled,
                desc.dv_blk != INVALID_BLOCK_NUMBER,
                tv.pd_head != INVALID_BLOCK_NUMBER,
                tv.has_col_delta,
            ) as u16;
            if desc.ngranules != 0 && self.npreds == 0 && !self.union_keys {
                return self.add_span(&mut r, 0, desc.ngranules);
            }
            let mut count_out = 0;
            let mut items_out = ptr::null_mut();
            host_result!(f2e_parallel_spans(
                rel.as_ptr(),
                self.scan_s.cast(),
                self.f.cast_mut(),
                ptr::from_ref(desc).cast_mut().cast(),
                e.part_id as u32,
                &mut count_out,
                &mut items_out
            ))?;
            let nspans = count_out.max(0) as usize;
            let items: *const [u32; 2] = items_out.cast();
            let res = (|| {
                for &sp in sift_pg_base::guard::opt_slice(items, nspans) {
                    self.add_span(&mut r, sp[0], sp[1])?;
                }
                Ok(())
            })();
            if !items.is_null() {
                pg_free(items.cast_mut());
            }
            res
        }
    }
}
struct CollectedUnit {
    e: SiftPartitionEntry,
    d: Option<SiftPartDesc>,
    tv: CSiftPartTailView,
    ver: u64,
}
use crate::f2::storage::build::scan::types::CF2Unit;
unsafe extern "C" fn collect_unit_cb(_s: *mut c_void, _rel: *mut c_void, u: *const CF2Unit, arg: *mut c_void) {
    unsafe {
        let ur = &*u;
        (*arg.cast::<Vec<CollectedUnit>>()).push(CollectedUnit {
            e: *ur.e.cast(),
            d: if ur.d.is_null() { None } else { Some(*ur.d.cast()) },
            tv: *ur.tv,
            ver: ur.manifest_ver,
        });
    }
}
pub(super) fn par_plan_build_rs(scan: &sift_abi::HostIndexScan, out: &mut CSiftParPlan) -> Result<(), SiftError> {
    unsafe {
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
        let prepared = PreparedScan::prepare(scan)?;
        let PreparedScan { irel, snap, scan_s, possible, recovery, .. } = prepared;
        if !possible {
            return Ok(());
        }
        if !recovery && sift_stage_has_pending(irel.cast()) {
            sift_r3_stage_flush(sift_pg_base::pg::held(irel.cast::<sift_abi::HostRel>()))?;
        }
        let mut staged = sift_r3_stage_dead(
            sift_pg_base::pg::held(irel.cast::<sift_abi::HostRel>()),
            snap.as_ref(),
            sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()),
        )?;
        let mut units: Vec<CollectedUnit> = Vec::new();
        let mut shared_si = ptr::null_mut();
        let wr = host_result!(f2e_parallel_units(
            irel.cast(),
            scan_s.cast(),
            snap,
            if staged.is_empty() { ptr::null_mut() } else { staged.as_mut_ptr() },
            staged.len() as c_int,
            collect_unit_cb,
            (&raw mut units).cast(),
            SIFT_PAR_VIEW_MAGIC,
            &mut shared_si
        ));
        drop(staged);
        wr?;
        let mut acc = prepared.accumulator(units.len().max(16));
        acc.shared_si = shared_si;
        for u in &units {
            acc.plan_unit(&*irel.cast::<sift_abi::HostRel>(), &u.e, &u.tv, u.ver, u.d.as_ref())?;
        }
        let mut data_out = ptr::null_mut();
        let words =
            sift_pg_base::guard::host_out(0, |output, eb| f2e_parallel_finish(shared_si, &mut data_out, output, eb))?;
        out.staged_dead = data_out.cast();
        out.nstaged = words;
        if !acc.refs.is_empty() {
            let bytes = acc.refs.len() * size_of::<CSiftParPartRef>();
            let dst: *mut c_void = pg_alloc_cur(bytes, false)?.cast();
            sift_pg_base::guard::copy_opt(acc.refs.as_ptr().cast::<u8>(), dst.cast::<u8>(), bytes);
            pg_free(out.refs);
            out.refs = dst;
            out.nrefs = acc.refs.len() as u32;
        }
        Ok(())
    }
}
pub(super) fn par_plan_stream_rs(
    scan: &sift_abi::HostIndexScan,
    bytes: usize,
    emit: HostCallback,
) -> Result<usize, SiftError> {
    unsafe {
        let prepared = PreparedScan::prepare(scan)?;
        let PreparedScan { irel, snap, scan_s, possible, keys, time, survey, .. } = prepared;
        if !possible {
            return Ok(0);
        }
        let mut acc = prepared.accumulator(0);
        let min_bytes = super::par::sift_f2_plan_window();
        stream_parts_inner(
            &*irel.cast::<sift_abi::HostRel>(),
            snap.as_ref(),
            bytes,
            min_bytes,
            emit,
            Some(|e: &SiftPartitionEntry| {
                Ok(crate::storage::part::prune::entry_meets_keys(
                    ptr::from_ref(e).cast::<crate::storage::abi::structs::CSiftPartitionEntry>().as_ref(),
                    keys.cast::<crate::storage::part::prune::CF2KeySet>().as_ref(),
                ))
            }),
            |stream, e, tv, ver, d| {
                if !crate::storage::part::prune::entry_meets_keys(
                    ptr::from_ref(e).cast::<crate::storage::abi::structs::CSiftPartitionEntry>().as_ref(),
                    keys.cast::<crate::storage::part::prune::CF2KeySet>().as_ref(),
                ) {
                    return Ok(());
                }
                let cd_fl = if tv.has_col_delta { tv.col_delta.flags } else { 0 };
                let win = sift_f2_time_window_clean_flags(cd_fl, &*time.cast());
                if let Some(desc) = d {
                    if !sift_f2_entry_meets_time(ptr::from_ref(e).cast(), &win)
                        || !sift_f2_part_meets_time(ptr::from_ref(desc).cast(), &win)
                    {
                        return Ok(());
                    }
                } else if survey {
                    return Ok(());
                }
                let wanted = sift_pg_base::guard::host_out(false, |output, eb| {
                    f2e_parallel_wanted(
                        irel.cast(),
                        scan_s.cast(),
                        ptr::from_ref(e).cast_mut().cast(),
                        ptr::from_ref(tv).cast_mut().cast(),
                        d.map_or(ptr::null_mut(), |desc| ptr::from_ref(desc).cast_mut().cast()),
                        output,
                        eb,
                    )
                })?;
                if !wanted {
                    return Ok(());
                }
                acc.stream = ptr::from_mut(stream);
                acc.plan_unit(&*irel.cast::<sift_abi::HostRel>(), e, tv, ver, d)
            },
        )
    }
}
use crate::storage::root::scan::parallel::*;

pub(crate) fn read_cdview(
    spool: core::ptr::NonNull<sift_abi::handles::SiftSpool>,
    off: u32,
    cx: &sift_abi::HostMemCtx,
) -> Result<core::ptr::NonNull<sift_table_f2::col_delta_abi::CSiftParCdViewHdr>, sift_host::SiftError> {
    use sift_pg_base::pg::{McxtOps, pg_try_call};
    use sift_pg_core::sys::runtime::spool::{CSiftSpool, sift_spool_seek, spool_read_try};
    use sift_table_f2::col_delta::dir_cov::{COV_ITEM_SIZE, PAR_CDVIEW_HDR_SIZE as HEADER, par_cdview_decode_hdr};
    let mut hdr = [0u8; HEADER];
    unsafe {
        sift_pg_base::pg::fast_phase(10);
        let spool = &mut *spool.as_ptr().cast::<CSiftSpool<'_>>();
        pg_try_call(|| sift_spool_seek(spool, u64::from(off)))?;
        spool_read_try(spool, &mut hdr)?;
        let layout = par_cdview_decode_hdr(&hdr)
            .map_err(|_| sift_host::SiftError::corrupt_data("invalid parallel column delta header"))?;
        let size = layout.cov_off + layout.ncov as usize * COV_ITEM_SIZE;
        let buf = cx.alloc_zeroed_slice::<u8>(size)?;
        buf[..HEADER].copy_from_slice(&hdr);
        spool_read_try(spool, &mut buf[HEADER..])?;
        Ok(core::ptr::NonNull::from(buf).cast())
    }
}
