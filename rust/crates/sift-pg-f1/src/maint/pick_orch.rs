use crate::bm25::SiftSegEntry;
use crate::bm25::consts::SIFT_SEG_DIRTY;
use crate::consts::{ROLL_PIECES, SIFT_SEG_UNIT};
use crate::dml::scan::reader::SIFT_COL_UNIT_MAX_ROWS;
use crate::maint::pick::{
    KeySpanC, SbSpansC, sift_rs_maint_merge_settled, sift_rs_maint_share_superblock, sift_rs_maint_span_cover,
    sift_rs_maint_spans_apart,
};
use crate::maint::{
    MAINT_OVERLAY_ASKED, MAINT_PART_KB, MAINT_PASS_GEN, SIFT_COL_AUTO_MERGE_FRAGMENTATION, SIFT_COL_AUTO_MERGE_WAL_PCT,
    maint_after_build, sift_rs_maint_is_partition,
};
use crate::root::verify_orch::SiftDirPartC;
use crate::seg::core::cseg_live;
use crate::seg::core_exports::{cseg_dirty_any, live_rows};
use crate::seg::maint_exports::stale_ovf;
use crate::seg::net::net_has;
use crate::seg::net_exports::net_uncovered;
use crate::seg::segment::Segment;
use crate::seg::zone_prune::leaf_zone;
use crate::seg::{SiftColSegmentC, with_open_seg};
use core::ffi::c_int;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::sys::root::range::{SiftBound, sift_bound_comp};
const SIFT_COL_DEAD_ROW: u64 = 700;
const SIFT_COL_DEAD_SCAN_ROW: u64 = 58;
const SIFT_COL_DEAD_SCANS: u64 = 100;
const SIFT_COL_REWRITE_ROW: u64 = 800;
const SIFT_COL_REWRITE_BYTE: u64 = 230;
static PASS_ALL: AtomicBool = AtomicBool::new(false);
/// C-ABI mirror of `OverlayEv` (`src/col/f1/maint/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct OverlayEvC {
    pub n: c_int,
    pub forced: bool,
    pub _pad: [u8; 3],
    pub rows: u64,
    pub units: u64,
    pub sum: f64,
    pub cover: f64,
}
/// C-ABI mirror of `RewriteView` (`src/col/f1/maint/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RewriteViewC {
    pub n: c_int,
    pub _pad0: u32,
    pub imm: *mut SiftSegEntry,
    pub seg: *mut *mut SiftColSegmentC,
    pub span: *mut SbSpansC,
    pub over: *mut bool,
    pub stale: *mut bool,
    pub conn_stale: bool,
    pub _pad1: [u8; 7],
    pub kover: *mut bool,
    pub nkover: c_int,
    pub _pad2: u32,
    pub klo: *mut i64,
    pub khi: *mut i64,
    pub part: *mut c_int,
    pub np: c_int,
    pub _pad3: u32,
    pub lo: *mut SiftBound,
}
impl RewriteViewC {
    #[inline]
    fn len(&self) -> usize {
        self.n.max(0) as usize
    }
    #[inline]
    unsafe fn imms(&self) -> &[SiftSegEntry] {
        unsafe { opt_slice(self.imm, self.len()) }
    }
    #[inline]
    unsafe fn segs(&self) -> &[*mut SiftColSegmentC] {
        unsafe { opt_slice(self.seg, self.len()) }
    }
    #[inline]
    unsafe fn key_bounds(&self) -> (&[i64], &[i64]) {
        let n = self.len();
        unsafe { (opt_slice(self.klo, n), opt_slice(self.khi, n)) }
    }
}
/// C-ABI mirror of `SiftColWindow` (`src/col/f1/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColWindowFullC {
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: SiftBound,
    pub hi: SiftBound,
    pub bounded: *const bool,
    pub unit_base: u32,
    pub _pad: u32,
}
/// C-ABI mirror of `RollStep` (`src/col/f1/maint/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RollStepC {
    pub on: bool,
    pub first: bool,
    pub win: SiftColWindowFullC,
    pub nhigh: c_int,
    pub high: [SiftBound; ROLL_PIECES],
    pub bytes: u64,
    pub parts: c_int,
    pub bounded: *mut bool,
}
sift_pg_base::from_zeros!(RollStepC);
fn edge_leaf(b: &SiftBound) -> i64 {
    let mut v = i64::MAX;
    let _ = unsafe { sift_bound_comp(b, 0, &mut v) };
    v
}
pub(crate) unsafe fn sift_rs_maint_seg_key_range(
    seg: *mut SiftColSegmentC,
    leaf: c_int,
    lo_out: *mut i64,
    hi_out: *mut i64,
) -> Result<(), SiftError> {
    unsafe {
        let (mut lo, mut hi) = (i64::MAX, i64::MIN);
        for u in 0..(*seg).nsb {
            let z = leaf_zone(Segment::from_raw(seg), leaf, u)?;
            if z.nvals != 0 {
                lo = lo.min(z.min);
                hi = hi.max(z.max);
            }
        }
        (*lo_out, *hi_out) = (lo, hi);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_key_meets(vr: &RewriteViewC, i: c_int) -> bool {
    let (n, ii) = (vr.len(), i as usize);
    if ii >= n {
        return false;
    }
    let (klo, khi) = unsafe { vr.key_bounds() };
    let (klo_i, khi_i) = (klo[ii], khi[ii]);
    (0..n).any(|j| j != ii && klo_i < khi[j] && klo[j] < khi_i)
}
pub(crate) unsafe fn sift_rs_maint_overlay_set(
    key_cut_index: bool,
    cut_leaf: c_int,
    max_wal_size_mb: c_int,
    vr: &RewriteViewC,
    take: *mut bool,
    ev: &mut OverlayEvC,
    out_ok: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        *ev = OverlayEvC::default();
        *out_ok = false;
        if vr.nkover > 0 || !key_cut_index {
            return Ok(());
        }
        let n = vr.len();
        let (imms, segs, take_sl) = (vr.imms(), vr.segs(), opt_slice_mut(take, n));
        let part_kb = MAINT_PART_KB.load(Ordering::Relaxed);
        let large = imms.iter().map(|e| e.bytes).max().unwrap_or(0);
        let mut idx = Vec::with_capacity(n);
        let mut total_u = 0usize;
        for (i, (imm, &seg)) in imms.iter().zip(segs).enumerate() {
            total_u += (*seg).nsb as usize;
            let is_cand = (imm.flags & SIFT_SEG_UNIT) == 0
                && if part_kb > 0 { !sift_rs_maint_is_partition(imm) } else { imm.bytes.saturating_mul(2) < large };
            if is_cand {
                idx.push(i);
            }
        }
        if idx.len() < 2 {
            return Ok(());
        }
        let wal_bytes = (max_wal_size_mb.max(0) as u64) << 20;
        let mut limit = if part_kb > 0 { (part_kb as u64) * 512 } else { large / 2 }.min(wal_bytes / 8);
        let wal_pct = f64::from_bits(SIFT_COL_AUTO_MERGE_WAL_PCT.load(Ordering::Relaxed));
        if wal_pct > 0.0 {
            limit = limit.min(((wal_bytes as f64) * wal_pct / 100.0) as u64);
        }
        sift_host::sort::sort_by_key(&mut idx[..], |&i| imms[i].bytes);
        let (mut bytes, mut ntake) = (0u64, 0usize);
        for &i in &idx {
            let b = imms[i].bytes;
            if bytes + b >= limit {
                break;
            }
            bytes += b;
            ntake += 1;
        }
        let forced = idx.len() > 4;
        let least = if forced { ntake.min(idx.len() - 3) } else { 2 };
        while ntake > least && bytes * 100 < 200 * imms[idx[ntake - 1]].bytes {
            ntake -= 1;
            bytes -= imms[idx[ntake]].bytes;
        }
        if ntake < 2 || (!forced && bytes * 100 < 200 * imms[idx[ntake - 1]].bytes) {
            return Ok(());
        }
        let mut sp = Vec::with_capacity(total_u);
        let mut out_ev = OverlayEvC { forced, ..Default::default() };
        for &ii in &idx[..ntake] {
            let (imm, seg) = (&imms[ii], segs[ii]);
            take_sl[ii] = true;
            out_ev.n += 1;
            out_ev.rows += imm.ndocs;
            let nsb = (*seg).nsb;
            out_ev.units += u64::from(nsb);
            for u in 0..nsb {
                let z = leaf_zone(Segment::from_raw(seg), cut_leaf, u)?;
                if z.nvals != 0 {
                    sp.push(KeySpanC { lo: z.min, hi: z.max });
                    out_ev.sum += (z.max as f64) - (z.min as f64) + 1.0;
                }
            }
        }
        if out_ev.n < 2 || sp.is_empty() {
            take_sl.fill(false);
            return Ok(());
        }
        let sp_len = sp.len() as u64;
        out_ev.cover = sift_rs_maint_span_cover(&mut sp, sp_len);
        *ev = out_ev;
        *out_ok = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_pick_big_overlays_view(vr: &RewriteViewC, sel: *mut SiftSegEntry) -> c_int {
    unsafe {
        let n = vr.len();
        let (imms, kover) = (vr.imms(), opt_slice(vr.kover, n));
        let (klo, khi) = vr.key_bounds();
        let mut big = vec![false; n];
        for i in 0..n {
            if !kover[i] {
                continue;
            }
            let (gi, loi, hii) = (imms[i].seg_gen, klo[i], khi[i]);
            big[i] = (0..n).any(|j| kover[j] && imms[j].seg_gen < gi && loi < khi[j] && klo[j] < hii);
        }
        let (mut deepest, mut depth) = (None, 0usize);
        for i in 0..n {
            if !big[i] {
                continue;
            }
            let loi = klo[i];
            let d = (0..n).filter(|&j| big[j] && klo[j] <= loi && loi < khi[j]).count();
            if d > depth {
                (depth, deepest) = (d, Some(i));
            }
        }
        let mut out_n = 0usize;
        if let Some(dp) = deepest
            && depth >= 3
        {
            let (lod, sel_sl) = (klo[dp], opt_slice_mut(sel, n));
            for j in 0..n {
                if big[j] && klo[j] <= lod && lod < khi[j] {
                    sel_sl[out_n] = imms[j];
                    out_n += 1;
                }
            }
        }
        out_n as c_int
    }
}
pub(crate) unsafe fn sift_rs_maint_roll_pick(
    vr: &RewriteViewC,
    take: *mut bool,
    rs: *mut RollStepC,
    out_ok: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (n, np) = (vr.len(), vr.np.max(0) as usize);
        let (imms, segs, stale, part, los) =
            (vr.imms(), vr.segs(), opt_slice(vr.stale, n), opt_slice(vr.part, n), opt_slice(vr.lo, np));
        let (klo_sl, khi_sl) = vr.key_bounds();
        let take_sl = opt_slice_mut(take, n);
        let cur_pass = MAINT_PASS_GEN.load(Ordering::Relaxed);
        let mut pass = cur_pass;
        let mut all = cur_pass != 0 && PASS_ALL.load(Ordering::Relaxed);
        let (mut newest, mut work) = (vec![0u64; np], vec![false; np]);
        for (i, imm) in imms.iter().enumerate() {
            let d = (imm.flags & SIFT_SEG_DIRTY) != 0 || stale[i];
            if cur_pass == 0 {
                pass = pass.max(imm.seg_gen);
            }
            let pi = part[i];
            if cur_pass == 0 && pi < 0 && d {
                all = true;
            }
            if pi >= 0 {
                let pu = pi as usize;
                newest[pu] = newest[pu].max(imm.seg_gen);
                work[pu] |= d;
            }
        }
        let at = (0..np).position(|a| newest[a] <= pass && (all || work[a])).unwrap_or(np);
        if at == np {
            MAINT_PASS_GEN.store(0, Ordering::Relaxed);
            *out_ok = false;
            return Ok(());
        }
        let rsr = &mut *rs;
        rsr.first = cur_pass == 0;
        PASS_ALL.store(all, Ordering::Relaxed);
        MAINT_PASS_GEN.store(pass, Ordering::Relaxed);
        rsr.win.has_lo = at > 0;
        rsr.win.has_hi = at + 1 < np;
        rsr.win.bounded = rsr.bounded.cast_const();
        rsr.win.unit_base = u32::MAX;
        if rsr.win.has_lo {
            rsr.win.lo = los[at];
        }
        if rsr.win.has_hi {
            rsr.win.hi = los[at + 1];
        }
        let lo_edge = if rsr.win.has_lo { edge_leaf(&rsr.win.lo) } else { i64::MIN };
        let hi_edge = if rsr.win.has_hi { edge_leaf(&rsr.win.hi) } else { i64::MAX };
        for (i, imm) in imms.iter().enumerate() {
            let pi = part[i];
            let (own, ov, klo, khi) = (pi == at as i32, pi < 0, klo_sl[i], khi_sl[i]);
            let inw = if klo > khi {
                !rsr.win.has_hi
            } else {
                (!rsr.win.has_lo || khi >= lo_edge) && (!rsr.win.has_hi || klo <= hi_edge)
            };
            let tk = take_sl[i] || own || (ov && inw);
            take_sl[i] = tk;
            if own {
                rsr.win.unit_base = rsr.win.unit_base.min(imm.sb_lo);
            }
            if tk {
                let lrows = live_rows(Segment::from_raw(segs[i]))?;
                let live = if imm.ndocs > 0 { (imm.bytes as f64) * (lrows as f64) / (imm.ndocs as f64) } else { 0.0 };
                let (lo_f, hi_f) = (klo as f64, (khi as f64) + 1.0);
                if !ov || lo_f >= hi_f {
                    rsr.bytes += live as u64;
                } else {
                    let cl = if rsr.win.has_lo { lo_f.max(lo_edge as f64) } else { lo_f };
                    let ch = if rsr.win.has_hi { hi_f.min(hi_edge as f64) } else { hi_f };
                    rsr.bytes += (live * (ch - cl).max(0.0) / (hi_f - lo_f)) as u64;
                }
            }
        }
        let pbytes = (MAINT_PART_KB.load(Ordering::Relaxed).max(1) as u64) * 1024;
        rsr.parts = ((rsr.bytes + pbytes - 1) / pbytes) as i32;
        if rsr.win.has_hi {
            let ahead = np - 1 - at;
            let groups = ahead.min(ROLL_PIECES);
            for g in 1..groups {
                rsr.high[rsr.nhigh as usize] = los[at + (g * ahead / groups) + 1];
                rsr.nhigh += 1;
            }
        }
        *out_ok = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_mostly_dead(
    index: *mut HostRel,
    e: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
    dead_rewrite_pct: c_int,
    out_dead: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let ent = &*e;
        if (ent.flags & SIFT_SEG_DIRTY) == 0 {
            *out_dead = false;
            return Ok(());
        }
        let mut dead = false;
        with_open_seg(index, ent, mcxt, |seg| {
            let handle = Segment::from_raw(seg);
            let live = live_rows(handle)?;
            dead = if dead_rewrite_pct != 0 {
                live.saturating_mul(100) < ent.ndocs.saturating_mul((100 - dead_rewrite_pct) as u64)
            } else if live.saturating_mul(2) <= ent.ndocs {
                true
            } else {
                let rcost = SIFT_COL_REWRITE_ROW + SIFT_COL_REWRITE_BYTE * ent.bytes / ent.ndocs.max(1);
                let mut bits = vec![0u64; crate::seg::net::col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
                let mut scan = 0u64;
                for (u, sb) in opt_slice((*seg).sbdir, (*seg).nsb as usize).iter().enumerate() {
                    let u = u as u32;
                    if !cseg_dirty_any(handle, u, 1)? {
                        continue;
                    }
                    cseg_live(handle, u, &mut bits)?;
                    let nw = (sb.nrows as usize).div_ceil(64);
                    let live_u: u32 = bits.iter().take(nw).map(|w| w.count_ones()).sum();
                    let d = sb.nrows.saturating_sub(live_u);
                    if !net_has(handle, u, d)? {
                        scan += (u64::from(d) * SIFT_COL_DEAD_ROW).min(u64::from(sb.nrows) * SIFT_COL_DEAD_SCAN_ROW);
                    }
                }
                scan.saturating_mul(SIFT_COL_DEAD_SCANS) >= live.saturating_mul(rcost)
            };
            if !dead {
                dead = stale_ovf(handle)?;
            }
            Ok(())
        })?;
        *out_dead = dead;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_all_part(
    sel: *const SiftSegEntry,
    n: c_int,
    ents: *const SiftSegEntry,
    parts: *const SiftDirPartC,
    np: c_int,
) -> bool {
    unsafe {
        let nu = n.max(0) as usize;
        let mut sg: Vec<u64> = opt_slice(sel, nu).iter().map(|e| e.seg_gen).collect();
        sg.sort_unstable();
        let mut found = 0usize;
        for pk in opt_slice(parts, np.max(0) as usize) {
            let end = (pk.first + pk.n) as usize;
            for ent in &opt_slice(ents, end)[pk.first as usize..end] {
                found += usize::from(sg.binary_search(&ent.seg_gen).is_ok());
            }
        }
        found == nu
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_pick_rewrite_view(
    index_oid: u32,
    work_mem_kb: c_int,
    max_wal_size_mb: c_int,
    keyed: bool,
    cut_leaf: c_int,
    dir_units: u64,
    pass_limit: u64,
    par_bytes: u64,
    v: *const RewriteViewC,
    sel: *mut SiftSegEntry,
    cut_out: &mut bool,
    paced_out: &mut bool,
    rs: *mut RollStepC,
    nsel_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let vr = &*v;
        let n = vr.len();
        let (imms, segs, stale, over, part) =
            (vr.imms(), vr.segs(), opt_slice(vr.stale, n), opt_slice(vr.over, n), opt_slice(vr.part, n));
        let (klo_sl, khi_sl) = vr.key_bounds();
        let part_kb = MAINT_PART_KB.load(Ordering::Relaxed);
        let after_build = maint_after_build.load(Ordering::Relaxed);
        let overlay_asked = MAINT_OVERLAY_ASKED.load(Ordering::Relaxed);
        let (mut take, mut dp) = (vec![false; n], vec![false; n]);
        let (mut nover, mut over_idx, mut worst) = (0usize, 0usize, None);
        let (mut wsh, mut listed, mut dirty_over, mut work) = (0u64, 0u64, false, false);
        let (mut cut, mut paced) = (keyed && part_kb > 0, false);
        for (i, imm) in imms.iter().enumerate() {
            let (seg, stale_i) = (segs[i], stale[i]);
            let nsb = (*seg).nsb;
            let d = if stale_i {
                nsb
            } else if (imm.flags & SIFT_SEG_DIRTY) != 0 {
                net_uncovered(Segment::from_raw(seg))?
            } else {
                0
            };
            listed += u64::from(nsb);
            if part_kb == 0 {
                take[i] = true;
            } else if keyed {
                work |= (imm.flags & SIFT_SEG_DIRTY) != 0 || stale_i;
                nover += usize::from(!sift_rs_maint_is_partition(imm));
            } else if over[i] {
                nover += 1;
                over_idx = i;
                dirty_over |= d > 0;
            } else if d > 0 {
                dp[i] = true;
                let share = u64::from(d) * 1000 / u64::from(nsb.max(1));
                if share > wsh {
                    (worst, wsh) = (Some(i), share);
                }
            }
        }
        let rsr = &mut *rs;
        if keyed {
            if !overlay_asked
                && part_kb > 0
                && !after_build
                && vr.np >= 2
                && (work || MAINT_PASS_GEN.load(Ordering::Relaxed) != 0)
            {
                let mut ok = false;
                sift_rs_maint_roll_pick(vr, take.as_mut_ptr(), rs, &mut ok)?;
                rsr.on = ok;
            } else if overlay_asked {
                take.fill(false);
                let (mut ev, mut ok) = (OverlayEvC::default(), false);
                sift_rs_maint_overlay_set(true, cut_leaf, max_wal_size_mb, vr, take.as_mut_ptr(), &mut ev, &mut ok)?;
                if ok {
                    cut = false;
                }
            } else if work {
                take.fill(true);
            } else if part_kb > 0 && !after_build {
                let mut ord: Vec<usize> = (0..n).filter(|&i| sift_rs_maint_key_meets(vr, i as i32)).collect();
                sift_host::sort::sort_by(&mut ord[..], &mut |&a, &b| klo_sl[a].cmp(&klo_sl[b]).then_with(|| a.cmp(&b)));
                let (mut bytes, mut taken, mut hi) = (0u64, 0usize, i64::MIN);
                for i in ord {
                    let klo = klo_sl[i];
                    if taken > 0 && (klo >= hi || (taken >= 2 && bytes >= pass_limit)) {
                        break;
                    }
                    take[i] = true;
                    bytes += imms[i].bytes;
                    taken += 1;
                    hi = hi.max(khi_sl[i]);
                }
                paced = taken > 0;
            } else if nover >= 2 {
                take.fill(true);
            }
        } else if nover >= 2 || dirty_over {
            take.copy_from_slice(over);
        } else if nover == 1
            && (listed as f64)
                >= f64::from_bits(SIFT_COL_AUTO_MERGE_FRAGMENTATION.load(Ordering::Relaxed)) * (dir_units as f64)
        {
            for (i, t) in take.iter_mut().enumerate() {
                *t = i == over_idx || dp[i] || sift_rs_maint_share_superblock(vr.span.add(i), vr.span.add(over_idx), 0);
            }
            cut = true;
        } else if let Some(w) = worst {
            take[w] = true;
            cut = true;
        }
        let (mut nsel, mut refresh) = (0usize, false);
        let (bounded, sel_sl) = (opt_slice_mut(rsr.bounded, n), opt_slice_mut(sel, n));
        for (i, &tk) in take.iter().enumerate() {
            if tk {
                bounded[nsel] = part[i] < 0 && rsr.on;
                sel_sl[nsel] = imms[i];
                nsel += 1;
                refresh |= stale[i];
            }
        }
        if part_kb > 0
            && !keyed
            && nsel > 1
            && !dirty_over
            && !refresh
            && sift_rs_maint_merge_settled(index_oid, work_mem_kb, sel, nsel as i32)
        {
            nsel = 0;
        }
        if part_kb == 0 && nsel > 1 && nsel == n {
            let b: u64 = sel_sl[..nsel].iter().map(|e| e.bytes).sum();
            let ap = (sift_rs_maint_merge_settled(index_oid, work_mem_kb, sel, nsel as i32) || b >= par_bytes)
                && imms.iter().all(|e| (e.flags & SIFT_SEG_DIRTY) == 0);
            if ap && sift_rs_maint_spans_apart(vr.span, vr.n, 1) && !refresh {
                nsel = 0;
            }
        }
        let final_n = if rsr.on || nsel > 1 || (nsel == 1 && (((sel_sl[0].flags & SIFT_SEG_DIRTY) != 0) || refresh)) {
            nsel
        } else {
            0
        };
        (*cut_out, *paced_out, *nsel_out) = (cut, paced, final_n as i32);
        Ok(())
    }
}
