use crate::c::CAbiHost;
use crate::f2::consts::{SIFT_F2S_SRC_CACHED_SLAB, SIFT_F2S_SRC_PART, SIFT_SMETA_LIST_CUBE};
use crate::f2::cube::abi::{SiftScopeEditC, SiftScopeGranRefC, SiftScopeL2RootC};
use crate::f2::cube::object::{sift_rs_f2a_scope_key_refs, sift_rs_f2a_scope_l2_find_ord};
use crate::f2::cube::overlay::{sift_rs_f2a_scope_overlay_classify, sift_scope_edit_free};
use crate::host::{show_heap_rows, show_slab};
use crate::scope::store::dv_rt::slot_dirty;
use crate::scope::store::ent_rt::sift_f2s_owns;
use crate::scope::store::list::cube::{
    CSiftScopeListCubeGroup, SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL,
};
use crate::scope::store::list::cube_overlay_scan::{
    GranScanCtx, SLC_OVERLAY_MAX_ROWS, extract_rowbuf_fact, overlay_builder, replacement_touches_list_cube,
};
use crate::scope::store::list::cube_rt::sift_f2b_hook_list_cube_detect;
use crate::scope::store::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_create};
use crate::scope::store::slot_abi::{sift_pg_w5a_rowbuf_free, sift_pg_w5a_rowbuf_new};
use crate::scope::store::slot_meta_rt::sift_f2s_granule_gone;
use crate::scope::store::structs::{CScopeParts, ScopeHandle};
use crate::shared::CRowBuf;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::list_cube::ListCubeBuilder;
use sift_f2_cube::shape::{scope_day_of, scope_month_of};
use sift_pg_base::guard::opt_slice;
use std::collections::{BTreeMap, HashMap, HashSet};

/// In-memory delta overlay for `SLC1` v2 list-cube execution under unmaintained deltas.
#[derive(Debug)]
pub struct ListCubeDeltaOverlay {
    pub add_raw: Option<Vec<u8>>,
    pub sub_raw: Option<Vec<u8>>,
    pub removed_members: HashMap<i64, Vec<i64>>,
    pub dead_member_days: HashSet<(i64, i64, i32)>,
    pub dirty_member_days: HashSet<(i64, i64, i32)>,
}

#[allow(clippy::too_many_arguments)]
fn add_fact_owned_keys(
    p_ptr: &CScopeParts,
    cube: &mut ListCubeBuilder,
    keys: &[i64],
    m: i64,
    tb: i32,
    es: &[[Option<&[u8]>; SIFT_SLC_MAX_STR]],
    ev: &[[Option<f64>; SIFT_SLC_MAX_VAL]],
) {
    if es.is_empty() {
        return;
    }
    for &sk in keys {
        if sift_f2s_owns(p_ptr, m, sk) {
            cube.add_fact(0, sk, m, tb, es, ev);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn add_fact_from_key_map(
    cube: &mut ListCubeBuilder,
    keys: &[i64],
    by_key: &HashMap<i64, Vec<i64>>,
    m: i64,
    tb: i32,
    es: &[[Option<&[u8]>; SIFT_SLC_MAX_STR]],
    ev: &[[Option<f64>; SIFT_SLC_MAX_VAL]],
) {
    for &sk in keys {
        if by_key.get(&sk).is_some_and(|v| v.binary_search(&m).is_ok()) {
            cube.add_fact(0, sk, m, tb, es, ev);
        }
    }
}

sift_pg_base::pg_plain_fns! {
    #[allow(clippy::too_many_arguments)]
    extract_and_add_rowbuf(p_ptr: &CScopeParts, added: &mut ListCubeBuilder, keys: &[i64], rb_ptr: *const CRowBuf, r: usize, grp: &CSiftScopeListCubeGroup, m: i64, tb: i32, elem_strs: &mut Vec<[Option<&[u8]>; SIFT_SLC_MAX_STR]>, elem_vals: &mut Vec<[Option<f64>; SIFT_SLC_MAX_VAL]>,) -> bool => { if rb_ptr.is_null() || !{ extract_rowbuf_fact(&*rb_ptr, r, grp, elem_strs, elem_vals) } { return false; } add_fact_owned_keys(p_ptr, added, keys, m, tb, elem_strs, elem_vals); true };
}

#[allow(clippy::too_many_arguments)]
pub fn list_cube_overlay(
    sc: &ScopeHandle,
    gi: u8,
    keys: &[i64],
    ranged: bool,
    t_lo: i32,
    t_hi: i32,
    is_day: bool,
) -> Result<Option<ListCubeDeltaOverlay>, sift_host::SiftError> {
    unsafe {
        if (sc.meta.hdr.flags & SIFT_SMETA_LIST_CUBE) == 0
            || sc.meta.list_cube.len() == 0
            || sc.source.parts().is_null()
            || keys.is_empty()
        {
            return Ok(None);
        }
        let p_ptr = sc.source.parts();
        let p = &*p_ptr;
        if (p.meta_dual_excl && !p.meta_excl_covered) || !p.is_bound() {
            return Ok(None);
        }
        let cfg = p.cfg();
        let mut groups = [CSiftScopeListCubeGroup::default(); SIFT_SLC_MAX_GROUPS];
        let ng = sift_f2b_hook_list_cube_detect(p.f2_store(), p.cfg(), &mut groups);
        if usize::from(gi) >= usize::from(ng) {
            return Ok(None);
        }
        let grp = groups[usize::from(gi)];
        if replacement_touches_list_cube(p, cfg, &grp) {
            return Ok(None);
        }

        let mut added_by_key: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut removed_by_key: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut all_added_members: Vec<i64> = Vec::new();
        let mut all_removed_members: Vec<i64> = Vec::new();
        let mut key_roots: Vec<(i64, SiftScopeL2RootC)> = Vec::new();

        for &sk in keys {
            let root = sift_rs_f2a_scope_l2_find_ord(&sc.meta, sk)?.map(|(_, root)| root);
            key_roots.extend(root.map(|root| (sk, root)));
            let r = root.as_ref().map_or(ptr::null(), ptr::from_ref);
            if sc.nchanged > 0 {
                let mut ed = SiftScopeEditC::default();
                sift_rs_f2a_scope_overlay_classify(
                    &sc.meta,
                    r.as_ref(),
                    sk,
                    sc.entity(),
                    sc.changed,
                    ptr::null(),
                    sc.nchanged,
                    &mut ed,
                )?;
                if !ed.exact {
                    sift_scope_edit_free(&mut ed);
                    return Ok(None);
                }
                let add_sl = opt_slice(ed.added, ed.nadded as usize);
                if !add_sl.is_empty() {
                    let mut v = add_sl.to_vec();
                    v.sort_unstable();
                    v.dedup();
                    all_added_members.extend_from_slice(&v);
                    added_by_key.insert(sk, v);
                }
                let rem_sl = opt_slice(ed.removed, ed.nremoved as usize);
                if !rem_sl.is_empty() {
                    let mut v = rem_sl.to_vec();
                    v.sort_unstable();
                    v.dedup();
                    all_removed_members.extend_from_slice(&v);
                    removed_by_key.insert(sk, v);
                }
                sift_scope_edit_free(&mut ed);
            }
        }
        all_added_members.sort_unstable();
        all_added_members.dedup();
        all_removed_members.sort_unstable();
        all_removed_members.dedup();

        let parent_cx = sift_host_current_mcxt();
        let mut gcx = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        if sift_pg_mcxt_create(
            sift_pg_base::pg::context(parent_cx),
            c"sift scope slc overlay".as_ptr(),
            false,
            &mut gcx,
            &mut eb,
        ) != SiftStatus::Ok
        {
            return Ok(None);
        }

        let mut added = overlay_builder(&grp, cfg, is_day);
        let mut removed = overlay_builder(&grp, cfg, is_day);
        let mut dirty_member_days: HashSet<(i64, i64, i32)> = HashSet::new();
        let mut ctx = GranScanCtx {
            p_ptr,
            cfg,
            grp: &grp,
            excl_leaf: p.excl_leaf,
            is_day,
            ranged,
            t_lo,
            t_hi,
            gcx,
            rows_used: 0,
        };

        let mut ok = true;

        let mut base_refs: Vec<u32> = Vec::new();
        if p.any_dirty || !all_removed_members.is_empty() {
            for (_, r) in &key_roots {
                let mut nrefs = 0u32;
                if sift_rs_f2a_scope_key_refs(&sc.meta, r, ptr::null_mut(), &mut nrefs).is_err() {
                    ok = false;
                    break;
                }
                if nrefs == 0 {
                    continue;
                }
                let mut refs = vec![SiftScopeGranRefC::default(); nrefs as usize];
                if sift_rs_f2a_scope_key_refs(&sc.meta, r, refs.as_mut_ptr(), &mut nrefs).is_err() {
                    ok = false;
                    break;
                }
                for rf in &refs[..(nrefs as usize)] {
                    base_refs.push(rf.global_granule_idx);
                }
            }
            base_refs.sort_unstable();
            base_refs.dedup();
        }

        // Source 1: Base-part gone rows (pending deletes / replaced) for surviving base members
        if ok && p.any_dirty {
            for &gidx in &base_refs {
                let (s, g) = (&*p_ptr).require_granule(gidx);
                if !slot_dirty(&*p_ptr, s)? {
                    continue;
                }
                let ords = sift_f2s_granule_gone(&*p_ptr, s, g);
                if ords.is_empty() {
                    continue;
                }
                match ctx.scan_granule(s, g, Some(ords), false, None, |m, tb, es, ev| {
                    for &sk in keys {
                        let is_added = added_by_key.get(&sk).is_some_and(|v| v.binary_search(&m).is_ok());
                        if !is_added && sift_f2s_owns(&*p_ptr, m, sk) {
                            removed.add_fact(0, sk, m, tb, es, ev);
                            dirty_member_days.insert((sk, m, tb));
                        }
                    }
                })? {
                    true => {}
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
        }

        // Source 2: Added rows (L0 tail / cached slabs / unlinked parts / replacement rows)
        if ok && !p.added.get().is_null() {
            let a = &*p.added.get();
            let af = &*p.added.get();
            let n = a.n as usize;
            let mut by_gran: BTreeMap<(u32, u32), Vec<u16>> = BTreeMap::new();
            let mut by_cslab: BTreeMap<u32, Vec<(usize, i64, i32)>> = BTreeMap::new();
            let mut elem_strs: Vec<[Option<&[u8]>; SIFT_SLC_MAX_STR]> = Vec::new();
            let mut elem_vals: Vec<[Option<f64>; SIFT_SLC_MAX_VAL]> = Vec::new();
            let time_s = sift_pg_base::guard::opt_slice(a.time, n);
            let time_null_s = sift_pg_base::guard::opt_slice(a.time_null, n);
            let row_s = sift_pg_base::guard::opt_slice(a.row, n);
            let member_s = sift_pg_base::guard::opt_slice(a.member, n);
            let src_s = sift_pg_base::guard::opt_slice(a.src, n);
            let g_s = sift_pg_base::guard::opt_slice(a.g, n);
            let bufs_s = sift_pg_base::guard::opt_slice(a.bufs, a.nbufs as usize);
            for i in 0..n {
                if !time_null_s.is_empty() && time_null_s[i] != 0 {
                    continue;
                }
                let tb = if is_day { scope_day_of(time_s[i]) } else { scope_month_of(time_s[i]) };
                if ranged && (tb < t_lo || tb > t_hi) {
                    continue;
                }
                let m = member_s[i];
                if !keys.iter().any(|&sk| sift_f2s_owns(&*p_ptr, m, sk)) {
                    continue;
                }
                let src = src_s[i];
                if (src & SIFT_F2S_SRC_CACHED_SLAB) != 0 {
                    by_cslab.entry(src & !SIFT_F2S_SRC_CACHED_SLAB).or_default().push((i, m, tb));
                } else if (src & SIFT_F2S_SRC_PART) == 0 {
                    ctx.rows_used += 1;
                    if ctx.rows_used > SLC_OVERLAY_MAX_ROWS || bufs_s.is_empty() {
                        ok = false;
                        break;
                    }
                    let rb_ptr = bufs_s[src as usize].cast::<CRowBuf>();
                    let r = (row_s[i]) as usize;
                    if !extract_and_add_rowbuf(
                        &*p_ptr,
                        &mut added,
                        keys,
                        rb_ptr,
                        r,
                        &grp,
                        m,
                        tb,
                        &mut elem_strs,
                        &mut elem_vals,
                    ) {
                        ok = false;
                        break;
                    }
                } else {
                    let slot_idx = src & !SIFT_F2S_SRC_PART;
                    let g = g_s[i];
                    let row_ord = row_s[i];
                    if row_ord > u32::from(u16::MAX) {
                        ok = false;
                        break;
                    }
                    by_gran.entry((slot_idx, g)).or_default().push(row_ord as u16);
                }
            }
            if ok && !by_cslab.is_empty() {
                let cslabs_s = sift_pg_base::guard::opt_slice(af.cslabs, af.ncslabs as usize);
                let tid_s = sift_pg_base::guard::opt_slice(af.tid, n);
                for (cidx, items) in by_cslab {
                    ctx.rows_used += items.len();
                    if ctx.rows_used > SLC_OVERLAY_MAX_ROWS || cslabs_s.is_empty() {
                        ok = false;
                        break;
                    }
                    let sref = &cslabs_s[cidx as usize];
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
                    let step_ok = (|| -> bool {
                        let mut rb = ptr::null_mut();
                        if sift_pg_w5a_rowbuf_new(p.store_ptr().cast(), &mut rb).is_err() || rb.is_null() {
                            return false;
                        }
                        let inner_ok = if sref.is_href {
                            if tid_s.is_empty() {
                                false
                            } else {
                                let want_tids: Vec<u64> = items.iter().map(|&(idx, _, _)| tid_s[idx]).collect();
                                if show_heap_rows(
                                    p.relation(),
                                    &p.store().spec,
                                    p.snap.as_ref(),
                                    &want_tids,
                                    &mut *rb.cast(),
                                )
                                .is_err()
                                {
                                    false
                                } else {
                                    let rb_tids =
                                        sift_pg_base::guard::opt_slice((&*rb).tid.cast_const(), (&*rb).n as usize);
                                    items.iter().all(|&(idx, m, tb)| {
                                        let want_t = tid_s[idx];
                                        rb_tids.iter().position(|&t| t == want_t).is_some_and(|pos| {
                                            extract_and_add_rowbuf(
                                                &*p_ptr,
                                                &mut added,
                                                keys,
                                                rb.cast(),
                                                pos,
                                                &grp,
                                                m,
                                                tb,
                                                &mut elem_strs,
                                                &mut elem_vals,
                                            )
                                        })
                                    })
                                }
                            }
                        } else {
                            let spec = &p.store().spec;
                            show_slab(
                                p.relation(),
                                sref.part_id,
                                sref.slab_blk,
                                spec,
                                p.snap.as_ref(),
                                None,
                                false,
                                &mut *rb.cast(),
                            )
                            .is_ok()
                                && items.iter().all(|&(idx, m, tb)| {
                                    extract_and_add_rowbuf(
                                        &*p_ptr,
                                        &mut added,
                                        keys,
                                        rb.cast(),
                                        (*a.row.add(idx)) as usize,
                                        &grp,
                                        m,
                                        tb,
                                        &mut elem_strs,
                                        &mut elem_vals,
                                    )
                                })
                        };
                        let _ = sift_pg_w5a_rowbuf_free(core::ptr::NonNull::new(rb));
                        inner_ok
                    })();
                    drop(_mcxt);
                    sift_pg_base::pg::mcxt::pg_mcxt_reset(gcx.cast());
                    if !step_ok {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                let total_slots = (p.n.get() + p.nadd).max(0) as u32;
                for ((slot_idx, g), mut ords) in by_gran {
                    if slot_idx >= total_slots {
                        ok = false;
                        break;
                    }
                    ords.sort_unstable();
                    ords.dedup();
                    let s = &p.slots()[slot_idx as usize];
                    match ctx.scan_granule(s, g, Some(&ords), false, None, |m, tb, es, ev| {
                        add_fact_owned_keys(&*p_ptr, &mut added, keys, m, tb, es, ev);
                    })? {
                        true => {}
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
            }
        }

        // Source 3a: Pair edits — removed members (all base rows, live or dead)
        if ok && !all_removed_members.is_empty() {
            for &gidx in &base_refs {
                let (s, g) = (&*p_ptr).require_granule(gidx);
                match ctx.scan_granule(s, g, None, false, Some(&all_removed_members), |m, tb, es, ev| {
                    add_fact_from_key_map(&mut removed, keys, &removed_by_key, m, tb, es, ev);
                })? {
                    true => {}
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
        }

        // Source 3b: Pair edits — added members (live base rows only)
        if ok && !all_added_members.is_empty() {
            for si in 0..p.n.get().max(0) as usize {
                let s = &p.slots()[si];
                let ng_slot = s.ng;
                for g in 0..ng_slot {
                    match ctx.scan_granule(s, g, None, true, Some(&all_added_members), |m, tb, es, ev| {
                        add_fact_from_key_map(&mut added, keys, &added_by_key, m, tb, es, ev);
                    })? {
                        true => {}
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok {
                    break;
                }
            }
        }

        let mut dead_member_days: HashSet<(i64, i64, i32)> = HashSet::new();
        if ok && !dirty_member_days.is_empty() {
            let mut probe_mems: Vec<i64> = dirty_member_days.iter().map(|&(_, m, _)| m).collect();
            probe_mems.sort_unstable();
            probe_mems.dedup();
            if let Some(live_md) = ctx.collect_live_member_days(&base_refs, &probe_mems)? {
                dirty_member_days.retain(|&(sk, m, tb)| {
                    if !live_md.contains(&(m, tb)) {
                        dead_member_days.insert((sk, m, tb));
                        false
                    } else {
                        true
                    }
                });
            } else {
                ok = false;
            }
        }

        sift_pg_base::pg::mcxt::pg_mcxt_delete(gcx.cast());
        if !ok {
            return Ok(None);
        }
        build_overlay_from_parts(
            added.finish(Some(&CAbiHost)),
            removed.finish(Some(&CAbiHost)),
            removed_by_key,
            dead_member_days,
            dirty_member_days,
        )
    }
}

fn build_overlay_from_parts(
    add_res: Result<Option<Vec<u8>>, sift_host::SiftError>,
    sub_res: Result<Option<Vec<u8>>, sift_host::SiftError>,
    removed_members: HashMap<i64, Vec<i64>>,
    dead_member_days: HashSet<(i64, i64, i32)>,
    dirty_member_days: HashSet<(i64, i64, i32)>,
) -> Result<Option<ListCubeDeltaOverlay>, sift_host::SiftError> {
    Ok(Some(ListCubeDeltaOverlay {
        add_raw: add_res?,
        sub_raw: sub_res?,
        removed_members,
        dead_member_days,
        dirty_member_days,
    }))
}

#[test]
fn overlay_finish_error_is_propagated() {
    assert!(
        build_overlay_from_parts(
            Err(sift_host::SiftError::canceled()),
            Ok(None),
            HashMap::new(),
            HashSet::new(),
            HashSet::new(),
        )
        .is_err()
    );
    assert!(
        build_overlay_from_parts(
            Ok(None),
            Err(sift_host::SiftError::canceled()),
            HashMap::new(),
            HashSet::new(),
            HashSet::new(),
        )
        .is_err()
    );
}
