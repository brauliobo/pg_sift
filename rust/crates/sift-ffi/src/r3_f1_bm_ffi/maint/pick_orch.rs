//! Rust maintenance selection, rolling partition picker, overlay evaluation,
//! and mostly-dead decision orchestration (`maint/{overlay,roll,merge_pick,view}.c`).

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftCZoneC;
use crate::flip7_core_root::range::{SiftBound, sift_bound_comp};
use crate::guard::host_try;
use crate::r3_f1_bm_ffi::maint::pick::{
    KeySpanC, SbSpansC, sift_rs_maint_merge_settled, sift_rs_maint_share_superblock,
    sift_rs_maint_span_cover, sift_rs_maint_spans_apart,
};
use crate::r3_f1_bm_ffi::maint::{
    maint_after_build, maint_overlay_asked, maint_part_kb, maint_pass_gen,
    sift_col_auto_merge_fragmentation, sift_col_auto_merge_wal_pct, sift_rs_maint_is_partition,
};
use crate::r3_f1_bm_ffi::root::verify_orch::SiftDirPartC;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::maint_ffi::sift_rs_cseg_stale_ovf;
use crate::r3_f1_bm_ffi::seg::net_ffi::{sift_rs_cseg_net_has, sift_rs_cseg_net_uncovered};
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{
    sift_rs_cseg_close, sift_rs_cseg_dirty_any, sift_rs_cseg_live, sift_rs_cseg_live_rows,
    sift_rs_cseg_open,
};
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_zone;

const SIFT_SEG_DIRTY: u16 = 0x0001;
const SIFT_SEG_UNIT: u16 = 0x8000;
const SIFT_COL_DEAD_ROW: u64 = 700;
const SIFT_COL_DEAD_SCAN_ROW: u64 = 58;
const SIFT_COL_DEAD_SCANS: u64 = 100;
const SIFT_COL_REWRITE_ROW: u64 = 800;
const SIFT_COL_REWRITE_BYTE: u64 = 230;
const SIFT_COL_UNIT_MAX_ROWS: usize = 74_496;
const ROLL_PIECES: usize = 8;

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

/// C-ABI mirror of `SiftColWindow` (`src/col/f1/am.h`).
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

fn edge_leaf(b: &SiftBound) -> i64 {
    let mut v = i64::MAX;
    let _ = unsafe { sift_bound_comp(b, 0, &mut v) };
    v
}

/// Rust implementation of `maint_seg_key_range`.
///
/// # Safety
/// `seg`, `lo`, `hi`, `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_seg_key_range(
    seg: *mut SiftColSegmentC,
    leaf: c_int,
    lo_out: *mut i64,
    hi_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nsb = unsafe { (*seg).nsb };
        let (mut lo, mut hi) = (i64::MAX, i64::MIN);
        for u in 0..nsb {
            let mut z: SiftCZoneC = unsafe { MaybeUninit::zeroed().assume_init() };
            host_try(|eb| unsafe { sift_rs_cseg_zone(seg, leaf, u, &mut z, eb) })?;
            if z.nvals != 0 {
                lo = lo.min(z.min);
                hi = hi.max(z.max);
            }
        }
        unsafe {
            *lo_out = lo;
            *hi_out = hi;
        }
        Ok(())
    })
}

/// Rust implementation of `maint_key_meets`.
///
/// # Safety
/// `v` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_key_meets(v: *const RewriteViewC, i: c_int) -> bool {
    let vr = unsafe { &*v };
    let n = vr.n.max(0) as usize;
    let ii = i as usize;
    if ii >= n {
        return false;
    }
    let klo_i = unsafe { *vr.klo.add(ii) };
    let khi_i = unsafe { *vr.khi.add(ii) };
    for j in 0..n {
        if j == ii {
            continue;
        }
        let klo_j = unsafe { *vr.klo.add(j) };
        let khi_j = unsafe { *vr.khi.add(j) };
        if klo_i < khi_j && klo_j < khi_i {
            return true;
        }
    }
    false
}

/// Rust implementation of `maint_overlay_set`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_overlay_set(
    key_cut_index: bool,
    cut_leaf: c_int,
    max_wal_size_mb: c_int,
    v: *const RewriteViewC,
    take: *mut bool,
    ev: *mut OverlayEvC,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe {
            *ev = OverlayEvC::default();
            *out_ok = false;
        }
        let vr = unsafe { &*v };
        if vr.nkover > 0 || !key_cut_index {
            return Ok(());
        }
        let n = vr.n.max(0) as usize;
        let part_kb = maint_part_kb.load(Ordering::Relaxed);
        let mut large: u64 = 0;
        for i in 0..n {
            large = large.max(unsafe { (*vr.imm.add(i)).bytes });
        }
        let mut idx: Vec<usize> = Vec::with_capacity(n);
        let mut total_u: usize = 0;
        for i in 0..n {
            let imm = unsafe { &*vr.imm.add(i) };
            let seg = unsafe { *vr.seg.add(i) };
            total_u += unsafe { (*seg).nsb as usize };
            let is_cand = (imm.flags & SIFT_SEG_UNIT) == 0
                && if part_kb > 0 {
                    !unsafe { sift_rs_maint_is_partition(imm) }
                } else {
                    imm.bytes.saturating_mul(2) < large
                };
            if is_cand {
                idx.push(i);
            }
        }
        if idx.len() < 2 {
            return Ok(());
        }
        let wal_bytes = (max_wal_size_mb.max(0) as u64) << 20;
        let mut limit = if part_kb > 0 {
            (part_kb as u64) * 512
        } else {
            large / 2
        }
        .min(wal_bytes / 8);
        let wal_pct = f64::from_bits(sift_col_auto_merge_wal_pct.load(Ordering::Relaxed));
        if wal_pct > 0.0 {
            limit = limit.min(((wal_bytes as f64) * wal_pct / 100.0) as u64);
        }
        idx.sort_by_key(|&i| unsafe { (*vr.imm.add(i)).bytes });
        let mut bytes: u64 = 0;
        let mut ntake = 0usize;
        for &i in &idx {
            let b = unsafe { (*vr.imm.add(i)).bytes };
            if bytes + b >= limit {
                break;
            }
            bytes += b;
            ntake += 1;
        }
        let forced = idx.len() > 4;
        let least = if forced { ntake.min(idx.len() - 3) } else { 2 };
        while ntake > least && bytes * 100 < 200 * unsafe { (*vr.imm.add(idx[ntake - 1])).bytes } {
            ntake -= 1;
            bytes -= unsafe { (*vr.imm.add(idx[ntake])).bytes };
        }
        if ntake < 2
            || (!forced && bytes * 100 < 200 * unsafe { (*vr.imm.add(idx[ntake - 1])).bytes })
        {
            return Ok(());
        }
        let mut sp: Vec<KeySpanC> = Vec::with_capacity(total_u);
        let mut out_ev = OverlayEvC {
            forced,
            ..Default::default()
        };
        for &ii in &idx[..ntake] {
            let imm = unsafe { &*vr.imm.add(ii) };
            let seg = unsafe { *vr.seg.add(ii) };
            unsafe { *take.add(ii) = true };
            out_ev.n += 1;
            out_ev.rows += imm.ndocs;
            let nsb = unsafe { (*seg).nsb };
            out_ev.units += u64::from(nsb);
            for u in 0..nsb {
                let mut z: SiftCZoneC = unsafe { MaybeUninit::zeroed().assume_init() };
                host_try(|eb| unsafe { sift_rs_cseg_zone(seg, cut_leaf, u, &mut z, eb) })?;
                if z.nvals != 0 {
                    sp.push(KeySpanC {
                        lo: z.min,
                        hi: z.max,
                    });
                    out_ev.sum += (z.max as f64) - (z.min as f64) + 1.0;
                }
            }
        }
        if out_ev.n < 2 || sp.is_empty() {
            for i in 0..n {
                unsafe { *take.add(i) = false };
            }
            return Ok(());
        }
        out_ev.cover = unsafe { sift_rs_maint_span_cover(sp.as_mut_ptr(), sp.len() as u64) };
        unsafe {
            *ev = out_ev;
            *out_ok = true;
        }
        Ok(())
    })
}

/// Rust implementation of `maint_pick_big_overlays` core selection over `RewriteView`.
///
/// # Safety
/// `v` and `sel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_pick_big_overlays_view(
    v: *const RewriteViewC,
    sel: *mut SiftSegEntry,
) -> c_int {
    let vr = unsafe { &*v };
    let n = vr.n.max(0) as usize;
    let mut big = vec![false; n];
    for i in 0..n {
        if !unsafe { *vr.kover.add(i) } {
            continue;
        }
        let gi = unsafe { (*vr.imm.add(i)).seg_gen };
        let loi = unsafe { *vr.klo.add(i) };
        let hii = unsafe { *vr.khi.add(i) };
        for j in 0..n {
            if unsafe { *vr.kover.add(j) }
                && unsafe { (*vr.imm.add(j)).seg_gen } < gi
                && loi < unsafe { *vr.khi.add(j) }
                && unsafe { *vr.klo.add(j) } < hii
            {
                big[i] = true;
                break;
            }
        }
    }
    let mut deepest: Option<usize> = None;
    let mut depth = 0usize;
    for i in 0..n {
        if !big[i] {
            continue;
        }
        let loi = unsafe { *vr.klo.add(i) };
        let mut d = 0usize;
        for j in 0..n {
            if big[j] && unsafe { *vr.klo.add(j) } <= loi && loi < unsafe { *vr.khi.add(j) } {
                d += 1;
            }
        }
        if d > depth {
            depth = d;
            deepest = Some(i);
        }
    }
    let mut out_n: c_int = 0;
    if let Some(dp) = deepest
        && depth >= 3
    {
        let lod = unsafe { *vr.klo.add(dp) };
        for j in 0..n {
            if big[j] && unsafe { *vr.klo.add(j) } <= lod && lod < unsafe { *vr.khi.add(j) } {
                unsafe { *sel.add(out_n as usize) = *vr.imm.add(j) };
                out_n += 1;
            }
        }
    }
    out_n
}

/// Rust implementation of `maint_roll_pick`.
///
/// # Safety
/// `v`, `take`, `rs`, `out_ok`, `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_roll_pick(
    v: *const RewriteViewC,
    take: *mut bool,
    rs: *mut RollStepC,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vr = unsafe { &*v };
        let n = vr.n.max(0) as usize;
        let np = vr.np.max(0) as usize;
        let cur_pass = maint_pass_gen.load(Ordering::Relaxed);
        let mut pass = cur_pass;
        let mut all = cur_pass != 0 && PASS_ALL.load(Ordering::Relaxed);
        let mut newest = vec![0u64; np];
        let mut work = vec![false; np];
        for i in 0..n {
            let imm = unsafe { &*vr.imm.add(i) };
            let d = (imm.flags & SIFT_SEG_DIRTY) != 0 || unsafe { *vr.stale.add(i) };
            if cur_pass == 0 {
                pass = pass.max(imm.seg_gen);
            }
            let pi = unsafe { *vr.part.add(i) };
            if cur_pass == 0 && pi < 0 && d {
                all = true;
            }
            if pi >= 0 {
                let pu = pi as usize;
                newest[pu] = newest[pu].max(imm.seg_gen);
                work[pu] |= d;
            }
        }
        let mut at = 0usize;
        while at < np && (newest[at] > pass || !(all || work[at])) {
            at += 1;
        }
        if at == np {
            maint_pass_gen.store(0, Ordering::Relaxed);
            unsafe { *out_ok = false };
            return Ok(());
        }
        let rsr = unsafe { &mut *rs };
        rsr.first = cur_pass == 0;
        PASS_ALL.store(all, Ordering::Relaxed);
        maint_pass_gen.store(pass, Ordering::Relaxed);
        rsr.win.has_lo = at > 0;
        rsr.win.has_hi = at + 1 < np;
        rsr.win.bounded = rsr.bounded.cast_const();
        rsr.win.unit_base = u32::MAX;
        if rsr.win.has_lo {
            rsr.win.lo = unsafe { *vr.lo.add(at) };
        }
        if rsr.win.has_hi {
            rsr.win.hi = unsafe { *vr.lo.add(at + 1) };
        }
        let lo_edge = if rsr.win.has_lo {
            edge_leaf(&rsr.win.lo)
        } else {
            i64::MIN
        };
        let hi_edge = if rsr.win.has_hi {
            edge_leaf(&rsr.win.hi)
        } else {
            i64::MAX
        };
        for i in 0..n {
            let imm = unsafe { &*vr.imm.add(i) };
            let pi = unsafe { *vr.part.add(i) };
            let own = pi == at as c_int;
            let ov = pi < 0;
            let klo = unsafe { *vr.klo.add(i) };
            let khi = unsafe { *vr.khi.add(i) };
            let inw = if klo > khi {
                !rsr.win.has_hi
            } else {
                (!rsr.win.has_lo || khi >= lo_edge) && (!rsr.win.has_hi || klo <= hi_edge)
            };
            let tk = unsafe { *take.add(i) } || own || (ov && inw);
            unsafe { *take.add(i) = tk };
            if own {
                rsr.win.unit_base = rsr.win.unit_base.min(imm.sb_lo);
            }
            if tk {
                let mut lrows = 0u64;
                host_try(|eb| unsafe { sift_rs_cseg_live_rows(*vr.seg.add(i), &mut lrows, eb) })?;
                let live = if imm.ndocs > 0 {
                    (imm.bytes as f64) * (lrows as f64) / (imm.ndocs as f64)
                } else {
                    0.0
                };
                let lo_f = klo as f64;
                let hi_f = (khi as f64) + 1.0;
                if !ov || lo_f >= hi_f {
                    rsr.bytes += live as u64;
                } else {
                    let cl = if rsr.win.has_lo {
                        lo_f.max(lo_edge as f64)
                    } else {
                        lo_f
                    };
                    let ch = if rsr.win.has_hi {
                        hi_f.min(hi_edge as f64)
                    } else {
                        hi_f
                    };
                    rsr.bytes += (live * (ch - cl).max(0.0) / (hi_f - lo_f)) as u64;
                }
            }
        }
        let pbytes = (maint_part_kb.load(Ordering::Relaxed).max(1) as u64) * 1024;
        rsr.parts = ((rsr.bytes + pbytes - 1) / pbytes) as c_int;
        if rsr.win.has_hi {
            let ahead = np - 1 - at;
            let groups = ahead.min(ROLL_PIECES);
            for g in 1..groups {
                let idx_b = at + (g * ahead / groups) + 1;
                rsr.high[rsr.nhigh as usize] = unsafe { *vr.lo.add(idx_b) };
                rsr.nhigh += 1;
            }
        }
        unsafe { *out_ok = true };
        Ok(())
    })
}

/// Rust implementation of `sift_col_mostly_dead`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_mostly_dead(
    index: *mut c_void,
    e: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
    dead_rewrite_pct: c_int,
    out_dead: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ent = unsafe { &*e };
        if (ent.flags & SIFT_SEG_DIRTY) == 0 {
            unsafe { *out_dead = false };
            return Ok(());
        }
        let mut seg: *mut SiftColSegmentC = ptr::null_mut();
        host_try(|eb| unsafe { sift_rs_cseg_open(index, e, mcxt, &mut seg, eb) })?;
        let step = (|| -> Result<bool, SiftError> {
            let mut live = 0u64;
            host_try(|eb| unsafe { sift_rs_cseg_live_rows(seg, &mut live, eb) })?;
            let mut dead = if dead_rewrite_pct != 0 {
                live.saturating_mul(100) < ent.ndocs.saturating_mul((100 - dead_rewrite_pct) as u64)
            } else {
                let rcost =
                    SIFT_COL_REWRITE_ROW + SIFT_COL_REWRITE_BYTE * ent.bytes / ent.ndocs.max(1);
                if live.saturating_mul(2) <= ent.ndocs {
                    true
                } else {
                    let mut bits = vec![0u64; (SIFT_COL_UNIT_MAX_ROWS + 63) / 64];
                    let mut scan = 0u64;
                    let nsb = unsafe { (*seg).nsb };
                    for u in 0..nsb {
                        let mut dirty = false;
                        host_try(|eb| unsafe {
                            sift_rs_cseg_dirty_any(seg, u, 1, &mut dirty, eb)
                        })?;
                        if !dirty {
                            continue;
                        }
                        let nrows = unsafe { (*(*seg).sbdir.add(u as usize)).nrows };
                        host_try(|eb| unsafe { sift_rs_cseg_live(seg, u, bits.as_mut_ptr(), eb) })?;
                        let nw = ((nrows as usize) + 63) / 64;
                        let live_u: u32 = bits.iter().take(nw).map(|w| w.count_ones()).sum();
                        let d = nrows.saturating_sub(live_u);
                        let mut has_net = false;
                        host_try(|eb| unsafe {
                            sift_rs_cseg_net_has(seg, u, d, &mut has_net, eb)
                        })?;
                        if !has_net {
                            scan += (u64::from(d) * SIFT_COL_DEAD_ROW)
                                .min(u64::from(nrows) * SIFT_COL_DEAD_SCAN_ROW);
                        }
                    }
                    scan.saturating_mul(SIFT_COL_DEAD_SCANS) >= live.saturating_mul(rcost)
                }
            };
            if !dead {
                host_try(|eb| unsafe { sift_rs_cseg_stale_ovf(seg, &mut dead, eb) })?;
            }
            Ok(dead)
        })();
        let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
        let d = step?;
        cl?;
        unsafe { *out_dead = d };
        Ok(())
    })
}

/// Rust implementation of `r3_all_part` (checks if all `sel[0..n)` are recorded in partitions).
///
/// # Safety
/// `sel[0..n]`, `ents`, `parts[0..np]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_all_part(
    sel: *const SiftSegEntry,
    n: c_int,
    ents: *const SiftSegEntry,
    parts: *const SiftDirPartC,
    np: c_int,
) -> bool {
    let nu = n.max(0) as usize;
    let mut sg: Vec<u64> = (0..nu).map(|i| unsafe { (*sel.add(i)).seg_gen }).collect();
    sg.sort_unstable();
    let mut found = 0usize;
    for k in 0..(np.max(0) as usize) {
        let pk = unsafe { &*parts.add(k) };
        for e in pk.first..(pk.first + pk.n) {
            let g = unsafe { (*ents.add(e as usize)).seg_gen };
            if sg.binary_search(&g).is_ok() {
                found += 1;
            }
        }
    }
    found == nu
}

/// Rust implementation of `maint_pick_rewrite` core decision over an open `RewriteView`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_pick_rewrite_view(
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
    cut_out: *mut bool,
    paced_out: *mut bool,
    rs: *mut RollStepC,
    nsel_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vr = unsafe { &*v };
        let n = vr.n.max(0) as usize;
        let part_kb = maint_part_kb.load(Ordering::Relaxed);
        let after_build = maint_after_build.load(Ordering::Relaxed);
        let overlay_asked = maint_overlay_asked.load(Ordering::Relaxed);
        let mut take = vec![false; n];
        let mut dp = vec![false; n];
        let mut nover = 0usize;
        let mut over_idx = 0usize;
        let mut worst: Option<usize> = None;
        let mut wsh = 0u64;
        let mut listed = 0u64;
        let mut dirty_over = false;
        let mut work = false;
        let mut cut = keyed && part_kb > 0;
        let mut paced = false;

        for i in 0..n {
            let imm = unsafe { &*vr.imm.add(i) };
            let seg = unsafe { *vr.seg.add(i) };
            let nsb = unsafe { (*seg).nsb };
            let stale_i = unsafe { *vr.stale.add(i) };
            let d = if stale_i {
                nsb
            } else if (imm.flags & SIFT_SEG_DIRTY) != 0 {
                let mut u = 0u32;
                host_try(|eb| unsafe { sift_rs_cseg_net_uncovered(seg, &mut u, eb) })?;
                u
            } else {
                0
            };
            listed += u64::from(nsb);
            if part_kb == 0 {
                take[i] = true;
            } else if keyed {
                work |= (imm.flags & SIFT_SEG_DIRTY) != 0 || stale_i;
                if !unsafe { sift_rs_maint_is_partition(imm) } {
                    nover += 1;
                }
            } else if unsafe { *vr.over.add(i) } {
                nover += 1;
                over_idx = i;
                dirty_over |= d > 0;
            } else if d > 0 {
                dp[i] = true;
                let share = u64::from(d) * 1000 / u64::from(nsb.max(1));
                if share > wsh {
                    worst = Some(i);
                    wsh = share;
                }
            }
        }

        let rsr = unsafe { &mut *rs };
        if keyed {
            if !overlay_asked
                && part_kb > 0
                && !after_build
                && vr.np >= 2
                && (work || maint_pass_gen.load(Ordering::Relaxed) != 0)
            {
                let mut ok = false;
                host_try(|eb| unsafe {
                    sift_rs_maint_roll_pick(v, take.as_mut_ptr(), rs, &mut ok, eb)
                })?;
                rsr.on = ok;
            } else if overlay_asked {
                take.fill(false);
                let mut ev = OverlayEvC::default();
                let mut ok = false;
                host_try(|eb| unsafe {
                    sift_rs_maint_overlay_set(
                        true,
                        cut_leaf,
                        max_wal_size_mb,
                        v,
                        take.as_mut_ptr(),
                        &mut ev,
                        &mut ok,
                        eb,
                    )
                })?;
                if ok {
                    cut = false;
                }
            } else if work {
                take.fill(true);
            } else if part_kb > 0 && !after_build {
                let mut ord: Vec<usize> = (0..n)
                    .filter(|&i| unsafe { sift_rs_maint_key_meets(v, i as c_int) })
                    .collect();
                ord.sort_by(|&a, &b| {
                    let ka = unsafe { *vr.klo.add(a) };
                    let kb = unsafe { *vr.klo.add(b) };
                    ka.cmp(&kb).then_with(|| a.cmp(&b))
                });
                let mut bytes = 0u64;
                let mut taken = 0usize;
                let mut hi = i64::MIN;
                for i in ord {
                    let klo = unsafe { *vr.klo.add(i) };
                    if taken > 0 && (klo >= hi || (taken >= 2 && bytes >= pass_limit)) {
                        break;
                    }
                    take[i] = true;
                    bytes += unsafe { (*vr.imm.add(i)).bytes };
                    taken += 1;
                    hi = hi.max(unsafe { *vr.khi.add(i) });
                }
                paced = taken > 0;
            } else if nover >= 2 {
                take.fill(true);
            }
        } else if nover >= 2 || dirty_over {
            for (i, t) in take.iter_mut().enumerate() {
                *t = unsafe { *vr.over.add(i) };
            }
        } else if nover == 1
            && (listed as f64)
                >= f64::from_bits(sift_col_auto_merge_fragmentation.load(Ordering::Relaxed))
                    * (dir_units as f64)
        {
            for (i, t) in take.iter_mut().enumerate() {
                *t = i == over_idx
                    || dp[i]
                    || unsafe {
                        sift_rs_maint_share_superblock(vr.span.add(i), vr.span.add(over_idx), 0)
                    };
            }
            cut = true;
        } else if let Some(w) = worst {
            take[w] = true;
            cut = true;
        }

        let mut nsel = 0usize;
        let mut refresh = false;
        for (i, &tk) in take.iter().enumerate() {
            if tk {
                unsafe {
                    *rsr.bounded.add(nsel) = *vr.part.add(i) < 0 && rsr.on;
                    *sel.add(nsel) = *vr.imm.add(i);
                }
                nsel += 1;
                refresh |= unsafe { *vr.stale.add(i) };
            }
        }
        if part_kb > 0
            && !keyed
            && nsel > 1
            && !dirty_over
            && !refresh
            && unsafe { sift_rs_maint_merge_settled(index_oid, work_mem_kb, sel, nsel as c_int) }
        {
            nsel = 0;
        }
        if part_kb == 0 && nsel > 1 && nsel == n {
            let mut b = 0u64;
            for i in 0..nsel {
                b += unsafe { (*sel.add(i)).bytes };
            }
            let mut ap =
                unsafe { sift_rs_maint_merge_settled(index_oid, work_mem_kb, sel, nsel as c_int) }
                    || b >= par_bytes;
            for i in 0..n {
                if !ap {
                    break;
                }
                ap = (unsafe { (*vr.imm.add(i)).flags } & SIFT_SEG_DIRTY) == 0;
            }
            if ap && unsafe { sift_rs_maint_spans_apart(vr.span, vr.n, 1) } && !refresh {
                nsel = 0;
            }
        }
        let final_n = if rsr.on {
            nsel
        } else if nsel > 1
            || (nsel == 1 && (((unsafe { (*sel).flags } & SIFT_SEG_DIRTY) != 0) || refresh))
        {
            nsel
        } else {
            0
        };
        unsafe {
            *cut_out = cut;
            *paced_out = paced;
            *nsel_out = final_n as c_int;
        }
        Ok(())
    })
}
