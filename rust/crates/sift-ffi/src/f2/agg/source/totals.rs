//! C-ABI FFI cutover for `src/col/f2/agg/totals.c` (`col/f2/agg/totals.h`):
//! `SEC_AGG_TOTALS` whole-granule `SUM`/`AVG`/`COUNT`/`MIN`/`MAX` shortcut engine.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_alloc_huge_in_cx, sift_f2e_pg_totals_merge_cells,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;

use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftZone};
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::f2e_f2agg_ffi::{host_alloc_in, host_free_ptr};
use crate::r3_aex_ffi::group_cells::sift_agg_group_takes_cells;
use sift_abi::SiftErrBuf;
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::col::{SIFT_COLD_LOSSY, SIFT_COLS_INT, SIFT_COLT_NUMERIC};
use sift_abi::format::SIFT_ZONE_NONE;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID};

// SiftAggKind (`src/agg/engine.h`)

// PG OIDs

// SiftAggTotalsKind / flags
const SIFT_AGGTOT_INT: u8 = 1;
const SIFT_AGGTOT_NUM64: u8 = 2;
const SIFT_AGGTOT_F_OVERFLOW: u8 = 1 << 2;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_PART_DESC_VARIANT_EXC;
use crate::f2::storage::abi::consts::SIFT_PART_DESC_AGG_TOTALS;

use crate::f2::agg::consts::SIFT_GVIS_HEAP;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_GVIS_SETTLED;

/// C-ABI mirror of `AggAcc` (`src/agg/acc_type.h`, 32 bytes).
#[allow(unused_imports)]
pub use crate::abi::sift_types::CAggAcc;

/// C-ABI mirror of `SiftAggTotalsCol` (`src/col/f2/part/agg_totals.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggTotalsCol {
    pub leaf: u16,
    pub kind: u8,
    pub flags: u8,
    pub scale: i32,
    pub sums_off: u64,
    pub nn: u64,
    pub sum_lo: u64,
    pub sum_hi: i64,
    pub min: i64,
    pub max: i64,
    pub sums_crc: u32,
    pub reserved: u32,
}

/// C-ABI mirror of `SiftGranSum` (`src/col/f2/part/agg_totals.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGranSum {
    pub lo: u64,
    pub hi: i64,
}

/// Extracted aggregate call info for `totals.rs`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTotalsAggInfo {
    pub kind: u32,
    pub fclause: u32,
    pub nxcols: c_int,
    pub derive: c_int,
    pub jleaf: c_int,
    pub attno: i16,
    pub typid: u32,
    pub scale: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct TotalsLeafBind {
    col: *const CSiftAggTotalsCol,
    sums: *const CSiftGranSum,
    zones: *mut SiftZone,
    phys: i16,
}

/// Opaque C struct `SiftAggTotals` (`src/col/f2/agg/totals.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftAggTotals {
    spec: *const c_void,
    group: *mut c_void,
    first: *const c_int,
    vet: *mut c_void,
    vis: *mut c_void,
    stats: *mut c_void,
    naggs: c_int,
    constant_groups: bool,
    agg_kinds: *mut u32,
    nleaf: c_int,
    leaf: *mut c_int,
    at: *mut c_int,
    want_kind: *mut u8,
    want_scale: *mut i32,
    accs: *mut CAggAcc,
    pcx: *mut HostMemCtx,
    bound_gen: u64,
    bound: bool,
    usable: bool,
    bind: *mut TotalsLeafBind,
    exc: *mut c_void,
    nexc: c_int,
}

const _: () = {
    assert!(size_of::<CAggAcc>() == 32);
    assert!(size_of::<CSiftAggTotalsCol>() == 64);
    assert!(size_of::<CSiftGranSum>() == 16);
};

unsafe extern "C" {
    pub(crate) fn sift_agg_preagg_rows_known(
        vet: *const c_void,
        vis: *mut c_void,
        o: *const CSiftF2GranOffer,
    ) -> bool;

}
#[cfg(feature = "testing")]
#[allow(unused_imports)]
use crate::pg::externs::sift_f2e_pg_totals_phase_visit;

#[inline]
unsafe fn sift_f2agg_mcxt_create(
    parent: *mut HostMemCtx,
    name: *const core::ffi::c_char,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    unsafe { crate::f2::agg::common::sift_f2agg_mcxt_create(parent, name.cast(), err) }
}

#[inline]
unsafe fn sift_f2e_pg_read_sec_in_cx(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    cx: *mut HostMemCtx,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    (unsafe {
        crate::f2::agg::map_helpers::sift_f2e_pg_read_sec_in_cx(
            rel.cast(),
            part.cast(),
            tag,
            cx.cast(),
            len_out,
            err,
        )
    })
    .cast()
}

#[inline]
unsafe fn sift_f2e_pg_part_read_sec(
    rel: *mut c_void,
    part: *const c_void,
    zs: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        crate::f2::agg::abi_readers::sift_f2e_pg_part_read_sec(rel, part, zs, off, len, dst, err)
    }
}

#[cfg(feature = "testing")]
#[inline]
fn totals_phase_visit(which: c_int) {
    // SAFETY: pure counter increment under `SIFT_TESTING`, never throws.
    unsafe { sift_f2e_pg_totals_phase_visit(which) };
}

#[cfg(not(feature = "testing"))]
#[inline]
fn totals_phase_visit(_which: c_int) {}

fn agg_eligible(a: &CTotalsAggInfo) -> Option<(u8, i32)> {
    if a.fclause != 0 || a.nxcols != 0 {
        return None;
    }
    if a.kind == SAGG_COUNT_STAR {
        return Some((0, 0));
    }
    if a.derive != 0 || a.jleaf != 0 || a.attno <= 0 {
        return None;
    }
    if matches!(
        a.kind,
        SAGG_COUNT | SAGG_SUM | SAGG_AVG | SAGG_MIN | SAGG_MAX
    ) {
        if matches!(a.typid, INT2OID | INT4OID | INT8OID) && a.scale == 0 {
            return Some((SIFT_AGGTOT_INT, 0));
        }
        if a.typid == NUMERICOID && a.scale >= 0 {
            return Some((SIFT_AGGTOT_NUM64, a.scale));
        }
    }
    if matches!(a.kind, SAGG_COUNT | SAGG_MIN | SAGG_MAX)
        && matches!(a.typid, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
        && a.scale == 0
    {
        return Some((SIFT_AGGTOT_INT, 0));
    }
    None
}

#[allow(dead_code)]
fn def_plain_totals(d: &SiftColDef, want_kind: u8, want_scale: i32) -> bool {
    let has_path = if d.path.is_null() {
        false
    } else {
        // SAFETY: `d.path` is NUL-terminated.
        unsafe { *d.path != 0 }
    };
    if d.parent >= 0
        || d.lane != 0
        || d.lanes > 1
        || (d.flags & SIFT_COLD_LOSSY) != 0
        || has_path
        || d.store != SIFT_COLS_INT
    {
        return false;
    }
    if want_kind == SIFT_AGGTOT_NUM64 {
        d.col_type == SIFT_COLT_NUMERIC && i32::from(d.scale) == want_scale
    } else {
        d.col_type != SIFT_COLT_NUMERIC && d.scale == 0
    }
}

/// Initializes a `SiftAggTotals` shortcut state for `spec`, or returns null (`sift_agg_totals_begin`).
///
/// # Safety
/// All pointers must match `sift_agg_totals_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_totals_begin(
    spec: *const c_void,
    g: *mut c_void,
    first: *const c_int,
    vet: *mut c_void,
    vis: *mut c_void,
    stats: *mut c_void,
) -> *mut SiftAggTotals {
    totals_phase_visit(1);
    totals_phase_visit(2);
    if spec.is_null() || first.is_null() {
        return ptr::null_mut();
    }
    let mut naggs = 0i32;
    let mut constant_groups = false;
    // SAFETY: non-throwing spec check.
    if !unsafe { crate::f2e_f2agg_ffi::totals_spec_header(spec, &mut naggs, &mut constant_groups) }
        || naggs <= 0
    {
        return ptr::null_mut();
    }
    let na = naggs as usize;
    let mut infos = Vec::with_capacity(na);
    for j in 0..na {
        let mut info = CTotalsAggInfo::default();
        // SAFETY: reads `spec->agg[j]`.
        unsafe { crate::f2e_f2agg_ffi::totals_spec_agg(spec, j as c_int, &mut info) };
        let Some((kind, scale)) = agg_eligible(&info) else {
            return ptr::null_mut();
        };
        infos.push((info, kind, scale));
    }

    // SAFETY: allocates `SiftAggTotals` and its per-aggregate arrays in `CurrentMemoryContext`.
    let t: *mut SiftAggTotals = unsafe {
        crate::f2::agg::compat::f2e_f2agg_ffi::host_alloc_typed(ptr::null_mut(), 1, 8, true)
    };
    if t.is_null() {
        return ptr::null_mut();
    }
    use crate::f2::agg::common::host_alloc_typed;
    // SAFETY: allocates per-aggregate arrays.
    let (agg_kinds, leaf, at, want_kind, want_scale, accs) = unsafe {
        (
            host_alloc_typed::<u32>(ptr::null_mut(), na, 4, false),
            host_alloc_typed::<c_int>(ptr::null_mut(), na, 4, false),
            host_alloc_typed::<c_int>(ptr::null_mut(), na, 4, false),
            host_alloc_typed::<u8>(ptr::null_mut(), na, 1, false),
            host_alloc_typed::<i32>(ptr::null_mut(), na, 4, false),
            host_alloc_typed::<CAggAcc>(ptr::null_mut(), na, 8, false),
        )
    };

    // SAFETY: `t` is valid writable memory.
    let tr = unsafe { &mut *t };
    tr.spec = spec;
    tr.group = g;
    tr.first = first;
    tr.vet = vet;
    tr.vis = vis;
    tr.stats = stats;
    tr.naggs = naggs;
    tr.constant_groups = constant_groups;
    tr.agg_kinds = agg_kinds;
    tr.leaf = leaf;
    tr.at = at;
    tr.want_kind = want_kind;
    tr.want_scale = want_scale;
    tr.accs = accs;

    if agg_kinds.is_null()
        || leaf.is_null()
        || at.is_null()
        || want_kind.is_null()
        || want_scale.is_null()
        || accs.is_null()
    {
        // SAFETY: cleans up partial allocations.
        unsafe { sift_agg_totals_end(t) };
        return ptr::null_mut();
    }

    for (j, (info, kind, scale)) in infos.iter().enumerate() {
        // SAFETY: `j < na`.
        unsafe { *agg_kinds.add(j) = info.kind };
        if info.kind == SAGG_COUNT_STAR {
            // SAFETY: `j < na`.
            unsafe { *at.add(j) = -1 };
            continue;
        }
        // SAFETY: `info.attno > 0` indexes `first`.
        let lf = unsafe { *first.add(info.attno as usize) };
        if lf < 0 {
            // SAFETY: cleans up.
            unsafe { sift_agg_totals_end(t) };
            return ptr::null_mut();
        }
        let mut k = 0usize;
        while k < (tr.nleaf as usize) {
            // SAFETY: `k < tr.nleaf`.
            if unsafe { *leaf.add(k) } == lf {
                break;
            }
            k += 1;
        }
        if k == tr.nleaf as usize {
            // SAFETY: `k < na`.
            unsafe {
                *leaf.add(k) = lf;
                *want_kind.add(k) = *kind;
                *want_scale.add(k) = *scale;
            }
            tr.nleaf += 1;
        } else {
            // SAFETY: `k < tr.nleaf`.
            let same = unsafe { *want_kind.add(k) == *kind && *want_scale.add(k) == *scale };
            if !same {
                // SAFETY: cleans up.
                unsafe { sift_agg_totals_end(t) };
                return ptr::null_mut();
            }
        }
        // SAFETY: `j < na`.
        unsafe { *at.add(j) = k as c_int };
    }

    let nbind = tr.nleaf.max(1) as usize;
    // SAFETY: allocates zeroed `bind` array.
    tr.bind = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            nbind * size_of::<TotalsLeafBind>(),
            8,
            true,
        )
    }
    .cast::<TotalsLeafBind>();
    // SAFETY: PG_TRY-guarded C helper creates per-part memory context.
    tr.pcx = unsafe {
        sift_f2agg_mcxt_create(
            ptr::null_mut(),
            c"sift agg totals part".as_ptr(),
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
    if tr.bind.is_null() || tr.pcx.is_null() {
        // SAFETY: cleans up.
        unsafe { sift_agg_totals_end(t) };
        return ptr::null_mut();
    }
    t
}

/// Switches target group for parallel morsel folding (`sift_agg_totals_set_group`).
///
/// # Safety
/// `t` may be null or a valid `SiftAggTotals`.
pub(crate) unsafe fn sift_agg_totals_set_group(t: *mut SiftAggTotals, g: *mut c_void) {
    if !t.is_null() {
        // SAFETY: `t` is non-null.
        unsafe { (*t).group = g };
    }
}

unsafe fn bind_part(t: &mut SiftAggTotals, o: *const CSiftF2GranOffer) -> bool {
    totals_phase_visit(3);
    // SAFETY: resets per-part memory context.
    let _ = unsafe {
        crate::r3_f2as_ffi::sift_host_pg_mcxt_reset(t.pcx, SiftErrBuf::uninit_header().as_mut_ptr())
    };
    // SAFETY: `o` is valid.
    let or = unsafe { &*o };
    t.bound = true;
    // SAFETY: non-throwing accessor.
    t.bound_gen = unsafe { crate::f2e_f2agg_ffi::desc_part_gen(or.desc.cast()) };
    t.usable = false;
    t.exc = ptr::null_mut();
    t.nexc = 0;

    // SAFETY: non-throwing accessor.
    let sec_flags = unsafe { crate::f2e_f2agg_ffi::desc_section_flags(or.desc.cast()) };
    if (sec_flags & SIFT_PART_DESC_AGG_TOTALS) == 0 {
        return false;
    }

    let (part_ncols, ng) = unsafe { crate::f2e_f2agg_ffi::part_hdr_dims(or.part) };
    if ng == 0 {
        return false;
    }
    const SEC_ZONES: u16 = sift_f2_wire::tags::SiftSectionTag::SecZones as u16;
    const SEC_VARIANT_EXC: u16 = sift_f2_wire::tags::SiftSectionTag::SecVariantExc as u16;
    const SEC_AGG_TOTALS: u16 = sift_f2_wire::tags::SiftSectionTag::SecAggTotals as u16;
    const SIFT_VARIANT_EXC_SZ: u64 = 8;
    let mut sec_len_v = 0u64;
    // SAFETY: reads `SEC_AGG_TOTALS` section into `t.pcx`.
    let sec = unsafe {
        sift_f2e_pg_read_sec_in_cx(
            or.rel,
            or.part,
            SEC_AGG_TOTALS,
            t.pcx,
            &mut sec_len_v,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
    let mut hdr = ptr::null();
    let mut cols = ptr::null();
    // SAFETY: validates `SEC_AGG_TOTALS` wire format in Rust.
    if sec.is_null()
        || !unsafe {
            crate::f2d_storage_ffi::part_agg_totals_ffi::sift_agg_totals_validate(
                sec, sec_len_v, ng, &mut hdr, &mut cols,
            )
        }
    {
        return false;
    }
    let nl = t.nleaf.max(0) as usize;
    let zs = if nl > 0 {
        // SAFETY: `or.part` is valid.
        unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section(or.part, SEC_ZONES) }
    } else {
        ptr::null()
    };
    let zsz = size_of::<SiftZone>() as u64;
    if nl > 0
        && (zs.is_null()
            || unsafe { crate::f2e_f2agg_ffi::sec_len(zs.cast()) }
                != u64::from(part_ncols) * u64::from(ng) * zsz)
    {
        return false;
    }
    for k in 0..nl {
        // SAFETY: `k < nl` within `t.leaf`, `t.want_kind`, `t.want_scale`.
        let (today, wk, ws) =
            unsafe { (*t.leaf.add(k), *t.want_kind.add(k), *t.want_scale.add(k)) };
        let phys = if !or.phys.is_null() && today >= 0 {
            // SAFETY: `today` indexes `or.phys`.
            c_int::from(unsafe { *or.phys.add(today as usize) })
        } else {
            today
        };
        if phys < 0 || (phys as u32) >= part_ncols || today < 0 || or.schema.is_null() {
            return false;
        }
        // SAFETY: reads `o->schema->cols[today]` via `CSiftColSchema`.
        let def = unsafe {
            let sc = &*or
                .schema
                .cast::<crate::f2d_storage_ffi::abi_structs::CSiftColSchema>();
            if today >= sc.ncols || sc.cols.is_null() {
                return false;
            }
            &*sc.cols.cast::<SiftColDef>().add(today as usize)
        };
        let is_wide = def.lanes > 1;
        // SAFETY: `def.path` is null or a NUL-terminated C string.
        let has_path = !def.path.is_null() && unsafe { *def.path != 0 };
        let plain = def.parent < 0
            && def.lane == 0
            && !is_wide
            && (def.flags & SIFT_COLD_LOSSY) == 0
            && !has_path
            && def.store == SIFT_COLS_INT
            && if wk == SIFT_AGGTOT_NUM64 {
                def.col_type == SIFT_COLT_NUMERIC && i32::from(def.scale) == ws
            } else {
                def.col_type != SIFT_COLT_NUMERIC && def.scale == 0
            };
        if !plain {
            return false;
        }
        // SAFETY: finds column in validated `SEC_AGG_TOTALS`.
        let col = unsafe {
            crate::f2d_storage_ffi::part_agg_totals_ffi::sift_agg_totals_find(
                hdr,
                cols,
                phys as u16,
            )
        };
        if col.is_null() {
            return false;
        }
        // SAFETY: `col` is non-null.
        let cr = unsafe { &*col };
        if cr.kind != wk || cr.scale != ws || (cr.flags & SIFT_AGGTOT_F_OVERFLOW) != 0 {
            return false;
        }
        // SAFETY: resolves granule sums slice in `sec`.
        let sums = unsafe {
            crate::f2d_storage_ffi::part_agg_totals_ffi::sift_agg_totals_col_sums(
                sec, sec_len_v, hdr, col,
            )
        };
        if sums.is_null() {
            return false;
        }
        let zlen = u64::from(ng) * zsz;
        let zoff = u64::from(phys as u32) * zlen;
        // SAFETY: allocates zone buffer in `t.pcx` and reads zones.
        let zbuf = unsafe {
            sift_f2e_pg_alloc_huge_in_cx(
                t.pcx,
                zlen as usize,
                SiftErrBuf::uninit_header().as_mut_ptr(),
            )
        }
        .cast::<SiftZone>();
        if zbuf.is_null()
            || !unsafe {
                sift_f2e_pg_part_read_sec(
                    or.rel,
                    or.part,
                    zs.cast(),
                    zoff,
                    zlen,
                    zbuf.cast(),
                    SiftErrBuf::uninit_header().as_mut_ptr(),
                )
            }
        {
            return false;
        }
        // SAFETY: `k < nl` within `t.bind`.
        unsafe {
            *t.bind.add(k) = TotalsLeafBind {
                col: col.cast(),
                sums: sums.cast(),
                zones: zbuf,
                phys: phys as i16,
            };
        }
    }
    if nl > 0 && (sec_flags & SIFT_PART_DESC_VARIANT_EXC) != 0 {
        let mut elen = 0u64;
        // SAFETY: reads `SEC_VARIANT_EXC` into `t.pcx`.
        let ep = unsafe {
            sift_f2e_pg_read_sec_in_cx(
                or.rel,
                or.part,
                SEC_VARIANT_EXC,
                t.pcx,
                &mut elen,
                SiftErrBuf::uninit_header().as_mut_ptr(),
            )
        };
        if !ep.is_null() && elen % SIFT_VARIANT_EXC_SZ == 0 {
            t.exc = ep;
            t.nexc = (elen / SIFT_VARIANT_EXC_SZ) as c_int;
        }
    }
    t.usable = true;
    true
}

/// Attempts to answer offered granule `o` directly from `SEC_AGG_TOTALS`
/// (`sift_agg_totals_try_granule`).
///
/// # Safety
/// `t` and `o` may be null or valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_totals_try_granule(
    t: *mut SiftAggTotals,
    o: *const CSiftF2GranOffer,
) -> bool {
    totals_phase_visit(4);
    if t.is_null() || o.is_null() {
        return false;
    }
    // SAFETY: `t` and `o` are non-null.
    let tr = unsafe { &mut *t };
    // SAFETY: `o` is non-null.
    let or = unsafe { &*o };
    if tr.group.is_null() || or.gd.is_null() {
        return false;
    }
    // SAFETY: checks whether group accepts cells.
    if !unsafe { sift_agg_group_takes_cells(tr.group.cast()) } {
        return false;
    }
    // SAFETY: non-throwing accessor.
    if (unsafe { crate::f2e_f2agg_ffi::desc_section_flags(or.desc.cast()) }
        & SIFT_PART_DESC_AGG_TOTALS)
        == 0
    {
        return false;
    }
    if !or.dead.is_null() || or.pend_hit || !or.patch.is_null() {
        return false;
    }
    for k in 0..or.npreds.max(0) as usize {
        // SAFETY: `k < or.npreds`.
        if or.decided.is_null() || !unsafe { *or.decided.add(k) } {
            return false;
        }
    }
    let visible = if or.vis == SIFT_GVIS_HEAP {
        !tr.vet.is_null()
            && !tr.vis.is_null()
            // SAFETY: checks heap all-visible fence.
            && unsafe { sift_agg_preagg_rows_known(tr.vet, tr.vis, o) }
    } else {
        or.vis == SIFT_GVIS_SETTLED
    };
    if !visible {
        return false;
    }
    // SAFETY: non-throwing accessor.
    let pgen = unsafe { crate::f2e_f2agg_ffi::desc_part_gen(or.desc.cast()) };
    if !tr.bound || tr.bound_gen != pgen {
        // SAFETY: binds part sections.
        let _ = unsafe { bind_part(tr, o) };
    }
    if !tr.usable {
        return false;
    }

    // SAFETY: non-throwing accessor.
    let nrows = unsafe { crate::f2e_f2agg_ffi::gd_nrows(or.gd.cast()) };
    for k in 0..tr.nleaf.max(0) as usize {
        // SAFETY: `k < tr.nleaf`.
        let b = unsafe { &*tr.bind.add(k) };
        // SAFETY: `or.g` indexes `b.zones`.
        let z = unsafe { &*b.zones.add(or.g as usize) };
        if tr.nexc > 0 {
            // SAFETY: checks exceptions.
            if unsafe { sift_f2_exc_has(tr.exc.cast(), tr.nexc, or.g, c_int::from(b.phys)) } {
                return false;
            }
        }
        if z.nnull > nrows || (z.nnull < nrows && (z.flags & SIFT_ZONE_NONE) != 0) {
            return false;
        }
    }

    for j in 0..tr.naggs.max(0) as usize {
        // SAFETY: `j < tr.naggs`.
        let kind = unsafe { *tr.agg_kinds.add(j) };
        let mut acc = CAggAcc::default();
        if kind == SAGG_COUNT_STAR {
            acc.n = i64::from(nrows);
        } else {
            // SAFETY: `j < tr.naggs` within `tr.at`.
            let bidx = unsafe { *tr.at.add(j) } as usize;
            // SAFETY: `bidx < tr.nleaf`.
            let b = unsafe { &*tr.bind.add(bidx) };
            // SAFETY: `or.g` indexes `b.zones` and `b.sums`.
            let z = unsafe { &*b.zones.add(or.g as usize) };
            let nn = nrows - z.nnull;
            acc.n = i64::from(nn);
            if kind == SAGG_SUM || kind == SAGG_AVG {
                // SAFETY: `or.g` indexes `b.sums`.
                let sm = unsafe { *b.sums.add(or.g as usize) };
                acc.v0 = sm.lo;
                acc.v1 = sm.hi;
            } else if kind == SAGG_MIN {
                acc.v0 = z.min_bits;
            } else if kind == SAGG_MAX {
                acc.v0 = z.max_bits;
            }
        }
        // SAFETY: `j < tr.naggs` within `tr.accs`.
        unsafe { *tr.accs.add(j) = acc };
    }

    let do_merge = nrows > 0 || !tr.constant_groups;
    // SAFETY: PG_TRY-guarded C hook merges cells into `tr.group` and updates `tr.stats->rows`.
    unsafe {
        sift_f2e_pg_totals_merge_cells(
            tr.group,
            tr.accs,
            tr.stats,
            nrows,
            do_merge,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
    true
}

/// Frees `SiftAggTotals` and deletes its per-part context (`sift_agg_totals_end`).
///
/// # Safety
/// `t` must be null or returned by `sift_agg_totals_begin`.
pub(crate) unsafe fn sift_agg_totals_end(t: *mut SiftAggTotals) {
    if t.is_null() {
        return;
    }
    // SAFETY: `t` is non-null.
    let tr = unsafe { &*t };
    if !tr.pcx.is_null() {
        // SAFETY: deletes PG memory context.
        let _ = unsafe {
            crate::r3_f2as_ffi::sift_host_pg_mcxt_delete(
                tr.pcx,
                SiftErrBuf::uninit_header().as_mut_ptr(),
            )
        };
    }
    // SAFETY: frees all host-allocated arrays and `t`.
    unsafe {
        host_free_ptr(tr.agg_kinds.cast::<c_void>());
        host_free_ptr(tr.leaf.cast::<c_void>());
        host_free_ptr(tr.at.cast::<c_void>());
        host_free_ptr(tr.want_kind.cast::<c_void>());
        host_free_ptr(tr.want_scale.cast::<c_void>());
        host_free_ptr(tr.accs.cast::<c_void>());
        host_free_ptr(tr.bind.cast::<c_void>());
        host_free_ptr(t.cast::<c_void>());
    }
}
