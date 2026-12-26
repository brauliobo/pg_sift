//! Pure-Rust preagg test oracle replacing ~540 LOC of oracle/tally logic
//! previously in `src/host_pg/f2_preagg_pg_test.c` (`#[cfg(feature = "testing")]`).

use crate::f2::preagg::pdl_pg::test_sql::sift_host_test_nan_add;
use crate::f2::preagg::pdl_pg::test_sql::sift_pag_date_month_rs;
#[inline]
unsafe fn sift_part_open(rel: *mut c_void, blk: u32, gen_val: u64, pid: u32) -> *mut CPart {
    unsafe { (crate::r3_f2_gp_ffi::f2_part_ffi::sift_part_open(rel, blk, gen_val, pid)).cast() }
}
#[inline]
unsafe fn sift_dv_read(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    pid: u32,
    grows: *const u16,
) -> *mut CDv {
    unsafe {
        crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_read(rel, desc.cast(), pid, grows).cast()
    }
}
#[inline]
unsafe fn f2t_dir_rows(rel: *mut c_void, p: *const CPart) -> *mut u16 {
    unsafe { crate::f2d_storage_ffi::test_sql::common_capi::f2t_dir_rows(rel, p.cast()) }
}
use crate::f2::preagg::inline_compat::excl_union_u16 as sift_excl_union_u16;
use crate::f2d_storage_ffi::granule_codes_ffi::sift_granule_part_dict;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::{
    SIFT_GRANULE_ROWS, SIFT_PART_EXT_PREAGG, SIFT_PCUBE_ELEMENTS, SIFT_PDIM_DICT32,
    SIFT_PDIM_NULLFLAG,
};
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::f2_derived_compact_ffi::preagg_types::{
    SiftPreaggCubeDesc, SiftPreaggDistRef, SiftPreaggGroupHdr, SiftPreaggMeasure,
};
use crate::f2_derived_compact_ffi::{SiftPartBuf, SiftPartDesc, host_alloc_bytes};
use crate::r3_f2_pc_ffi::preagg_v2_wire::{CPreaggGran, CPreaggPart};

use super::super::delta::SiftPreaggReadsC;
use super::super::ops::SiftPartDictC;
use super::abi::{CDv, CDvGran, CGranuleView, CPart, CStrCell};
use super::am_bridge::sift_preagg_dist_values;
use super::delta_merge::sift_preagg_v2_subtract;
use super::engine_v2::{sift_preagg_dist_read, sift_preagg_gran_read, sift_preagg_part_open};

use crate::f2::preagg::common::SIFT_DICT_KIND_STR;
use crate::f2::preagg::common::SIFT_PAG_NBINS;
use crate::f2::preagg::common::SIFT_PDIM_MONTH;
use crate::f2::preagg::common::SIFT_PMEAS_F4;
const SIFT_PAG_DIST_LIST_MAX: c_int = 64;
const SIFT_PDIST_MODE_MASK: u8 = 0x0F;
const SIFT_PDIST_EMPTY: u8 = 0;
const SIFT_PDIST_OVERFLOW: u8 = 4;
const SIFT_PM_HAS_NAN: u32 = 1 << 0;
const SIFT_PM_HAS_PINF: u32 = 1 << 1;
const SIFT_PM_HAS_NINF: u32 = 1 << 2;
const SIFT_PM_HAS_NONNAN: u32 = 1 << 6;
const SIFT_GDESC_PREAGG_SKIP: u16 = 1 << 5;
const SIFT_PREAGG_DEAD_MAX: u32 = 1228;
const SIFT_PREAGG_DEAD_PCT: u32 = 15;
const SIFT_PREAGG_SPARSE_PRED_MAX: u16 = 128;
use crate::f2::preagg::common::SIFT_PREAGG_MAX_DIMS;
use crate::f2::preagg::common::SIFT_PREAGG_MAX_DIST;
use crate::f2::preagg::common::SIFT_PREAGG_MAX_MEAS;
const ORACLE_MAX_GROUPS: usize = 8192;

#[inline]
const fn sift_preagg_excl_ok(nrows: u32, nexcl: u32, ndead: u32, n_is_null_preds: u32) -> bool {
    let cap = if ndead == 0 && n_is_null_preds == 1 {
        SIFT_PREAGG_SPARSE_PRED_MAX as u32
    } else {
        SIFT_PREAGG_DEAD_MAX
    };
    let pct = nrows * SIFT_PREAGG_DEAD_PCT / 100;
    nexcl <= if cap < pct { cap } else { pct }
}

#[inline]
const fn sift_preagg_delta_ok(nrows: u32, ndead: u32) -> bool {
    sift_preagg_excl_ok(nrows, ndead, ndead, 0)
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CCheckTally {
    pub parts: c_int,
    pub with_preagg: c_int,
    pub cubes: c_int,
    pub granules: c_int,
    pub skipped: c_int,
    pub _pad0: u32,
    pub cells: i64,
    pub mismatched: c_int,
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CPreaggTally {
    pub granules: c_int,
    pub with_dead: c_int,
    pub corrected: c_int,
    pub rescanned: c_int,
    pub mismatched: c_int,
    pub _pad0: u32,
    pub dead: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CPreaggIndexArg {
    pub tally: CPreaggTally,
    pub nparts: c_int,
    pub dim: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CExclTally {
    pub granules: c_int,
    pub with_excl: c_int,
    pub corrected: c_int,
    pub rescanned: c_int,
    pub mismatched: c_int,
    pub naive_mismatched: c_int,
    pub dead: i64,
    pub not_null: i64,
    pub overlap: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CPreaggExclArg {
    pub tally: CExclTally,
    pub dim: c_int,
    pub nullcol: c_int,
}

#[derive(Copy, Clone, Default)]
struct OMeas {
    cnt: u64,
    sum_lo: u64,
    sum_hi: i64,
    mn: i64,
    mx: i64,
    fsum: f64,
    fmin: f64,
    fmax: f64,
    nanv: f64,
    pinf: bool,
    ninf: bool,
    nonnan: bool,
}

#[derive(Copy, Clone)]
struct OGrp {
    mask: u16,
    key: [i64; SIFT_PREAGG_MAX_DIMS],
    rows: u64,
    m: [OMeas; SIFT_PREAGG_MAX_MEAS],
    dv: [*mut i64; SIFT_PREAGG_MAX_DIST],
    nd: [c_int; SIFT_PREAGG_MAX_DIST],
}

struct OracleCols {
    nr: c_int,
    dim: [*mut i64; SIFT_PREAGG_MAX_DIMS],
    dnull: [*mut bool; SIFT_PREAGG_MAX_DIMS],
    ival: [*mut i64; SIFT_PREAGG_MAX_MEAS],
    fval: [*mut f64; SIFT_PREAGG_MAX_MEAS],
    mnull: [*mut bool; SIFT_PREAGG_MAX_MEAS],
    dist: [*mut i64; SIFT_PREAGG_MAX_DIST],
    distnull: [*mut bool; SIFT_PREAGG_MAX_DIST],
}

use super::exec_read::sift_granule_open_part;

#[inline]
unsafe fn sift_granule_nonnull_rows(
    v: *const CGranuleView,
    col: c_int,
    out: *mut u16,
    cap: u16,
) -> u16 {
    unsafe { crate::col::gran::tramps_b::sift_granule_nonnull_rows(v.cast(), col, out, cap) }
}

#[inline]
unsafe fn sift_part_read_nonnull_rows(
    rel: *mut c_void,
    p: *const CPart,
    gd: *const CSiftGranuleDesc,
    col: c_int,
    out: *mut u16,
    cap: u16,
) -> u16 {
    unsafe {
        crate::col::gran::tramps_b::sift_part_read_nonnull_rows(
            rel,
            p.cast(),
            gd.cast(),
            col,
            out,
            cap,
        )
    }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_part_granule_dir(rel: *mut c_void, part: *const c_void) -> *const CSiftGranuleDesc {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_part_granule_dir(rel, part.cast_mut().cast()) }.cast()
}
#[allow(dead_code)]
#[inline]
unsafe fn sift_part_read_granule(
    rel: *mut c_void,
    part: *const CPart,
    g: u32,
    gd: *mut CSiftGranuleDesc,
) -> *mut c_char {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_part_read_granule(rel, part.cast(), g, gd.cast()) }
}
#[allow(dead_code)]
#[inline]
unsafe fn sift_granule_chunk_len(v: *const CGranuleView, leaf: c_int) -> c_int {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_granule_chunk_len(v.cast(), leaf) }
}
#[allow(dead_code)]
#[inline]
unsafe fn sift_granule_ints(v: *const CGranuleView, leaf: c_int, out: *mut i64, isnull: *mut bool) {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_granule_ints(v.cast(), leaf, out, isnull) }
}
#[allow(dead_code)]
#[inline]
unsafe fn sift_granule_f8(v: *const CGranuleView, leaf: c_int, out: *mut f64, isnull: *mut bool) {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_granule_f8(v.cast(), leaf, out, isnull) }
}
#[allow(dead_code)]
#[inline]
unsafe fn sift_granule_strs(v: *const CGranuleView, leaf: c_int, out: *mut CStrCell) {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_granule_strs(v.cast(), leaf, out.cast()) }
}

#[inline]
pub(super) fn all_reads() -> SiftPreaggReadsC {
    SiftPreaggReadsC {
        meas: u32::MAX,
        minmax: u32::MAX,
        float_sum: 0,
        dist: 0,
        per_fact: false,
        sketches: true,
        _pad0: [0; 6],
        cell_dict: ptr::null(),
        prior_patch: ptr::null(),
        peak_bytes: ptr::null_mut(),
    }
}

#[inline]
pub(super) fn pag_cell_size(cd: &SiftPreaggCubeDesc) -> usize {
    let nb = if cd.bin_meas != 0 {
        SIFT_PAG_NBINS + 1
    } else {
        1
    };
    let base = size_of::<SiftPreaggGroupHdr>()
        + usize::from(cd.nmeasures) * size_of::<SiftPreaggMeasure>()
        + usize::from(cd.ndistinct) * nb * size_of::<SiftPreaggDistRef>();
    (base + 7) & !7
}

#[inline]
unsafe fn pag_group(
    cd: &SiftPreaggCubeDesc,
    cells: *const c_void,
    c: u32,
) -> *const SiftPreaggGroupHdr {
    // SAFETY: cell stride is `pag_cell_size(cd)`.
    unsafe {
        cells
            .cast::<u8>()
            .add((c as usize) * pag_cell_size(cd))
            .cast()
    }
}

#[inline]
unsafe fn pag_measure(gh: *const SiftPreaggGroupHdr, m: usize) -> *const SiftPreaggMeasure {
    // SAFETY: measures immediately follow `SiftPreaggGroupHdr`.
    unsafe { gh.add(1).cast::<SiftPreaggMeasure>().add(m) }
}

#[inline]
unsafe fn pag_dist_ref(
    cd: &SiftPreaggCubeDesc,
    gh: *const SiftPreaggGroupHdr,
    d: usize,
    b: usize,
) -> *const SiftPreaggDistRef {
    let nb = if cd.bin_meas != 0 {
        SIFT_PAG_NBINS + 1
    } else {
        1
    };
    // SAFETY: dist refs follow measures.
    unsafe {
        gh.add(1)
            .cast::<SiftPreaggMeasure>()
            .add(usize::from(cd.nmeasures))
            .cast::<SiftPreaggDistRef>()
            .add(d * nb + b)
    }
}

#[inline]
fn sum_add_i128(lo: &mut u64, hi: &mut i64, x: i64) {
    let s = ((i128::from(*hi) << 64) | i128::from(*lo)).wrapping_add(i128::from(x));
    *lo = s as u64;
    *hi = (s >> 64) as i64;
}

unsafe fn dict_code(pd: *const SiftPartDictC, p: *const c_char, len: u32) -> i64 {
    // SAFETY: `pd` is a valid part dict.
    unsafe {
        for c in 0..((*pd).n as usize) {
            let o0 = *(*pd).off.add(c);
            let o1 = *(*pd).off.add(c + 1);
            if o1 - o0 == len {
                let s = core::slice::from_raw_parts(
                    (*pd).bytes.cast::<u8>().add(o0 as usize),
                    len as usize,
                );
                let q = core::slice::from_raw_parts(p.cast::<u8>(), len as usize);
                if s == q {
                    return c as i64;
                }
            }
        }
        -1
    }
}

unsafe fn oracle_ints(
    v: *const CGranuleView,
    leaf: c_int,
    is_dict: bool,
    nr: c_int,
    out: &mut *mut i64,
    isnull: &mut *mut bool,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let n = sift_granule_chunk_len(v, leaf);
        let cn = nr.max(n).max(1) as usize;
        *out = host_alloc_bytes(cn * size_of::<i64>(), true).cast();
        *isnull = host_alloc_bytes(cn, true).cast();
        if !is_dict {
            sift_granule_ints(v, leaf, *out, *isnull);
        } else {
            let sc = host_alloc_bytes(cn * size_of::<CStrCell>(), true).cast::<CStrCell>();
            let pd =
                sift_granule_part_dict(v.cast(), leaf, SIFT_DICT_KIND_STR).cast::<SiftPartDictC>();
            sift_granule_strs(v, leaf, sc);
            for r in 0..(n as usize) {
                let cell = &*sc.add(r);
                *(*isnull).add(r) = cell.isnull;
                *(*out).add(r) = if cell.isnull {
                    0
                } else {
                    dict_code(pd, cell.p, cell.len)
                };
            }
        }
    }
}

unsafe fn oracle_read(cd: &SiftPreaggCubeDesc, v: *const CGranuleView, oc: &mut OracleCols) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let nr = oc.nr;
        for d in 0..usize::from(cd.ndims) {
            let dk = cd.dim_kind[d];
            oracle_ints(
                v,
                c_int::from(cd.dim_leaf[d]),
                dk == SIFT_PDIM_DICT32,
                nr,
                &mut oc.dim[d],
                &mut oc.dnull[d],
            );
            if dk == SIFT_PDIM_NULLFLAG {
                for r in 0..(nr as usize) {
                    *oc.dim[d].add(r) = i64::from(!*oc.dnull[d].add(r));
                    *oc.dnull[d].add(r) = false;
                }
            } else if dk == SIFT_PDIM_MONTH {
                for r in 0..(nr as usize) {
                    if !*oc.dnull[d].add(r) {
                        let dv = *oc.dim[d].add(r) as i32;
                        *oc.dim[d].add(r) = i64::from(sift_pag_date_month_rs(dv));
                    }
                }
            }
        }
        for m in 0..usize::from(cd.nmeasures) {
            let leaf = c_int::from(cd.meas_leaf[m]);
            let cn = nr.max(sift_granule_chunk_len(v, leaf)).max(1) as usize;
            oc.mnull[m] = host_alloc_bytes(cn, true).cast();
            if cd.meas_kind[m] >= SIFT_PMEAS_F4 {
                oc.fval[m] = host_alloc_bytes(cn * size_of::<f64>(), true).cast();
                sift_granule_f8(v, leaf, oc.fval[m], oc.mnull[m]);
            } else {
                oc.ival[m] = host_alloc_bytes(cn * size_of::<i64>(), true).cast();
                sift_granule_ints(v, leaf, oc.ival[m], oc.mnull[m]);
            }
        }
        for d in 0..usize::from(cd.ndistinct) {
            let leaf = c_int::from(cd.dist_leaf[d]);
            let is_d = !sift_granule_part_dict(v.cast(), leaf, SIFT_DICT_KIND_STR).is_null();
            oracle_ints(v, leaf, is_d, nr, &mut oc.dist[d], &mut oc.distnull[d]);
        }
    }
}

unsafe fn omeas_add(a: &mut OMeas, cd: &SiftPreaggCubeDesc, m: usize, oc: &OracleCols, r: usize) {
    // SAFETY: arrays cover `oc.nr`.
    unsafe {
        if *oc.mnull[m].add(r) {
            return;
        }
        a.cnt += 1;
        if cd.meas_kind[m] < SIFT_PMEAS_F4 {
            let x = *oc.ival[m].add(r);
            if a.cnt == 1 {
                a.mn = x;
                a.mx = x;
            } else {
                if x < a.mn {
                    a.mn = x;
                }
                if x > a.mx {
                    a.mx = x;
                }
            }
            sum_add_i128(&mut a.sum_lo, &mut a.sum_hi, x);
            return;
        }
        let x = *oc.fval[m].add(r);
        if x.is_nan() || a.nanv.is_nan() {
            a.nanv = if a.cnt == 1 {
                x
            } else {
                sift_host_test_nan_add(
                    cd.meas_kind[m] == SIFT_PMEAS_F4,
                    if a.nanv.is_nan() { a.nanv } else { 0.0 },
                    x,
                )
            };
        }
        if x.is_nan() {
            return;
        }
        a.pinf |= x.is_infinite() && x > 0.0;
        a.ninf |= x.is_infinite() && x < 0.0;
        if !x.is_infinite() {
            a.fsum += x;
        }
        if !a.nonnan || x < a.fmin {
            a.fmin = x;
        }
        if !a.nonnan || x > a.fmax {
            a.fmax = x;
        }
        a.nonnan = true;
    }
}

unsafe fn odist_add(g: &mut OGrp, d: usize, x: i64) {
    // SAFETY: allocates in current PG context on first element.
    unsafe {
        let nd = g.nd[d] as usize;
        for i in 0..nd {
            if *g.dv[d].add(i) == x {
                return;
            }
        }
        if nd == 0 {
            g.dv[d] = host_alloc_bytes((SIFT_GRANULE_ROWS) * size_of::<i64>(), false).cast();
        }
        *g.dv[d].add(nd) = x;
        g.nd[d] += 1;
    }
}

unsafe fn oracle_groups(
    cd: &SiftPreaggCubeDesc,
    oc: &OracleCols,
    excluded: *const bool,
    ng: &mut usize,
) -> *mut OGrp {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let grp = host_alloc_bytes(ORACLE_MAX_GROUPS * size_of::<OGrp>(), true).cast::<OGrp>();
        let mut n = 0usize;
        for r in 0..(oc.nr as usize) {
            if !excluded.is_null() && *excluded.add(r) {
                continue;
            }
            let mut mask = 0u16;
            let mut key = [0i64; SIFT_PREAGG_MAX_DIMS];
            for d in 0..usize::from(cd.ndims) {
                if *oc.dnull[d].add(r) {
                    mask |= 1u16 << d;
                } else {
                    key[d] = *oc.dim[d].add(r);
                }
            }
            let mut g_idx = None;
            for i in 0..n {
                let gi = &*grp.add(i);
                if gi.mask == mask && gi.key == key {
                    g_idx = Some(i);
                    break;
                }
            }
            let idx = match g_idx {
                Some(i) => i,
                None => {
                    let i = n;
                    n += 1;
                    let gi = &mut *grp.add(i);
                    gi.mask = mask;
                    gi.key = key;
                    i
                }
            };
            let g = &mut *grp.add(idx);
            g.rows += 1;
            for m in 0..usize::from(cd.nmeasures) {
                omeas_add(&mut g.m[m], cd, m, oc, r);
            }
            for d in 0..usize::from(cd.ndistinct) {
                if !*oc.distnull[d].add(r) {
                    odist_add(g, d, *oc.dist[d].add(r));
                }
            }
        }
        *ng = n;
        grp
    }
}

#[inline]
fn sift_f8_quiet(x: f64) -> f64 {
    if x.is_nan() {
        f64::from_bits(x.to_bits() | (1u64 << 51))
    } else {
        x
    }
}

fn meas_matches(pm: &SiftPreaggMeasure, o: &OMeas, is_float: bool) -> bool {
    if pm.count_nonnull != o.cnt {
        return false;
    }
    if !is_float {
        let sum_lo = pm.words[0];
        let sum_hi = pm.words[1] as i64;
        let min_i = pm.words[2] as i64;
        let max_i = pm.words[3] as i64;
        return sum_hi == o.sum_hi
            && sum_lo == o.sum_lo
            && (o.cnt == 0 || (min_i == o.mn && max_i == o.mx));
    }
    let sum_hi = f64::from_bits(pm.words[0]);
    let sum_lo = f64::from_bits(pm.words[1]);
    let min_f = f64::from_bits(pm.words[2]);
    let max_f = f64::from_bits(pm.words[3]);
    let sum = sum_hi + sum_lo;
    let nonnan = (pm.flags & SIFT_PM_HAS_NONNAN) != 0;
    let has_nan = (pm.flags & SIFT_PM_HAS_NAN) != 0;
    let has_pinf = (pm.flags & SIFT_PM_HAS_PINF) != 0;
    let has_ninf = (pm.flags & SIFT_PM_HAS_NINF) != 0;
    if has_nan != o.nanv.is_nan() || has_pinf != o.pinf || has_ninf != o.ninf || nonnan != o.nonnan
    {
        return false;
    }
    let val_ok = if o.nanv.is_nan() {
        let pm_nan = if sum_hi.is_nan() { sum_hi } else { f64::NAN };
        let nan = if sum_lo.is_nan() { sum_lo } else { pm_nan };
        let nan_sum = if pm.count_nonnull == 1 {
            nan
        } else {
            sift_f8_quiet(nan)
        };
        nan_sum.to_bits() == o.nanv.to_bits()
    } else {
        (sum - o.fsum).abs() <= 1e-12 * (o.fsum.abs() + 1.0) && (!nonnan || max_f == o.fmax)
    };
    val_ok && (!nonnan || min_f == o.fmin)
}

unsafe fn dist_matches(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cd: &SiftPreaggCubeDesc,
    gh: *const SiftPreaggGroupHdr,
    o: &OGrp,
    d: usize,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut vals = [0i64; SIFT_GRANULE_ROWS];
        let mut n = 0usize;
        let nb = if cd.bin_meas != 0 {
            SIFT_PAG_NBINS + 1
        } else {
            1
        };
        for b in 0..nb {
            let r = pag_dist_ref(cd, gh, d, b);
            let mode = (*r).mode & SIFT_PDIST_MODE_MASK;
            if mode == SIFT_PDIST_OVERFLOW {
                return o.nd[d] > SIFT_PAG_DIST_LIST_MAX;
            }
            if mode == SIFT_PDIST_EMPTY {
                continue;
            }
            let mut bvals = [0i64; SIFT_GRANULE_ROWS];
            let raw = sift_preagg_dist_read(rel, pp.cast(), r);
            let bn = sift_preagg_dist_values(r, raw, bvals.as_mut_ptr(), SIFT_GRANULE_ROWS as u32);
            if bn > SIFT_GRANULE_ROWS as u32 {
                return false;
            }
            for i in 0..(bn as usize) {
                let v = bvals[i];
                if !vals[..n].contains(&v) {
                    if n == SIFT_GRANULE_ROWS {
                        return false;
                    }
                    vals[n] = v;
                    n += 1;
                }
            }
        }
        if n != o.nd[d] as usize {
            return false;
        }
        if n == 0 {
            return true;
        }
        vals[..n].sort_unstable();
        let mut want = [0i64; SIFT_GRANULE_ROWS];
        ptr::copy_nonoverlapping(o.dv[d], want.as_mut_ptr(), n);
        want[..n].sort_unstable();
        vals[..n] == want[..n]
    }
}

/// Computes cell mismatch count against the reference oracle (`sift_rs_test_preagg_cube_diff`).
pub unsafe extern "C" fn sift_rs_test_preagg_cube_diff(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    k: c_int,
    gran: *const CPreaggGran,
    v: *const CGranuleView,
    excluded: *const bool,
) -> c_int {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cd = &(*pp).cube[k as usize];
        let mut oc = OracleCols {
            nr: c_int::from((*(*v).hdr).nrows),
            dim: [ptr::null_mut(); SIFT_PREAGG_MAX_DIMS],
            dnull: [ptr::null_mut(); SIFT_PREAGG_MAX_DIMS],
            ival: [ptr::null_mut(); SIFT_PREAGG_MAX_MEAS],
            fval: [ptr::null_mut(); SIFT_PREAGG_MAX_MEAS],
            mnull: [ptr::null_mut(); SIFT_PREAGG_MAX_MEAS],
            dist: [ptr::null_mut(); SIFT_PREAGG_MAX_DIST],
            distnull: [ptr::null_mut(); SIFT_PREAGG_MAX_DIST],
        };
        oracle_read(cd, v, &mut oc);
        let mut ng = 0usize;
        let grp = oracle_groups(cd, &oc, excluded, &mut ng);
        let mut bad: c_int = 0;
        let mut cells: usize = 0;
        for c in 0..(*gran).ncells {
            let gh = pag_group(cd, (*gran).cells, c);
            if (*gh).row_count == 0 {
                continue;
            }
            cells += 1;
            let mut found: *const OGrp = ptr::null();
            for i in 0..ng {
                let gi = &*grp.add(i);
                if gi.mask == (*gh).dim_null_mask && gi.key == (*gh).keys {
                    found = gi;
                    break;
                }
            }
            if found.is_null() || (*found).rows != (*gh).row_count {
                bad += 1;
                continue;
            }
            for m in 0..usize::from(cd.nmeasures) {
                if !meas_matches(
                    &*pag_measure(gh, m),
                    &(*found).m[m],
                    cd.meas_kind[m] >= SIFT_PMEAS_F4,
                ) {
                    bad += 1;
                }
            }
            if excluded.is_null() {
                for d in 0..usize::from(cd.ndistinct) {
                    if !dist_matches(rel, pp, cd, gh, &*found, d) {
                        bad += 1;
                    }
                }
            }
        }
        bad + (cells as c_int - ng as c_int).abs()
    }
}

/// Callback for `sift_test_preagg_v2_check` (`sift_rs_test_preagg_check_part`).
pub unsafe extern "C" fn sift_rs_test_preagg_check_part(
    rel: *mut c_void,
    part_id: u64,
    pd: *const SiftPartDesc,
    arg: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let t = &mut *arg.cast::<CCheckTally>();
        let p = sift_part_open(rel, (*pd).header_blk, (*pd).part_gen, part_id as u32);
        let pp = sift_preagg_part_open(rel, p.cast());
        t.parts += 1;
        if pp.is_null() {
            return;
        }
        t.with_preagg += 1;
        if ((*pd).ext_flags & (SIFT_PART_EXT_PREAGG)) == 0 {
            t.mismatched += 1;
        }
        t.cubes += c_int::from((*pp).hdr.ncubes);
        for g in 0..(*p).hdr.ngranules {
            let mut gd = MaybeUninit::<CSiftGranuleDesc>::zeroed().assume_init();
            let rec = sift_part_read_granule(rel, p, g, &mut gd);
            let v = sift_granule_open_part(rel, p, rec, gd.data_len, &gd);
            t.granules += 1;
            for k in 0..c_int::from((*pp).hdr.ncubes) {
                let mut gran = MaybeUninit::<CPreaggGran>::zeroed().assume_init();
                sift_preagg_gran_read(rel, pp, k, g, &mut gran);
                t.cells += i64::from(gran.ncells);
                if gran.ncells == 0 {
                    t.skipped += 1;
                    if (gd.flags & SIFT_GDESC_PREAGG_SKIP) == 0 {
                        t.mismatched += 1;
                    }
                } else if ((*pp).cube[k as usize].flags & SIFT_PCUBE_ELEMENTS) == 0
                    && sift_rs_test_preagg_cube_diff(rel, pp, k, &gran, &v, ptr::null()) > 0
                {
                    t.mismatched += 1;
                }
            }
        }
    }
}

fn dim_cube(pp: *const CPreaggPart, dim: c_int) -> c_int {
    if pp.is_null() {
        return -1;
    }
    // SAFETY: `pp` is valid.
    unsafe {
        for k in 0..usize::from((*pp).hdr.ncubes) {
            let c = &(*pp).cube[k];
            if c.ndims == 1 && c_int::from(c.dim_leaf[0]) == dim {
                return k as c_int;
            }
        }
    }
    -1
}

/// Callback for `sift_test_f2_preagg_index` (`sift_rs_test_preagg_index_part`).
pub unsafe extern "C" fn sift_rs_test_preagg_index_part(
    rel: *mut c_void,
    part_id: u64,
    pd: *const SiftPartDesc,
    arg: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let a = &mut *arg.cast::<CPreaggIndexArg>();
        let p = sift_part_open(rel, (*pd).header_blk, (*pd).part_gen, part_id as u32);
        let dv = if (*pd).dv_blk != INVALID_BLOCK_NUMBER {
            sift_dv_read(rel, pd, part_id as u32, f2t_dir_rows(rel, p))
        } else {
            ptr::null_mut()
        };
        let pp = sift_preagg_part_open(rel, p.cast());
        let reads = all_reads();
        if !pp.is_null() {
            for g in 0..(*p).hdr.ngranules {
                let mut gd = MaybeUninit::<CSiftGranuleDesc>::zeroed().assume_init();
                let rec = sift_part_read_granule(rel, p, g, &mut gd);
                let v = sift_granule_open_part(rel, p, rec, gd.data_len, &gd);
                let dg = if !dv.is_null() {
                    sift_dv_granule(dv.cast(), g).cast::<CDvGran>()
                } else {
                    ptr::null()
                };
                let k = dim_cube(pp, a.dim);
                let t = &mut a.tally;
                t.granules += 1;
                if dg.is_null() || (*dg).ndead == 0 || k < 0 {
                    continue;
                }
                t.with_dead += 1;
                t.dead += i64::from((*dg).ndead);
                let mut gran = MaybeUninit::<CPreaggGran>::zeroed().assume_init();
                sift_preagg_gran_read(rel, pp, k, g, &mut gran);
                if !sift_preagg_delta_ok(u32::from(gd.nrows), (*dg).ndead as u32)
                    || !sift_preagg_v2_subtract(
                        &(*pp).cube[k as usize],
                        &mut gran,
                        (&raw const v).cast(),
                        (*dg).rows,
                        (*dg).ndead as u16,
                        &reads,
                    )
                {
                    t.rescanned += 1;
                    continue;
                }
                t.corrected += 1;
                let dead = host_alloc_bytes(usize::from(gd.nrows).max(1), true).cast::<bool>();
                for i in 0..((*dg).ndead as usize) {
                    *dead.add(usize::from(*(*dg).rows.add(i))) = true;
                }
                if sift_rs_test_preagg_cube_diff(rel, pp, k, &gran, &v, dead) > 0 {
                    t.mismatched += 1;
                }
            }
        }
        a.nparts += 1;
    }
}

/// Callback for `sift_test_f2_preagg_excl` (`sift_rs_test_preagg_excl_part`).
pub unsafe extern "C" fn sift_rs_test_preagg_excl_part(
    rel: *mut c_void,
    part_id: u64,
    pd: *const SiftPartDesc,
    arg: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let a = &mut *arg.cast::<CPreaggExclArg>();
        let p = sift_part_open(rel, (*pd).header_blk, (*pd).part_gen, part_id as u32);
        let dir = sift_part_granule_dir(rel, p.cast());
        let dv = if (*pd).dv_blk != INVALID_BLOCK_NUMBER {
            sift_dv_read(rel, pd, part_id as u32, f2t_dir_rows(rel, p))
        } else {
            ptr::null_mut()
        };
        let pp = sift_preagg_part_open(rel, p.cast());
        let reads = all_reads();
        if pp.is_null() {
            return;
        }
        for g in 0..(*p).hdr.ngranules {
            let cap = SIFT_PREAGG_SPARSE_PRED_MAX;
            let mut gd = MaybeUninit::<CSiftGranuleDesc>::zeroed().assume_init();
            let rec = sift_part_read_granule(rel, p, g, &mut gd);
            let v = sift_granule_open_part(rel, p, rec, gd.data_len, &gd);
            let dg = if !dv.is_null() {
                sift_dv_granule(dv.cast(), g).cast::<CDvGran>()
            } else {
                ptr::null()
            };
            let k = dim_cube(pp, a.dim);
            let nr = c_int::from(gd.nrows);
            let nd = if !dg.is_null() { (*dg).ndead } else { 0 };
            let all =
                host_alloc_bytes((nr.max(1) as usize) * size_of::<u16>(), false).cast::<u16>();
            let un = host_alloc_bytes(((nr + 1) as usize) * size_of::<u16>(), false).cast::<u16>();
            let nall = sift_granule_nonnull_rows(&v, a.nullcol, all, nr as u16);
            let nlim = sift_part_read_nonnull_rows(rel, p, dir.add(g as usize), a.nullcol, un, cap);
            let t = &mut a.tally;
            t.granules += 1;
            if nlim != nall.min(cap + 1) {
                t.mismatched += 1;
            }
            if (nd == 0 && nall == 0) || k < 0 {
                continue;
            }
            t.with_excl += 1;
            t.dead += i64::from(nd);
            t.not_null += i64::from(nall);
            let excluded = host_alloc_bytes(nr.max(1) as usize, true).cast::<bool>();
            for i in 0..(nd as usize) {
                *excluded.add(usize::from(*(*dg).rows.add(i))) = true;
            }
            for i in 0..usize::from(nall) {
                let row = usize::from(*all.add(i));
                if *excluded.add(row) {
                    t.overlap += 1;
                }
                *excluded.add(row) = true;
            }
            let mut gran = MaybeUninit::<CPreaggGran>::zeroed().assume_init();
            sift_preagg_gran_read(rel, pp, k, g, &mut gran);
            let csz = pag_cell_size(&(*pp).cube[k as usize]);
            let cells_copy = host_alloc_bytes((gran.ncells.max(1) as usize) * csz, false);
            if gran.ncells > 0 {
                ptr::copy_nonoverlapping(
                    gran.cells.cast::<u8>(),
                    cells_copy,
                    (gran.ncells as usize) * csz,
                );
            }
            let mut gran2 = gran;
            gran2.cells = cells_copy.cast();
            gran2.dist = SiftPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let cd = &(*pp).cube[k as usize];
            let naive_ok = (nd == 0
                || sift_preagg_v2_subtract(
                    cd,
                    &mut gran2,
                    (&raw const v).cast(),
                    (*dg).rows,
                    nd as u16,
                    &reads,
                ))
                && sift_preagg_v2_subtract(
                    cd,
                    &mut gran2,
                    (&raw const v).cast(),
                    all,
                    nall,
                    &reads,
                )
                && sift_rs_test_preagg_cube_diff(rel, pp, k, &gran2, &v, excluded) == 0;
            if !naive_ok {
                t.naive_mismatched += 1;
            }
            let nun = sift_excl_union_u16(
                if !dg.is_null() {
                    (*dg).rows
                } else {
                    ptr::null()
                },
                nd,
                all,
                c_int::from(nall),
                un,
                cap,
            );
            if nun > cap
                || !sift_preagg_excl_ok(nr as u32, u32::from(nun), nd as u32, 1)
                || !sift_preagg_v2_subtract(cd, &mut gran, (&raw const v).cast(), un, nun, &reads)
            {
                t.rescanned += 1;
                continue;
            }
            t.corrected += 1;
            if sift_rs_test_preagg_cube_diff(rel, pp, k, &gran, &v, excluded) > 0 {
                t.mismatched += 1;
            }
        }
    }
}
