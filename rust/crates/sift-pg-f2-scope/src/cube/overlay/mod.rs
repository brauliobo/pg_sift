use crate::f2::cube::abi::{
    SIFT_L1_HAS_BLOOM, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_PATCH_MEMBERS,
    SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_NULL_FILTERED, SiftScopeCubeAccC,
    SiftScopeDeltaStatsC, SiftScopeEditC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC,
    SiftScopeQueryNeedsC, SiftScopeRowsC, SiftScopeRowsFullC, SiftScopeShapeC, SiftScopeSpanC,
    sift_f2a_derived_classify_leaf, sift_f2a_ent_added_cube, sift_f2a_ent_dead_count,
    sift_f2a_ent_granule_rows, sift_f2a_ent_member_cubes, sift_f2a_ent_old_owns, sift_f2a_ent_owns,
    sift_f2a_ent_part_dirty, sift_f2a_ent_strides, sift_f2a_meta_overlay_info,
    sift_f2a_monthmap_granules, sift_f2a_monthmap_ngranules, sift_f2a_scope_cube_live,
    sift_f2a_scope_cube_patch, sift_f2a_scope_gidx_part, sift_f2a_scope_key_gross_cube,
    sift_f2a_scope_key_refs, sift_f2a_scope_l1_can_serve, sift_f2a_scope_node_at,
    sift_f2a_scope_node_gross_cube, sift_f2a_scope_node_has_member, sift_f2a_scope_node_hits_any,
    sift_f2a_scope_node_refs,
};
use crate::f2::cube::cube::{
    scope_month_of, scube_add_row_inner, scube_init_inner, scube_merge_inner, sift_scube_free,
};
use crate::f2::cube::dayblock::sift_rs_f2a_scube_merge_leaves;
use crate::f2::cube::{palloc, pfree, set_err};
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostScopeEntity, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub(super) unsafe fn merge_and_free_cubes(
    dst: *mut SiftScopeCubeAccC,
    cubes: *mut SiftScopeCubeAccC,
    has: &[bool],
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut mst = SiftStatus::Ok;
        for (i, &h) in has.iter().enumerate() {
            if h {
                let cptr = cubes.add(i);
                if mst.is_ok() {
                    mst = scube_merge_inner(dst, cptr, ptr::null(), err);
                }
                sift_scube_free(cptr);
            }
        }
        pfree(cubes);
        mst
    }
}
pub(crate) mod apply;
pub use apply::{
    SiftRsF2aScopeOverlayKeyCubeArgs, SiftRsF2aScopeOverlaySliceArgs,
    sift_rs_f2a_scope_overlay_key_cube, sift_rs_f2a_scope_overlay_slice,
};
#[derive(Copy, Clone, Eq, PartialEq)]
enum OldMember {
    No,
    Yes,
    Maybe,
}
use crate::f2::cube::common::{SIFT_COV_DIRECT, SIFT_PATCH_OK};
#[inline]
fn span_empty(s: &SiftScopeSpanC) -> bool {
    !s.all && !s.hi_open && s.lo >= s.hi
}
#[inline]
pub(crate) fn span_meets(s: &SiftScopeSpanC, lo: i64, hi: i64) -> bool {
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
use crate::f2::cube::delta::span_month;
#[inline]
fn span_last_month(s: &SiftScopeSpanC) -> i32 {
    if s.hi_open {
        scope_month_of(i64::MAX)
    } else {
        scope_month_of(s.hi - 1)
    }
}
unsafe fn old_member(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    e: *const HostScopeEntity,
    key: i64,
    member: i64,
    err: *mut SiftErrBuf,
) -> Result<OldMember, SiftStatus> {
    unsafe {
        if !r.is_null() {
            let (mut answered, mut owns) = (false, false);
            crate::check_status(sift_f2a_ent_old_owns(
                e,
                member,
                key,
                &mut answered,
                &mut owns,
                err,
            ))?;
            if answered {
                return Ok(if owns { OldMember::Yes } else { OldMember::No });
            }
            let rr = &*r;
            let mut seen = OldMember::No;
            for i in 0..rr.l1_count {
                let mut nd = SiftScopeL1NodeC::default();
                crate::check_status(sift_f2a_scope_node_at(m, rr.l1_first + i, &mut nd, err))?;
                let mut has = false;
                crate::check_status(sift_f2a_scope_node_has_member(
                    m, &nd, member, &mut has, err,
                ))?;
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
}
#[derive(Debug)]
pub struct SiftRsF2aScopeOverlayClassifyArgs {
    pub m: *const crate::cube::abi::SiftScopeMetaC,
    pub r: *const SiftScopeL2RootC,
    pub key: i64,
    pub e: *const HostScopeEntity,
    pub changed: *const i64,
    pub kept: *const bool,
    pub n: u32,
    pub out: *mut SiftScopeEditC,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_scope_overlay_classify(
    SiftRsF2aScopeOverlayClassifyArgs {
        m,
        r,
        key,
        e,
        changed,
        kept,
        n,
        out,
        err,
    }: SiftRsF2aScopeOverlayClassifyArgs,
) -> SiftStatus {
    unsafe {
        let alloc_bytes = (n.max(1) as usize) * size_of::<i64>();
        let (ch_p, own_p, add_p, rem_p) = (
            palloc(alloc_bytes, false).cast::<i64>(),
            palloc(alloc_bytes, false).cast::<i64>(),
            palloc(alloc_bytes, false).cast::<i64>(),
            palloc(alloc_bytes, false).cast::<i64>(),
        );
        let or = {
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
                if *kept.add(i as usize) {
                    continue;
                }
            }
            let mem = *changed.add(i as usize);
            let mut own = false;
            crate::try_status!(sift_f2a_ent_owns(e, mem, key, &mut own, err));
            let was = sift_pg_base::try_status!(value, old_member(m, r, e, key, mem, err));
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
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_scope_edit_free(ed: *mut SiftScopeEditC) {
    if ed.is_null() {
        return;
    }
    unsafe {
        pfree((*ed).changed);
        pfree((*ed).own);
        pfree((*ed).added);
        pfree((*ed).removed);
        ptr::write_bytes(ed, 0, 1);
    }
}
#[inline]
fn has_member(v: &[i64], n: u32, x: i64) -> bool {
    if n == 0 || v.is_empty() {
        return false;
    }
    let sl = v;
    sl.binary_search(&x).is_ok()
}
pub(crate) unsafe fn for_each_node_part_gen(
    m: *const crate::cube::abi::SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    err: *mut SiftErrBuf,
    mut on_gen: impl FnMut(u32, u64) -> Result<bool, SiftStatus>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let mut n = 0u32;
        crate::check_status(sift_f2a_scope_node_refs(
            m,
            nd,
            refs.as_mut_ptr(),
            &mut n,
            &mut *err,
        ))?;
        for gr in &refs[..n as usize] {
            let (mut gen_val, mut id, mut found) = (0u64, 0u32, false);
            crate::check_status(sift_f2a_scope_gidx_part(
                m,
                gr.global_granule_idx,
                &mut gen_val,
                &mut id,
                &mut found,
                &mut *err,
            ))?;
            if found && !on_gen(gr.global_granule_idx, gen_val)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
unsafe fn node_has_dead(
    m: *const crate::cube::abi::SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    e: *const HostScopeEntity,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let all_clean = unsafe {
        for_each_node_part_gen(m, nd, err, |gidx, gen_val| {
            let mut dirty = false;
            crate::check_status(sift_f2a_ent_part_dirty(e, gen_val, &mut dirty, &mut *err))?;
            if !dirty {
                return Ok(true);
            }
            let (mut nrows, mut dead) = (0u32, 0u32);
            crate::check_status(sift_f2a_ent_dead_count(
                e, gidx, &mut nrows, &mut dead, &mut *err,
            ))?;
            Ok(dead == 0)
        })?
    };
    Ok(!all_clean)
}
#[inline]
unsafe fn row_wanted(rows: &SiftScopeRowsC, i: usize, dead: *const u8, month: i32) -> bool {
    unsafe {
        if !dead.is_null() {
            if *dead.add(i) != 0 {
                return false;
            }
        }
        if !rows.excluded.is_null() {
            if *rows.excluded.add(i) != 0 {
                return false;
            }
        }
        if !rows.member_null.is_null() {
            if *rows.member_null.add(i) != 0 {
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
            if *rows.time_null.add(i) != 0 {
                return false;
            }
        }
        scope_month_of(*rows.time.add(i)) == month
    }
}
struct ScanNodeArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    m: *const crate::cube::abi::SiftScopeMetaC,
    meta_flags: u32,
    slot_cut: *const [f64; 2],
    r: &'a0 SiftScopeL2RootC,
    nd: &'a1 SiftScopeL1NodeC,
    q: &'a2 SiftScopeQueryNeedsC,
    e: *const HostScopeEntity,
    ed: &'a3 SiftScopeEditC,
    sum: *mut SiftScopeCubeAccC,
    err: &'a4 mut SiftErrBuf,
}
unsafe fn scan_node(
    ScanNodeArgs {
        m,
        meta_flags,
        slot_cut,
        r,
        nd,
        q,
        e,
        ed,
        sum,
        err,
    }: ScanNodeArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let mut n = 0u32;
        crate::try_status!(sift_f2a_scope_node_refs(
            m,
            nd,
            refs.as_mut_ptr(),
            &mut n,
            err
        ));
        let want_filter = (meta_flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0
            && !q.unfiltered_excl;
        for gr in &refs[..n as usize] {
            let mut rows: SiftScopeRowsFullC = FromZeros::new_zeroed();
            let rows = {
                let p = &raw mut rows;
                (*p).want_filter = want_filter;
                (*p).has_need = q.has_need;
                (*p).need = q.need;
                &mut rows
            };
            let (mut dead, mut map) = (ptr::null(), ptr::null());
            crate::try_status!(sift_f2a_ent_granule_rows(
                e,
                gr.global_granule_idx,
                rows,
                &mut dead,
                &mut map,
                err
            ));
            let rows = rows.as_rows();
            for i in 0..rows.n {
                if !(row_wanted(rows, i as usize, dead, q.month)) {
                    continue;
                }
                let mem = *rows.member.add(i as usize);
                let mut owns = false;
                crate::try_status!(sift_f2a_ent_owns(e, mem, r.scope_key, &mut owns, err));
                if !owns || has_member(opt_slice(ed.own, ed.nown as usize), ed.nown, mem) {
                    continue;
                }
                crate::try_status!(scube_add_row_inner(sum, rows, i, map, slot_cut, err));
            }
        }
        SiftStatus::Ok
    }
}
pub(crate) struct NodesCubeArgs<'a0, 'a1, 'a2> {
    pub(crate) m: *const crate::cube::abi::SiftScopeMetaC,
    pub(crate) meta_flags: u32,
    pub(crate) slot_cut: *const [f64; 2],
    pub(crate) r: *const SiftScopeL2RootC,
    pub(crate) shape: SiftScopeShapeC,
    pub(crate) q: &'a0 SiftScopeQueryNeedsC,
    pub(crate) e: *const HostScopeEntity,
    pub(crate) ed: &'a1 SiftScopeEditC,
    pub(crate) out: *mut SiftScopeCubeAccC,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
unsafe fn nodes_cube(
    NodesCubeArgs {
        m,
        meta_flags,
        slot_cut,
        r,
        shape,
        q,
        e,
        ed,
        out,
        err,
    }: NodesCubeArgs<'_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let l1_meas = (meta_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
        let l1_ok = sift_f2a_scope_l1_can_serve(&*m, q);
        crate::check_status(scube_init_inner(out, shape, err))?;
        if !r.is_null() {
            let rr = &*r;
            for i in 0..rr.l1_count {
                let mut nd = SiftScopeL1NodeC::default();
                crate::check_status(sift_f2a_scope_node_at(m, rr.l1_first + i, &mut nd, err))?;
                let has_dv = if l1_ok {
                    node_has_dead(m, &nd, e, err)?
                } else {
                    false
                };
                let has_rel = if l1_ok {
                    let mut hit = false;
                    crate::check_status(sift_f2a_scope_node_hits_any(
                        m,
                        &nd,
                        sift_pg_base::guard::opt_slice(ed.changed, ed.nchanged as usize),
                        ed.nchanged,
                        &mut hit,
                        err,
                    ))?;
                    hit
                } else {
                    false
                };
                let cov = sift_f2a_derived_classify_leaf(l1_ok, false, has_dv, has_rel);
                if cov != SIFT_COV_DIRECT {
                    crate::check_status(scan_node(ScanNodeArgs {
                        m,
                        meta_flags,
                        slot_cut,
                        r: rr,
                        nd: &nd,
                        q,
                        e,
                        ed,
                        sum: out,
                        err,
                    }))?;
                } else {
                    let mut c: SiftScopeCubeAccC = FromZeros::new_zeroed();
                    let mut got = false;
                    crate::check_status(sift_f2a_scope_node_gross_cube(
                        m, &nd, q, &raw mut c, &mut got, err,
                    ))?;
                    if got {
                        let mst = if l1_meas {
                            sift_rs_f2a_scube_merge_leaves(out, &c, err)
                        } else {
                            scube_merge_inner(out, &c, ptr::null(), err)
                        };
                        sift_scube_free(&mut c);
                        mst.into_result()?;
                    }
                }
            }
        }
        if ed.nown > 0 {
            let sp = span_month(q.month);
            let nown = ed.nown as usize;
            let all =
                palloc(nown * size_of::<SiftScopeCubeAccC>(), false).cast::<SiftScopeCubeAccC>();
            let mut has = vec![false; nown];
            let st = sift_f2a_ent_member_cubes(e, ed.own, ed.nown, sp, all, has.as_mut_ptr(), err);
            if !st.is_ok() {
                pfree(all);
                return Err(st);
            }
            let mst = merge_and_free_cubes(out, all, &has, err);
            mst.into_result()?;
        }
        Ok(true)
    }
}
