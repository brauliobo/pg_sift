use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::bm25::consts::{SIFT_SEG_DIRTY, SIFT_SEG_WBUF_OPEN};
use crate::consts::{MAINT_HALF, SIFT_SEG_BYKEY, SIFT_SEG_UNIT, SIFT_SEG_VERS};
use crate::core::SiftColBatchC;
use crate::core::batch::{
    sift_cbatch_bytes, sift_cbatch_create, sift_cbatch_release, sift_cbatch_reset,
};
use crate::core::batch_copy::sift_rs_cbatch_merge;
use crate::core::batch_unit::sift_cbatch_reserve;
use crate::maint::pick::{SbSpansC, SiftCSbSpanC, sift_rs_maint_spans_apart};
use crate::maint::pick_orch::{RewriteViewC, sift_rs_maint_seg_key_range};
use crate::maint::{MAINT_PART_KB, sift_rs_maint_is_partition};
use crate::pg::mcxt::host_mcxt_reset;
use crate::root::verify_orch::SiftDirPartC;
use crate::seg::SiftColSegmentC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::net_exports::sift_rs_cseg_net_uncovered;
use crate::table::col::api::SiftColSchema;
use crate::table::host_helpers::host_alloc;
use crate::wbuf::lookup::sift_rs_cwbuf_summary;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::range::{SiftBound, SiftRange, sift_range_apart};
#[derive(Debug)]
pub struct MergeWindowRs {
    cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    budget: usize,
    peak: usize,
    used: Vec<*mut SiftColBatchC>,
    idle: Vec<*mut SiftColBatchC>,
}
impl MergeWindowRs {
    fn take(&mut self) -> Result<*mut SiftColBatchC, SiftError> {
        if let Some(b) = self.idle.pop() {
            return Ok(b);
        }
        Ok(unsafe { sift_cbatch_create(self.cx, self.schema) })
    }
    fn give(&mut self, b: *mut SiftColBatchC) {
        unsafe { sift_cbatch_release(b) };
        self.idle.push(b);
    }
    fn bytes(&self) -> usize {
        self.used
            .iter()
            .map(|&b| unsafe { sift_cbatch_bytes(b) })
            .sum()
    }
    fn fold(&mut self, sb: u32) -> Result<(), SiftError> {
        let done = self.take()?;
        let rows: u32 = self.used.iter().map(|&b| unsafe { (&*b).nrows }).sum();
        unsafe {
            sift_cbatch_reset(done, sb);
            sift_cbatch_reserve(done, rows);
        }
        let n = self.used.len() as i32;
        unsafe { host_result!(sift_rs_cbatch_merge(done, self.used.as_ptr(), n)) }?;
        let now = self.bytes() + unsafe { sift_cbatch_bytes(done) };
        if now > self.peak {
            self.peak = now;
        }
        let old = core::mem::take(&mut self.used);
        for b in old {
            self.give(b);
        }
        self.used.push(done);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_mw_begin(
    win_cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    inputs: c_int,
    budget: usize,
) -> *mut c_void {
    let cap = (inputs.max(0) as usize) + 1;
    let w = Box::new(MergeWindowRs {
        cx: win_cx,
        schema,
        budget,
        peak: 0,
        used: Vec::with_capacity(cap),
        idle: Vec::with_capacity(cap * 2),
    });
    Box::into_raw(w).cast()
}
pub(crate) unsafe extern "C" fn sift_rs_mw_free(w: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(w.cast::<MergeWindowRs>()) };
}
pub(crate) unsafe fn sift_rs_mw_take(
    w: *mut MergeWindowRs,
    out: &mut *mut SiftColBatchC,
) -> Result<(), SiftError> {
    let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
    let b = wr.take()?;
    *out = b;
    Ok(())
}
pub(crate) unsafe fn sift_rs_mw_add(
    w: *mut MergeWindowRs,
    b: *mut SiftColBatchC,
    sb: u32,
) -> Result<(), SiftError> {
    unsafe {
        let wr = &mut *w.cast::<MergeWindowRs>();
        if wr.used.len() >= 2 && wr.bytes() + sift_cbatch_bytes(b) > wr.budget {
            wr.fold(sb)?;
        }
        wr.used.push(b);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_mw_rows(
    w: *mut MergeWindowRs,
    sb: u32,
    out: &mut *mut SiftColBatchC,
) -> Result<(), SiftError> {
    let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
    if wr.used.len() > 1 {
        wr.fold(sb)?;
    }
    *out = if wr.used.len() == 1 {
        wr.used[0]
    } else {
        ptr::null_mut()
    };
    Ok(())
}
pub(crate) unsafe fn sift_rs_mw_written(w: *mut c_void) {
    let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
    wr.peak = wr.peak.max(wr.bytes());
    let old = core::mem::take(&mut wr.used);
    for b in old {
        wr.give(b);
    }
}
pub(crate) unsafe fn sift_rs_mw_discard(w: *mut c_void, b: *mut SiftColBatchC) {
    let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
    wr.give(b);
}
pub(crate) unsafe fn sift_rs_mw_peak(w: *const c_void) -> usize {
    unsafe { (&*w.cast::<MergeWindowRs>()).peak }
}
pub(crate) unsafe fn sift_rs_mw_context(w: *const MergeWindowRs) -> *mut HostMemCtx {
    unsafe { (&*w).cx }
}
pub(crate) unsafe fn sift_rs_maint_keycut_spans(
    seg: *const SiftColSegmentC,
    mcxt: *mut HostMemCtx,
    out: *mut SbSpansC,
) {
    unsafe {
        let s = &*seg;
        let nsb = s.nsb as usize;
        let r = (host_alloc(mcxt, nsb.max(1) * size_of::<SiftCSbSpanC>(), 8, false))
            .cast::<SiftCSbSpanC>();
        let r_sl = opt_slice_mut(r, nsb);
        let mut n = 0usize;
        for sb_ent in opt_slice(s.sbdir, nsb) {
            let id = sb_ent.id;
            if n > 0 && id <= r_sl[n - 1].hi.saturating_add(1) {
                r_sl[n - 1].hi = r_sl[n - 1].hi.max(id);
            } else {
                r_sl[n] = SiftCSbSpanC { lo: id, hi: id };
                n += 1;
            }
        }
        *out = SbSpansC {
            n: n as u32,
            _pad0: 0,
            r,
            by_tid: false,
            _pad1: [0; 7],
        };
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_scope_chained(
    index: *mut HostRel,
    scx: *mut HostMemCtx,
    sel: &[SiftSegEntry],
    n: c_int,
    leaf: c_int,
    bytes_out: &mut u64,
    rows_out: &mut u64,
    runs_out: &mut bool,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let nu = n.max(0) as usize;
        let mut lo = vec![0i64; nu.max(1)];
        let mut hi = vec![0i64; nu.max(1)];
        let (mut bytes, mut rows) = (0u64, 0u64);
        let mut ch = true;
        for (i, e) in sel.iter().enumerate() {
            if (e.flags & SIFT_SEG_DIRTY) != 0 {
                ch = false;
                break;
            }
            bytes += e.bytes;
            rows += e.ndocs;
            let seg = cseg_open_impl(index, e, scx)?;
            let r = sift_rs_maint_seg_key_range(seg, leaf, &mut lo[i], &mut hi[i]);
            let cl = cseg_close_impl(seg);
            r?;
            cl?;
            host_mcxt_reset(scx)?;
        }
        let mut runs = false;
        if ch {
            ch = crate::maint::merge::sift_rs_col_key_chain(lo.as_ptr(), hi.as_ptr(), n, &mut runs);
        }
        *bytes_out = bytes;
        *rows_out = rows;
        *runs_out = runs;
        *ok_out = ch;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_wbuf_read_due(
    index: *mut HostRel,
    meta: *const c_void,
    segs: &[SiftSegEntry],

    least: f64,
    decoded_cb: unsafe fn(index: *mut HostRel, meta: *const c_void, seg_gen: u64) -> u64,
    due_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut due = false;
        for e in segs {
            if e.kind != SIFT_SEG_WBUF_OPEN {
                continue;
            }
            let paid = (decoded_cb(index, meta, e.seg_gen) as f64) * 5900.0;
            if paid < MAINT_HALF * 18600.0 * least {
                continue;
            }
            let (mut nr, mut np) = (0u64, 0u64);
            (sift_rs_cwbuf_summary(index, core::ptr::from_ref(e).cast(), &mut nr, &mut np))?;
            if (nr as f64) >= least && paid >= MAINT_HALF * 18600.0 * (nr as f64) {
                due = true;
                break;
            }
        }
        *due_out = due;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_clean_apart(
    index: *mut HostRel,
    scx: *mut HostMemCtx,
    sel: *const SiftSegEntry,
    n: c_int,
    vac_cap: u64,
    spans_cb: unsafe fn(seg: *mut SiftColSegmentC, out: *mut SbSpansC),
    out_apart: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let nu = n.max(0) as usize;
        let mut bytes = 0u64;
        for e in opt_slice(sel, nu) {
            if (e.flags & (SIFT_SEG_DIRTY | SIFT_SEG_VERS)) != 0 {
                *out_apart = false;
                return Ok(());
            }
            bytes += e.bytes;
        }
        if bytes <= vac_cap {
            *out_apart = false;
            return Ok(());
        }
        let mut segs: Vec<*mut SiftColSegmentC> = Vec::with_capacity(nu);
        let mut sps: Vec<SbSpansC> = Vec::with_capacity(nu);
        let step = (|| -> Result<bool, SiftError> {
            for i in 0..nu {
                let seg = cseg_open_impl(index, sel.add(i), scx)?;
                segs.push(seg);
                let mut sp = SbSpansC {
                    n: 0,
                    _pad0: 0,
                    r: ptr::null(),
                    by_tid: false,
                    _pad1: [0; 7],
                };
                spans_cb(seg, &mut sp);
                sps.push(sp);
            }
            Ok(sift_rs_maint_spans_apart(sps.as_ptr(), n, 1))
        })();
        for seg in segs {
            let _ = cseg_close_impl(seg);
        }
        let apart = step?;
        *out_apart = apart;
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_adopt_scan(
    index: *mut HostRel,
    scx: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    bound_cb: unsafe fn(
        seg: *mut SiftColSegmentC,
        hi: bool,
        b: *mut SiftBound,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    idx_out: *mut c_int,
    lo_out: *mut SiftBound,
    np_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let nu = nsegs.max(0) as usize;
        let _ = MAINT_PART_KB.load(Ordering::Relaxed);
        let mut ranges: Vec<SiftRange> = Vec::with_capacity(nu);
        let mut bytes: Vec<u64> = Vec::with_capacity(nu);
        let mut idx: Vec<c_int> = Vec::with_capacity(nu);
        for (i, e) in opt_slice(segs, nu).iter().enumerate() {
            if e.kind != SIFT_SEG_IMMUTABLE
                || (e.flags & SIFT_SEG_SCOPE) != 0
                || (e.flags & SIFT_SEG_BYKEY) == 0
                || !sift_rs_maint_is_partition(e)
            {
                continue;
            }
            let seg = cseg_open_impl(index, e, scx)?;
            let mut rg: SiftRange = FromZeros::new_zeroed();
            let (mut ok1, mut ok2) = (false, false);
            let step = (|| -> Result<bool, SiftError> {
                host_result!(bound_cb(seg, false, &mut rg.lo, &mut ok1))?;
                if !ok1 {
                    return Ok(false);
                }
                host_result!(bound_cb(seg, true, &mut rg.hi, &mut ok2))?;
                Ok(ok2)
            })();
            let cl = cseg_close_impl(seg);
            let ok = step?;
            cl?;
            host_mcxt_reset(scx)?;
            if ok {
                ranges.push(rg);
                bytes.push(e.bytes);
                idx.push(i as i32);
            }
        }
        let nc = ranges.len();
        let mut pick = vec![0u32; nc.max(1)];
        let np = if nc > 0 {
            sift_range_apart(
                ranges.as_ptr(),
                bytes.as_ptr(),
                nc as u32,
                pick.as_mut_ptr(),
            )
        } else {
            0
        };
        let idx_sl = opt_slice_mut(idx_out, np as usize);
        let lo_sl = opt_slice_mut(lo_out, np as usize);
        for k in 0..(np as usize) {
            let p = pick[k] as usize;
            idx_sl[k] = idx[p];
            lo_sl[k] = ranges[p].lo;
        }
        *np_out = np as i32;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_view_match_parts(
    vr: &mut RewriteViewC,
    entries: *const SiftSegEntry,
    parts: &[SiftDirPartC],

    bad_lineage_out: &mut u64,
) -> bool {
    unsafe {
        let n = vr.n.max(0) as usize;
        let imm_sl = opt_slice(vr.imm, n);
        let part_sl = opt_slice_mut(vr.part, n);
        let max_e = parts
            .iter()
            .map(|pk| (pk.first + pk.n) as usize)
            .max()
            .unwrap_or(0);
        let entries_sl = opt_slice(entries, max_e);
        for pk in parts {
            let mut sized = false;
            for e in &entries_sl[pk.first as usize..(pk.first + pk.n) as usize] {
                sized |= sift_rs_maint_is_partition(e);
            }
            if !sized {
                continue;
            }
            let dst = vr.lo.add(vr.np as usize);
            if !sift_pg_core::sys::root::range::sift_bound_unpack(pk.lo.as_ptr(), dst) {
                *bad_lineage_out = pk.lineage;
                return false;
            }
            for e in &entries_sl[pk.first as usize..(pk.first + pk.n) as usize] {
                let egen = e.seg_gen;
                for (i, imm_e) in imm_sl.iter().enumerate() {
                    if imm_e.seg_gen == egen {
                        part_sl[i] = vr.np;
                    }
                }
            }
            vr.np += 1;
        }
        true
    }
}
pub(crate) unsafe fn sift_rs_maint_keep_overlays(segs: *mut SiftSegEntry, nsegs_io: *mut c_int) {
    unsafe {
        let n = (*nsegs_io).max(0) as usize;
        let entries = opt_slice_mut(segs, n);
        *nsegs_io = sift_pg_base::guard::retain_prefix(entries, |e| {
            e.kind != 1 || !sift_rs_maint_is_partition(e)
        }) as i32;
    }
}
pub(crate) unsafe fn sift_rs_maint_merge_filter_snap(
    segs: *mut SiftSegEntry,
    nsegs_io: &mut c_int,
    force: bool,
) -> c_int {
    unsafe {
        let total = (*nsegs_io).max(0) as usize;
        let entries = opt_slice_mut(segs, total);
        let mut nimm = 0;
        *nsegs_io = sift_pg_base::guard::retain_prefix(entries, |e| {
            let live = e.flags & 0x0008 == 0;
            nimm += i32::from(live && e.kind == 1);
            live && (force || e.flags & SIFT_SEG_UNIT == 0)
        }) as i32;
        nimm
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_maint_merge_par_plan(
    sel: &[SiftSegEntry],
    cut: bool,
    wk_in: c_int,
    after_build: bool,
    part_kb: u64,
    par_bytes: u64,
    dir_wide_max: u64,
    cpoint_build_rows: u64,
    wk_out: &mut c_int,
    ns_out: &mut c_int,
) -> bool {
    let (mut b, mut rw) = (0u64, 0u64);
    for e in sel {
        b += e.bytes;
        rw += e.ndocs;
    }
    let sh = (part_kb * 1024 / 4 * 3).max(1);
    let mut ns = if cut {
        ((b + sh - 1) / sh).clamp(1, dir_wide_max) as i32
    } else {
        wk_in.min(2) + 1
    };
    let ok = if cut {
        ns >= if after_build { 3 } else { 2 }
    } else {
        b >= par_bytes
    };
    if !ok {
        return false;
    }
    let wk = if cut && !after_build {
        wk_in.min(ns - 1)
    } else if !cut {
        wk_in.min(2)
    } else {
        wk_in
    };
    let row_ns = ((rw + cpoint_build_rows - 1) / cpoint_build_rows).min(dir_wide_max) as i32;
    ns = ns.max(row_ns);
    *wk_out = wk;
    *ns_out = ns;
    true
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_rewrite_due_tally(
    vr: &RewriteViewC,
    part: bool,
    key_cut: bool,
    rows_out: &mut u64,
    listed_out: &mut u64,
    dirty_out: &mut u64,
    over_listed_out: &mut u64,
    stale_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (mut rows, mut listed, mut dirty, mut over_listed) = (0u64, 0u64, 0u64, 0u64);
        let mut stale = false;
        let vn = vr.n.max(0) as usize;
        let seg_sl = opt_slice(vr.seg, vn);
        let stale_sl = opt_slice(vr.stale, vn);
        let over_sl = opt_slice(vr.over, vn);
        let kover_sl = opt_slice(vr.kover, vn);
        for (i, e) in opt_slice(vr.imm, vn).iter().enumerate() {
            let seg = seg_sl[i];
            rows += e.ndocs;
            let nsb = u64::from((&*seg).nsb);
            if (e.flags & SIFT_SEG_UNIT) == 0 {
                listed += nsb;
                stale |= stale_sl[i];
                if (e.flags & SIFT_SEG_DIRTY) != 0 {
                    let mut unc = 0u32;
                    (sift_rs_cseg_net_uncovered(seg, &mut unc))?;
                    dirty += u64::from(unc);
                }
                let ok_part = if part && key_cut {
                    sift_rs_maint_is_partition(e)
                } else {
                    !over_sl[i] && !kover_sl[i]
                };
                if !ok_part {
                    over_listed += nsb;
                }
            }
            cseg_close_impl(seg)?;
        }
        *rows_out = rows;
        *listed_out = listed;
        *dirty_out = dirty;
        *over_listed_out = over_listed;
        *stale_out = stale;
        Ok(())
    }
}
