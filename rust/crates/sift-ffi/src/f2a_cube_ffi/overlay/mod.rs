//! Live Rust replacement for `src/col/f2/cube/overlay.c`.
//!
//! Live summary reads under edited pairs: member classification, patched or
//! per-node cube reads, and time-window edge slices.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_L1_HAS_BLOOM, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_PATCH_MEMBERS,
    SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_NULL_FILTERED, SiftScopeCubeAccC,
    SiftScopeDeltaStatsC, SiftScopeDictMapC, SiftScopeEditC, SiftScopeGranRefC, SiftScopeL1NodeC,
    SiftScopeL2RootC, SiftScopeQueryNeedsC, SiftScopeRowsC, SiftScopeRowsFullC, SiftScopeShapeC,
    SiftScopeSpanC, SiftTimeStrideC, sift_f2a_derived_classify_leaf, sift_f2a_ent_added_cube,
    sift_f2a_ent_dead_count, sift_f2a_ent_granule_rows, sift_f2a_ent_member_cubes,
    sift_f2a_ent_old_owns, sift_f2a_ent_owns, sift_f2a_ent_part_dirty, sift_f2a_ent_strides,
    sift_f2a_meta_overlay_info, sift_f2a_monthmap_granules, sift_f2a_monthmap_ngranules,
    sift_f2a_scope_cube_live, sift_f2a_scope_cube_patch, sift_f2a_scope_gidx_part,
    sift_f2a_scope_key_gross_cube, sift_f2a_scope_key_refs, sift_f2a_scope_l1_can_serve,
    sift_f2a_scope_node_at, sift_f2a_scope_node_gross_cube, sift_f2a_scope_node_has_member,
    sift_f2a_scope_node_hits_any, sift_f2a_scope_node_refs,
};
use crate::f2a_cube_ffi::cube::{
    scope_month_of, scube_add_row_inner, scube_init_inner, scube_merge_inner, sift_scube_free,
};
use crate::f2a_cube_ffi::dayblock::sift_rs_f2a_scube_merge_leaves;
use crate::f2a_cube_ffi::{palloc, pfree, set_err};

pub(super) unsafe fn merge_and_free_cubes(
    dst: *mut SiftScopeCubeAccC,
    cubes: *mut SiftScopeCubeAccC,
    has: &[bool],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut mst = SiftStatus::Ok;
    for (i, &h) in has.iter().enumerate() {
        if h {
            // SAFETY: `i < has.len()`.
            let cptr = unsafe { cubes.add(i) };
            if mst.is_ok() {
                // SAFETY: merges member cube into `dst`.
                mst = unsafe { scube_merge_inner(dst, cptr, ptr::null(), err) };
            }
            // SAFETY: frees member cube.
            unsafe { sift_scube_free(cptr) };
        }
    }
    // SAFETY: frees temporary cubes array.
    unsafe { pfree(cubes.cast::<c_void>()) };
    mst
}

pub(crate) mod apply;

pub use apply::{sift_rs_f2a_scope_overlay_key_cube, sift_rs_f2a_scope_overlay_slice};

#[derive(Copy, Clone, Eq, PartialEq)]
enum OldMember {
    No,
    Yes,
    Maybe,
}

const SIFT_COV_DIRECT: u32 = 0;
const SIFT_PATCH_OK: u32 = 0;

#[inline]
fn span_empty(s: &SiftScopeSpanC) -> bool {
    !s.all && !s.hi_open && s.lo >= s.hi
}

#[inline]
fn span_meets(s: &SiftScopeSpanC, lo: i64, hi: i64) -> bool {
    if s.all {
        return true;
    }
    if hi < s.lo {
        return false;
    }
    s.hi_open || lo < s.hi
}

#[inline]
fn span_has(s: &SiftScopeSpanC, ts: i64, is_null: bool) -> bool {
    if s.all {
        return true;
    }
    if is_null {
        return false;
    }
    ts >= s.lo && (s.hi_open || ts < s.hi)
}

#[inline]
fn span_month(month: i32) -> SiftScopeSpanC {
    crate::f2a_cube_ffi::delta::span_month(month)
}

#[inline]
fn span_last_month(s: &SiftScopeSpanC) -> i32 {
    if s.hi_open {
        scope_month_of(i64::MAX)
    } else {
        scope_month_of(s.hi - 1)
    }
}

unsafe fn old_member(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    e: *const c_void,
    key: i64,
    member: i64,
    err: *mut SiftErrBuf,
) -> Result<OldMember, SiftStatus> {
    if !r.is_null() {
        let mut answered = false;
        let mut owns = false;
        // SAFETY: queries `e->old_owns` via `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2a_ent_old_owns(e, member, key, &mut answered, &mut owns, err) };
        if !st.is_ok() {
            return Err(st);
        }
        if answered {
            return Ok(if owns { OldMember::Yes } else { OldMember::No });
        }
        // SAFETY: `r` is non-null.
        let rr = unsafe { &*r };
        let mut seen = OldMember::No;
        for i in 0..rr.l1_count {
            let mut nd = SiftScopeL1NodeC::default();
            // SAFETY: reads L1 node.
            let st = unsafe { sift_f2a_scope_node_at(m, rr.l1_first + i, &mut nd, err) };
            if !st.is_ok() {
                return Err(st);
            }
            let mut has = false;
            // SAFETY: probes node member filter.
            let st = unsafe { sift_f2a_scope_node_has_member(m, &nd, member, &mut has, err) };
            if !st.is_ok() {
                return Err(st);
            }
            if !has {
                continue;
            }
            if nd.bloom_len > 0 && (nd.flags & SIFT_L1_HAS_BLOOM) == 0 {
                return Ok(OldMember::Yes);
            }
            seen = OldMember::Maybe;
        }
        return Ok(seen);
    }
    Ok(OldMember::No)
}

/// FFI entrypoint for `sift_scope_overlay_classify`.
///
/// # Safety
/// Pointers must be valid for their counts.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_overlay_classify(
    m: *const c_void,
    r: *const SiftScopeL2RootC,
    key: i64,
    e: *const c_void,
    changed: *const i64,
    kept: *const bool,
    n: u32,
    out: *mut SiftScopeEditC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let alloc_bytes = (n.max(1) as usize) * size_of::<i64>();
    // SAFETY: allocates arrays in `CurrentMemoryContext`.
    let (ch_p, own_p, add_p, rem_p) = unsafe {
        (
            palloc(alloc_bytes, false).cast::<i64>(),
            palloc(alloc_bytes, false).cast::<i64>(),
            palloc(alloc_bytes, false).cast::<i64>(),
            palloc(alloc_bytes, false).cast::<i64>(),
        )
    };
    // SAFETY: initializes `*out`.
    let or = unsafe {
        *out = SiftScopeEditC {
            changed: ch_p,
            nchanged: 0,
            pad0: 0,
            own: own_p,
            nown: 0,
            pad1: 0,
            added: add_p,
            nadded: 0,
            pad2: 0,
            removed: rem_p,
            nremoved: 0,
            exact: true,
            pad3: [0; 3],
        };
        &mut *out
    };
    for i in 0..n {
        if !kept.is_null() {
            // SAFETY: `i < n`.
            if unsafe { *kept.add(i as usize) } {
                continue;
            }
        }
        // SAFETY: `i < n`.
        let mem = unsafe { *changed.add(i as usize) };
        let mut own = false;
        // SAFETY: queries `e->owns` via `SIFT_HOST_TRY`.
        crate::try_status!(unsafe { sift_f2a_ent_owns(e, mem, key, &mut own, err) });
        // SAFETY: classifies previous membership.
        let was = match unsafe { old_member(m, r, e, key, mem, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        // SAFETY: indices are `< n`.
        unsafe {
            *or.changed.add(or.nchanged as usize) = mem;
            or.nchanged += 1;
            if own {
                *or.own.add(or.nown as usize) = mem;
                or.nown += 1;
            }
            if was == OldMember::Maybe {
                or.exact = false;
            } else if was == OldMember::No && own {
                *or.added.add(or.nadded as usize) = mem;
                or.nadded += 1;
            } else if was == OldMember::Yes && !own {
                *or.removed.add(or.nremoved as usize) = mem;
                or.nremoved += 1;
            }
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// `ed` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_edit_free(ed: *mut SiftScopeEditC) {
    if ed.is_null() {
        return;
    }
    // SAFETY: frees arrays and zeroes `*ed`.
    unsafe {
        pfree((*ed).changed.cast::<c_void>());
        pfree((*ed).own.cast::<c_void>());
        pfree((*ed).added.cast::<c_void>());
        pfree((*ed).removed.cast::<c_void>());
        ptr::write_bytes(ed, 0, 1);
    }
}

#[inline]
fn has_member(v: *const i64, n: u32, x: i64) -> bool {
    if n == 0 || v.is_null() {
        return false;
    }
    // SAFETY: `v` has `n` sorted elements.
    let sl = unsafe { slice::from_raw_parts(v, n as usize) };
    sl.binary_search(&x).is_ok()
}

pub(crate) unsafe fn for_each_node_part_gen(
    m: *const c_void,
    nd: &SiftScopeL1NodeC,
    err: *mut SiftErrBuf,
    mut on_gen: impl FnMut(u32, u64) -> Result<bool, SiftStatus>,
) -> Result<bool, SiftStatus> {
    let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
    let mut n = 0u32;
    // SAFETY: reads node refs.
    let st = unsafe { sift_f2a_scope_node_refs(m, nd, refs.as_mut_ptr(), &mut n, err) };
    if !st.is_ok() {
        return Err(st);
    }
    for gr in &refs[..n as usize] {
        let mut gen_val = 0u64;
        let mut id = 0u32;
        let mut found = false;
        // SAFETY: maps granule index to part.
        let st = unsafe {
            sift_f2a_scope_gidx_part(
                m,
                gr.global_granule_idx,
                &mut gen_val,
                &mut id,
                &mut found,
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        if found && !on_gen(gr.global_granule_idx, gen_val)? {
            return Ok(false);
        }
    }
    Ok(true)
}

unsafe fn node_has_dead(
    m: *const c_void,
    nd: &SiftScopeL1NodeC,
    e: *const c_void,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: inspects every partition generation referenced by `nd`.
    let all_clean = unsafe {
        for_each_node_part_gen(m, nd, err, |gidx, gen_val| {
            let mut dirty = false;
            // SAFETY: checks if part is dirty.
            let st = sift_f2a_ent_part_dirty(e, gen_val, &mut dirty, err);
            if !st.is_ok() {
                return Err(st);
            }
            if !dirty {
                return Ok(true);
            }
            let mut nrows = 0u32;
            let mut dead = 0u32;
            // SAFETY: queries dead count.
            let st = sift_f2a_ent_dead_count(e, gidx, &mut nrows, &mut dead, err);
            if !st.is_ok() {
                return Err(st);
            }
            Ok(dead == 0)
        })?
    };
    Ok(!all_clean)
}

#[inline]
unsafe fn row_wanted(rows: &SiftScopeRowsC, i: usize, dead: *const u8, month: i32) -> bool {
    if !dead.is_null() {
        // SAFETY: `i < rows.n`.
        if unsafe { *dead.add(i) } != 0 {
            return false;
        }
    }
    if !rows.excluded.is_null() {
        // SAFETY: `i < rows.n`.
        if unsafe { *rows.excluded.add(i) } != 0 {
            return false;
        }
    }
    if !rows.member_null.is_null() {
        // SAFETY: `i < rows.n`.
        if unsafe { *rows.member_null.add(i) } != 0 {
            return false;
        }
    }
    if month == SIFT_SCOPE_NO_MONTH {
        return true;
    }
    if rows.time.is_null() {
        return false;
    }
    if !rows.time_null.is_null() {
        // SAFETY: `i < rows.n`.
        if unsafe { *rows.time_null.add(i) } != 0 {
            return false;
        }
    }
    // SAFETY: `i < rows.n`.
    scope_month_of(unsafe { *rows.time.add(i) }) == month
}

#[allow(clippy::too_many_arguments)]
unsafe fn scan_node(
    m: *const c_void,
    meta_flags: u32,
    slot_cut: *const [f64; 2],
    r: &SiftScopeL2RootC,
    nd: &SiftScopeL1NodeC,
    q: &SiftScopeQueryNeedsC,
    e: *const c_void,
    ed: &SiftScopeEditC,
    sum: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
    let mut n = 0u32;
    // SAFETY: reads node refs.
    crate::try_status!(unsafe { sift_f2a_scope_node_refs(m, nd, refs.as_mut_ptr(), &mut n, err) });
    let want_filter =
        (meta_flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 && !q.unfiltered_excl;
    for gr in &refs[..n as usize] {
        let mut rows = core::mem::MaybeUninit::<SiftScopeRowsFullC>::zeroed();
        // SAFETY: initializes `rows` header fields.
        let rows = unsafe {
            let p = rows.as_mut_ptr();
            (*p).want_filter = want_filter;
            (*p).has_need = q.has_need;
            (*p).need = q.need;
            rows.assume_init_mut()
        };
        let mut dead: *const u8 = ptr::null();
        let mut map: *const SiftScopeDictMapC = ptr::null();
        // SAFETY: reads granule rows via `SIFT_HOST_TRY`.
        crate::try_status!(unsafe {
            sift_f2a_ent_granule_rows(e, gr.global_granule_idx, rows, &mut dead, &mut map, err)
        });
        let rows = rows.as_rows();
        for i in 0..rows.n {
            // SAFETY: `i < rows.n`.
            if !unsafe { row_wanted(rows, i as usize, dead, q.month) } {
                continue;
            }
            // SAFETY: `i < rows.n`.
            let mem = unsafe { *rows.member.add(i as usize) };
            let mut owns = false;
            // SAFETY: checks ownership.
            crate::try_status!(unsafe { sift_f2a_ent_owns(e, mem, r.scope_key, &mut owns, err) });
            if !owns || has_member(ed.own, ed.nown, mem) {
                continue;
            }
            // SAFETY: folds row into `sum`.
            crate::try_status!(unsafe { scube_add_row_inner(sum, rows, i, map, slot_cut, err) });
        }
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn nodes_cube(
    m: *const c_void,
    meta_flags: u32,
    slot_cut: *const [f64; 2],
    r: *const SiftScopeL2RootC,
    shape: SiftScopeShapeC,
    q: &SiftScopeQueryNeedsC,
    e: *const c_void,
    ed: &SiftScopeEditC,
    out: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let l1_meas = (meta_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
    // SAFETY: checks L1 eligibility.
    let l1_ok = unsafe { sift_f2a_scope_l1_can_serve(m, q) };
    // SAFETY: initializes `out`.
    let st = unsafe { scube_init_inner(out, shape, err) };
    if !st.is_ok() {
        return Err(st);
    }
    if !r.is_null() {
        // SAFETY: `r` is non-null.
        let rr = unsafe { &*r };
        for i in 0..rr.l1_count {
            let mut nd = SiftScopeL1NodeC::default();
            // SAFETY: reads L1 node.
            let st = unsafe { sift_f2a_scope_node_at(m, rr.l1_first + i, &mut nd, err) };
            if !st.is_ok() {
                return Err(st);
            }
            let has_dv = if l1_ok {
                // SAFETY: checks dead rows in node.
                unsafe { node_has_dead(m, &nd, e, err)? }
            } else {
                false
            };
            let has_rel = if l1_ok {
                let mut hit = false;
                // SAFETY: checks if node hits changed members.
                let st = unsafe {
                    sift_f2a_scope_node_hits_any(m, &nd, ed.changed, ed.nchanged, &mut hit, err)
                };
                if !st.is_ok() {
                    return Err(st);
                }
                hit
            } else {
                false
            };
            // SAFETY: classifies leaf coverage.
            let cov = unsafe { sift_f2a_derived_classify_leaf(l1_ok, false, has_dv, has_rel) };
            if cov != SIFT_COV_DIRECT {
                // SAFETY: scans live rows of node.
                let st = unsafe { scan_node(m, meta_flags, slot_cut, rr, &nd, q, e, ed, out, err) };
                if !st.is_ok() {
                    return Err(st);
                }
            } else {
                let mut c = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
                let mut got = false;
                // SAFETY: reads gross node cube.
                let st = unsafe {
                    sift_f2a_scope_node_gross_cube(m, &nd, q, c.as_mut_ptr(), &mut got, err)
                };
                if !st.is_ok() {
                    return Err(st);
                }
                if got {
                    // SAFETY: `c` initialized.
                    let mut c = unsafe { c.assume_init() };
                    let mst = if l1_meas {
                        // SAFETY: merges leaf measures.
                        unsafe { sift_rs_f2a_scube_merge_leaves(out, &c, err) }
                    } else {
                        // SAFETY: merges full cube.
                        unsafe { scube_merge_inner(out, &c, ptr::null(), err) }
                    };
                    // SAFETY: frees `c`.
                    unsafe { sift_scube_free(&mut c) };
                    if !mst.is_ok() {
                        return Err(mst);
                    }
                }
            }
        }
    }
    if ed.nown > 0 {
        let sp = span_month(q.month);
        let nown = ed.nown as usize;
        // SAFETY: allocates temporary cube array.
        let all = unsafe { palloc(nown * size_of::<SiftScopeCubeAccC>(), false) }
            .cast::<SiftScopeCubeAccC>();
        let mut has = vec![false; nown];
        // SAFETY: fetches member cubes via `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_f2a_ent_member_cubes(e, ed.own, ed.nown, sp, all, has.as_mut_ptr(), err)
        };
        if !st.is_ok() {
            // SAFETY: frees temporary array.
            unsafe { pfree(all.cast::<c_void>()) };
            return Err(st);
        }
        // SAFETY: merges member cubes into `out` and frees temporary array.
        let mst = unsafe { merge_and_free_cubes(out, all, &has, err) };
        if !mst.is_ok() {
            return Err(mst);
        }
    }
    Ok(true)
}
