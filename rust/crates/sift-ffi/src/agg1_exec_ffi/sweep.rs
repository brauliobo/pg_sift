//! Live C-ABI exports for `src/agg/sweep.h`, replacing `src/agg/sweep.c` (544 LOC)
//! and `src/agg/sweep_dist.c` (123 LOC).
//!
//! Covers zone-ordered unit planning, overlap peak estimation, binary band search,
//! batch routing into band masks, lead column eligibility, and ordered-distinct
//! eligibility checks in pure Rust.

use crate::agg1_exec_ffi::par_wordsink::SAGG_SRC_ATTR;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_agg_exec::par::exec_helpers::UnitZoneEntry;

use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_exec_f2_ffi::tseries_win::sift_datebin_row;
use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};

use super::abi::{CSiftAggBin, CSiftAggCol, CSiftAggSpec};
use super::{
    SAGG_AVG, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX,
    SAGG_MIN, SAGG_SUM, agg_class_of_oid, int_width_of_oid, vec_int_at, vec_is_valid,
};

const SWEEP_ACTIVE: usize = 64;
const SWEEP_FAR: f64 = 1e30;
const SIFT_PACK_MAX_BYTES: u32 = 12;
const SIFT_PACK_MAX_KEYS: i32 = 12;
pub(crate) const SDB_OK: u32 = 0;

/// C-ABI mirror of `SiftAggSweepLead` (`src/agg/sweep.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggSweepLead {
    pub key: c_int,
    pub agg: c_int,
    pub attno: i16,
    pub _pad0: [u8; 6],
    pub bin: *const u8,
    pub desc: bool,
    pub nulls_first: bool,
    pub _pad1: [u8; 6],
    pub value_rows: f64,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Place {
    tier: u8,
    u: u64,
}

impl Place {
    #[inline]
    fn cmp_place(self, other: Self) -> core::cmp::Ordering {
        self.tier
            .cmp(&other.tier)
            .then_with(|| self.u.cmp(&other.u))
    }

    #[inline]
    fn as_f64(self) -> f64 {
        if self.tier != 1 {
            if self.tier == 0 {
                -SWEEP_FAR
            } else {
                SWEEP_FAR
            }
        } else {
            ((self.u ^ (1u64 << 63)) as i64) as f64
        }
    }
}

#[derive(Copy, Clone, Debug)]
struct SweepUnit {
    ref_idx: u32,
    g: u32,
    rows: u32,
    lrows: u32,
    exact: bool,
    lo: Place,
    dlo: f64,
    dhi: f64,
    llo: f64,
    lhi: f64,
}

#[derive(Copy, Clone, Debug)]
struct Piece {
    lo: f64,
    hi: f64,
    rows: f64,
}

/// Pure Rust zone-sweep planner and band router (`RsSweepPlan`).
#[derive(Debug)]
pub struct RsSweepPlan {
    desc: bool,
    nulls_first: bool,
    units: Vec<SweepUnit>,
    front: Vec<Place>,
    read: usize,
    total_rows: f64,
    inexact_rows: u32,
    band_head: Vec<i32>,
    next_row: [i16; VEC_LEN],
    seen: [u32; VEC_LEN],
}

impl RsSweepPlan {
    #[inline]
    fn value_place(&self, v: i64) -> Place {
        let u = (v as u64) ^ (1u64 << 63);
        Place {
            tier: 1,
            u: if self.desc { !u } else { u },
        }
    }

    #[inline]
    fn null_place(&self) -> Place {
        Place {
            tier: if self.nulls_first { 0 } else { 2 },
            u: 0,
        }
    }

    #[inline]
    fn band_of(&self, p: Place) -> usize {
        let mut lo = self.read;
        let mut hi = self.units.len() - 1;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if p.cmp_place(self.front[mid]) == core::cmp::Ordering::Less {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        lo
    }
}

unsafe fn lead_value(bin: *const u8, v: i64) -> Option<i64> {
    if bin.is_null() {
        return Some(v);
    }
    // SAFETY: `bin` points to a valid `SiftAggBin`.
    let b = unsafe { &*bin.cast::<CSiftAggBin>() };
    let mut out = v;
    // SAFETY: calls pure Rust `sift_datebin_row`.
    if unsafe { sift_datebin_row(v, b.origin, b.stride_us, &mut out) } == SDB_OK {
        Some(out)
    } else {
        None
    }
}

fn places_of(desc: bool, a: i64, b: i64) -> (Place, f64, f64) {
    let ua = (a as u64) ^ (1u64 << 63);
    let ub = (b as u64) ^ (1u64 << 63);
    let pa = Place {
        tier: 1,
        u: if desc { !ua } else { ua },
    };
    let pb = Place {
        tier: 1,
        u: if desc { !ub } else { ub },
    };
    let lo = if pa.cmp_place(pb) != core::cmp::Ordering::Greater {
        pa
    } else {
        pb
    };
    let da = pa.as_f64();
    let db = pb.as_f64();
    (lo, da.min(db), da.max(db))
}

fn sweep_pays(units: &mut [SweepUnit]) -> bool {
    let mut zoned = 0u32;
    let mut total = 0.0f64;
    for u in units.iter() {
        if u.exact && (u.rows + u.lrows) > 0 {
            zoned += 1;
        }
        total += f64::from(u.rows + u.lrows);
    }
    if zoned < 2 {
        return false;
    }
    let mut lo = SWEEP_FAR;
    let mut hi = -SWEEP_FAR;
    for u in units.iter() {
        if u.exact && u.rows > 0 {
            lo = lo.min(u.dlo);
            hi = hi.max(u.dhi);
        }
    }
    if lo <= hi {
        for u in units.iter_mut() {
            if !u.exact {
                u.dlo = lo;
                u.dhi = hi;
            }
        }
    }
    let mut act = [Piece {
        lo: 0.0,
        hi: 0.0,
        rows: 0.0,
    }; SWEEP_ACTIVE];
    let mut na = 0usize;
    let mut held = 0.0f64;
    let mut peak = 0.0f64;
    for i in 0..units.len() {
        let front = if i + 1 < units.len() {
            units[i + 1].lo.as_f64()
        } else {
            SWEEP_FAR
        };
        peak = peak.max(held + f64::from(units[i].rows + units[i].lrows));
        if na + 2 > SWEEP_ACTIVE {
            return false;
        }
        act[na] = Piece {
            lo: units[i].dlo,
            hi: units[i].dhi,
            rows: f64::from(units[i].rows),
        };
        na += 1;
        if units[i].lrows > 0 {
            act[na] = Piece {
                lo: units[i].llo,
                hi: units[i].lhi,
                rows: f64::from(units[i].lrows),
            };
            na += 1;
        }
        held = 0.0;
        let mut k = 0usize;
        for a in 0..na {
            let e = act[a];
            if e.hi < front {
                continue;
            }
            let frac = if front <= e.lo {
                1.0
            } else {
                (e.hi - front) / (e.hi - e.lo)
            };
            held += e.rows * frac;
            act[k] = e;
            k += 1;
        }
        na = k;
    }
    peak * 2.0 <= total
}

unsafe fn wide_sweep_key(spec: *const u8) -> bool {
    // SAFETY: `spec` points to a valid `SiftAggSpec`.
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    if sp.nkeys > SIFT_PACK_MAX_KEYS {
        return true;
    }
    let mut bytes = 0u32;
    for i in 0..(sp.nkeys as usize) {
        // SAFETY: `sp.key` covers `sp.nkeys` entries.
        let t = unsafe { (*sp.key.add(i)).typid };
        let w = u32::from(int_width_of_oid(t));
        if w == 0 {
            return true;
        }
        bytes += w;
    }
    bytes > SIFT_PACK_MAX_BYTES
}

/// Builds a `RsSweepPlan` from parallel plan refs and per-granule zones (`sift_rs_sweep_plan_new`).
/// Returns null when the sweep does not pay.
///
/// # Safety
/// All pointers must cover their respective counts.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_sweep_plan_new(
    spec_raw: *const c_void,
    lead_raw: *const CSiftAggSweepLead,
    zones: *const UnitZoneEntry,
    unit_refs: *const u32,
    unit_gs: *const u32,
    n: u32,
    hash_budget: u64,
) -> *mut c_void {
    if n < 2 {
        return ptr::null_mut();
    }
    // SAFETY: `lead_raw` is valid.
    let lead = unsafe { &*lead_raw };
    let n_u = n as usize;
    let mut units = Vec::with_capacity(n_u);
    let mut total_rows = 0.0f64;
    let mut most = 0u32;
    let mut inexact_units = 0u32;
    let mut inexact_rows = 0u64;
    let null_p = Place {
        tier: if lead.nulls_first { 0 } else { 2 },
        u: 0,
    };

    for i in 0..n_u {
        // SAFETY: `zones`, `unit_refs`, `unit_gs` cover `n`.
        let z = unsafe { &*zones.add(i) };
        // SAFETY: reads `unit_refs[i]` and `unit_gs[i]`.
        let r = unsafe { *unit_refs.add(i) };
        // SAFETY: reads `unit_gs[i]`.
        let g = unsafe { *unit_gs.add(i) };
        let nnull = z.nnull.min(z.rows - z.loose.min(z.rows));
        let mut u = SweepUnit {
            ref_idx: r,
            g,
            rows: z.rows,
            lrows: 0,
            exact: false,
            lo: Place { tier: 0, u: 0 },
            dlo: -SWEEP_FAR,
            dhi: SWEEP_FAR,
            llo: 0.0,
            lhi: 0.0,
        };
        if z.exact {
            let ab = if !z.vals {
                Some((0, 0))
            } else {
                // SAFETY: converts zone min via `lead.bin`.
                let lo_v = unsafe { lead_value(lead.bin, z.min) };
                // SAFETY: converts zone max via `lead.bin`.
                let hi_v = unsafe { lead_value(lead.bin, z.max) };
                lo_v.zip(hi_v)
            };
            let lab = if z.loose == 0 {
                Some((0, 0))
            } else {
                // SAFETY: converts loose zone min via `lead.bin`.
                let lo_v = unsafe { lead_value(lead.bin, z.lmin) };
                // SAFETY: converts loose zone max via `lead.bin`.
                let hi_v = unsafe { lead_value(lead.bin, z.lmax) };
                lo_v.zip(hi_v)
            };
            if let (Some((a, b)), Some((la, lb))) = (ab, lab) {
                u.exact = true;
                u.rows = z.rows - nnull - z.loose;
                u.lrows = z.loose;
                u.lo = null_p;
                u.dlo = null_p.as_f64();
                u.dhi = u.dlo;
                if z.vals {
                    let (lo, dlo, dhi) = places_of(lead.desc, a, b);
                    u.lo = lo;
                    u.dlo = dlo;
                    u.dhi = dhi;
                }
                if z.loose > 0 {
                    let (llo_p, llo, lhi) = places_of(lead.desc, la, lb);
                    u.llo = llo;
                    u.lhi = lhi;
                    if !z.vals || llo_p.cmp_place(u.lo) == core::cmp::Ordering::Less {
                        u.lo = llo_p;
                    }
                }
                if nnull > 0 && lead.nulls_first {
                    u.lo = null_p;
                }
            }
        }
        total_rows += f64::from(z.rows);
        most = most.max(z.rows);
        if !u.exact {
            inexact_units += 1;
            inexact_rows += u64::from(u.rows) + u64::from(u.lrows);
        }
        units.push(u);
    }

    if lead.value_rows > f64::from(most) {
        return ptr::null_mut();
    }
    let inexact_clamped = inexact_rows.min(u64::from(u32::MAX)) as u32;
    // SAFETY: reads `spec->key`.
    let min_band = if unsafe { wide_sweep_key(spec_raw.cast()) } {
        16_384u64
    } else {
        4_096u64
    };
    if inexact_units > 0 && u64::from(n.min(inexact_clamped)) * min_band > hash_budget {
        return ptr::null_mut();
    }
    units.sort_by(|x, y| {
        x.lo.cmp_place(y.lo)
            .then_with(|| x.ref_idx.cmp(&y.ref_idx))
            .then_with(|| x.g.cmp(&y.g))
    });
    if !sweep_pays(&mut units) {
        return ptr::null_mut();
    }
    let mut front = Vec::with_capacity(n_u);
    for i in 0..(n_u - 1) {
        front.push(units[i + 1].lo);
    }
    front.push(Place { tier: 3, u: 0 });
    Box::into_raw(Box::new(RsSweepPlan {
        desc: lead.desc,
        nulls_first: lead.nulls_first,
        units,
        front,
        read: 0,
        total_rows,
        inexact_rows: inexact_clamped,
        band_head: vec![-1i32; n_u],
        next_row: [-1i16; VEC_LEN],
        seen: [0u32; VEC_LEN],
    }))
    .cast()
}

/// Drops a `RsSweepPlan` handle (`sift_rs_sweep_plan_drop`).
///
/// # Safety
/// `p` must be null or returned by `sift_rs_sweep_plan_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sweep_plan_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<RsSweepPlan>()) });
    }
}

/// Partitions active rows of `bs` by lead value into per-band sub-selection masks
/// (`sift_rs_sweep_route_batch`). Returns the number of distinct touched bands.
///
/// # Safety
/// `p`, `bs`, `v`, `bands_out`, `masks_out` (`VEC_LEN * VEC_WORDS`), and `counts_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sweep_route_batch(
    p: *mut c_void,
    bs: *const CSiftBatchSel,
    v: *const CSiftVec,
    bands_out: *mut u32,
    masks_out: *mut u64,
    counts_out: *mut u16,
) -> u32 {
    // SAFETY: `p`, `bs`, `v` are valid.
    let plan = unsafe { &mut *p.cast::<RsSweepPlan>() };
    // SAFETY: `bs` and `v` are valid.
    let sel = unsafe { &*bs };
    // SAFETY: `v` is valid.
    let vec = unsafe { &*v };
    let mut n_seen = 0usize;
    let n_words = usize::from(sel.n_raw).div_ceil(64);
    for w in 0..n_words {
        let mut bits = sel.mask[w];
        if w + 1 == n_words && (sel.n_raw & 63) != 0 {
            bits &= (1u64 << (sel.n_raw & 63)) - 1;
        }
        while bits != 0 {
            let r = (w << 6) + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            // SAFETY: checks validity and reads integer lead value at `r`.
            let pl = if unsafe { vec_is_valid(vec, r) } {
                // SAFETY: reads integer value at `r`.
                plan.value_place(unsafe { vec_int_at(vec, r) })
            } else {
                plan.null_place()
            };
            let b = plan.band_of(pl);
            if plan.band_head[b] < 0 {
                plan.seen[n_seen] = b as u32;
                n_seen += 1;
            }
            plan.next_row[r] = plan.band_head[b] as i16;
            plan.band_head[b] = r as i32;
        }
    }
    for i in 0..n_seen {
        let b = plan.seen[i] as usize;
        let mut cur = plan.band_head[b];
        plan.band_head[b] = -1;
        // SAFETY: `masks_out + i * VEC_WORDS` has `VEC_WORDS` writable `u64`s.
        let m_ptr = unsafe { masks_out.add(i * VEC_WORDS) };
        // SAFETY: zeroes sub-batch mask.
        unsafe { ptr::write_bytes(m_ptr, 0, VEC_WORDS) };
        let mut cnt = 0u16;
        while cur >= 0 {
            let cu = cur as usize;
            // SAFETY: sets bit `cu` in mask.
            unsafe { *m_ptr.add(cu >> 6) |= 1u64 << (cu & 63) };
            cnt += 1;
            cur = i32::from(plan.next_row[cu]);
        }
        // SAFETY: writes `bands_out[i]` and `counts_out[i]`.
        unsafe {
            *bands_out.add(i) = b as u32;
            *counts_out.add(i) = cnt;
        }
    }
    n_seen as u32
}

/// Returns the next unit `(ref_idx, granule)` and advances `read` (`sift_rs_sweep_next_unit`).
///
/// # Safety
/// `p`, `ref_out`, and `g_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sweep_next_unit(
    p: *mut c_void,
    ref_out: *mut u32,
    g_out: *mut u32,
) -> bool {
    // SAFETY: `p` is valid.
    let plan = unsafe { &mut *p.cast::<RsSweepPlan>() };
    if plan.read >= plan.units.len() {
        return false;
    }
    let u = plan.units[plan.read];
    // SAFETY: `ref_out` and `g_out` are writable.
    unsafe {
        *ref_out = u.ref_idx;
        *g_out = u.g;
    }
    true
}

/// Marks the current unit as read (`sift_rs_sweep_advance_read`).
///
/// # Safety
/// `p` must be a valid `RsSweepPlan` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sweep_advance_read(p: *mut c_void) {
    // SAFETY: `p` is valid.
    unsafe { (*p.cast::<RsSweepPlan>()).read += 1 };
}

/// Queries sweep plan metadata and band budget inputs (`sift_rs_sweep_band_meta`).
///
/// # Safety
/// `p`, `est_open_out`, and `groups_est_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sweep_band_meta(
    p: *const c_void,
    b: u32,
    emit: u32,
    spec_groups_est: u32,
    est_open_out: *mut u32,
    groups_est_out: *mut u32,
) {
    // SAFETY: `p` is valid.
    let plan = unsafe { &*p.cast::<RsSweepPlan>() };
    let bu = b as usize;
    let n = plan.units.len() as u32;
    let rem = n - emit;
    let est_open = if bu == plan.read {
        1
    } else if plan.inexact_rows > 0 && plan.read < plan.units.len() && !plan.units[plan.read].exact
    {
        rem.min(plan.inexact_rows)
    } else {
        1
    };
    let groups_est = if bu == plan.read && plan.units[bu].exact {
        (spec_groups_est / n.max(1)).min(plan.units[bu].rows + plan.units[bu].lrows)
    } else {
        0
    };
    // SAFETY: outputs are writable.
    unsafe {
        *est_open_out = est_open;
        *groups_est_out = groups_est;
    }
}

/// Returns total units / read count / total rows (`sift_rs_sweep_info`).
///
/// # Safety
/// `p`, `n_out`, `read_out`, and `rows_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sweep_info(
    p: *const c_void,
    n_out: *mut u32,
    read_out: *mut u32,
    rows_out: *mut f64,
) {
    // SAFETY: `p` is valid.
    let plan = unsafe { &*p.cast::<RsSweepPlan>() };
    // SAFETY: outputs are writable.
    unsafe {
        if !n_out.is_null() {
            *n_out = plan.units.len() as u32;
        }
        if !read_out.is_null() {
            *read_out = plan.read as u32;
        }
        if !rows_out.is_null() {
            *rows_out = plan.total_rows;
        }
    }
}

/// Checks if a column is an eligible integer/binned sweep lead (`sift_agg_sweep_lead_col`).
///
/// # Safety
/// `spec_raw`, `c_raw`, and `lead_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sweep_lead_col(
    spec_raw: *const c_void,
    c_raw: *const c_void,
    key: c_int,
    lead_out: *mut CSiftAggSweepLead,
) -> bool {
    // SAFETY: caller guarantees `spec_raw` and `c_raw` point to valid structs.
    let (spec, c) = unsafe {
        (
            &*spec_raw.cast::<CSiftAggSpec>(),
            &*c_raw.cast::<CSiftAggCol>(),
        )
    };
    let cls = agg_class_of_oid(c.typid);
    if c.src != SAGG_SRC_ATTR
        || c.attno <= 0
        || c.jleaf != 0
        || c.jmember != 0
        || c.derive != 0
        || c.scale != 0
        || (cls != SAGG_C_I32 && cls != SAGG_C_I64)
    {
        return false;
    }
    let mut lead = CSiftAggSweepLead {
        key,
        agg: -1,
        attno: c.attno as i16,
        _pad0: [0; 6],
        bin: ptr::null(),
        desc: false,
        nulls_first: false,
        _pad1: [0; 6],
        value_rows: 0.0,
    };
    if key >= 0 {
        for b in &spec.bin[..(spec.nbins as usize)] {
            if b.key == key {
                if b.status != SDB_OK || b.date_source {
                    return false;
                }
                lead.bin = ptr::from_ref(b).cast();
            }
        }
    }
    // SAFETY: `lead_out` is writable.
    unsafe { *lead_out = lead };
    true
}

/// Finds the single COUNT(DISTINCT) integer aggregate eligible for ordered-distinct sweep
/// (`sift_rs_sweep_dist_agg`). Returns `-1` when ineligible.
///
/// # Safety
/// `spec_raw` must be a valid `SiftAggSpec *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sweep_dist_agg(
    spec_raw: *const c_void,
    has_ext: bool,
    par_strategy: c_int,
    any_generic_key: bool,
) -> c_int {
    // SAFETY: caller guarantees `spec_raw` points to a valid `SiftAggSpec`.
    let spec = unsafe { &*spec_raw.cast::<CSiftAggSpec>() };
    let ok = spec.nsets == 0
        && !has_ext
        && spec.nparts == 0
        && spec.topk == 0
        && !spec.rows
        && spec.text_indexoid == 0
        && par_strategy == 0
        && !any_generic_key;
    if !ok {
        return -1;
    }
    let nkeys = spec.nkeys as usize;
    for i in 0..nkeys {
        // SAFETY: `spec.key` covers `nkeys` entries.
        let cls = agg_class_of_oid(unsafe { (*spec.key.add(i)).typid });
        if cls != SAGG_C_I32 && cls != SAGG_C_I64 {
            return -1;
        }
    }
    let naggs = spec.naggs as usize;
    let mut found = -1i32;
    for j in 0..naggs {
        // SAFETY: `spec.agg` covers `naggs` entries.
        let a = unsafe { &*spec.agg.add(j) };
        if a.kind == SAGG_COUNT_DISTINCT && a.nxcols == 0 && found < 0 {
            found = j as i32;
        } else {
            let oe = match a.kind {
                SAGG_COUNT_STAR | SAGG_COUNT => true,
                SAGG_SUM | SAGG_AVG | SAGG_MIN | SAGG_MAX => {
                    let cls = agg_class_of_oid(a.arg.typid);
                    (cls == SAGG_C_I32 || cls == SAGG_C_I64) && a.arg.derive == 0
                }
                _ => false,
            };
            if !oe {
                return -1;
            }
        }
    }
    found
}
