use crate::f2::consts::{SIFT_F2S_SRC_CACHED_SLAB, SIFT_F2S_SRC_PART, SIFT_SMETA_LIST_CUBE};
use crate::f2::cube::abi::{SiftScopeEditC, SiftScopeGranRefC, SiftScopeL2RootC};
use crate::f2::cube::object::{sift_rs_f2a_scope_key_refs, sift_rs_f2a_scope_l2_find_ord};
use crate::f2::cube::overlay::{sift_rs_f2a_scope_overlay_classify, sift_scope_edit_free};
use crate::host::{
    sift_rs_slc_builder_add_fact, sift_rs_slc_builder_drop, sift_rs_slc_builder_new,
};
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::dv_rt::sift_f2b_hook_slot_dirty_run;
use crate::scope::store::ent_rt::sift_f2s_owns;
use crate::scope::store::list::cube::{
    CSiftScopeListCubeGroup, SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL,
};
use crate::scope::store::list::cube_overlay_scan::{
    GranScanCtx, SLC_OVERLAY_MAX_ROWS, configure_overlay_builder, extract_rowbuf_fact,
    finish_overlay_builder, replacement_touches_list_cube,
};
use crate::scope::store::list::cube_rt::sift_f2b_hook_list_cube_detect;
use crate::scope::store::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_create};
use crate::scope::store::slot_abi::{
    CScopeRowSetFull, sift_pg_w5a_href_rows, sift_pg_w5a_l0_slab_read, sift_pg_w5a_rowbuf_free,
    sift_pg_w5a_rowbuf_new,
};
use crate::scope::store::slot_meta_rt::sift_f2s_granule_gone;
use crate::scope::store::slot_rt::sift_f2s_slot_of;
use crate::scope::store::structs::{CScopeHandle, CScopeParts};
use crate::shared::{CListCubeGroup, CRowBuf};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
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
unsafe fn add_fact_owned_keys(
    p_ptr: *mut CScopeParts,
    lcb: *mut u8,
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
        if unsafe { sift_f2s_owns(p_ptr, m, sk) } {
            unsafe { sift_rs_slc_builder_add_fact(lcb.cast(), 0, sk, m, tb, es, ev) };
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn add_fact_from_key_map(
    lcb: *mut u8,
    keys: &[i64],
    by_key: &HashMap<i64, Vec<i64>>,
    m: i64,
    tb: i32,
    es: &[[Option<&[u8]>; SIFT_SLC_MAX_STR]],
    ev: &[[Option<f64>; SIFT_SLC_MAX_VAL]],
) {
    for &sk in keys {
        if by_key.get(&sk).is_some_and(|v| v.binary_search(&m).is_ok()) {
            unsafe { sift_rs_slc_builder_add_fact(lcb.cast(), 0, sk, m, tb, es, ev) };
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn extract_and_add_rowbuf(
    p_ptr: *mut CScopeParts,
    add_lcb: *mut u8,
    keys: &[i64],
    rb_ptr: *const CRowBuf,
    r: usize,
    grp: &CSiftScopeListCubeGroup,
    m: i64,
    tb: i32,
    elem_strs: &mut Vec<[Option<&[u8]>; SIFT_SLC_MAX_STR]>,
    elem_vals: &mut Vec<[Option<f64>; SIFT_SLC_MAX_VAL]>,
) -> bool {
    if rb_ptr.is_null() || !unsafe { extract_rowbuf_fact(rb_ptr, r, grp, elem_strs, elem_vals) } {
        return false;
    }
    unsafe { add_fact_owned_keys(p_ptr, add_lcb, keys, m, tb, elem_strs, elem_vals) };
    true
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2b_hook_list_cube_overlay(
    sc_ptr: *const CScopeHandle,
    gi: u8,
    keys: &[i64],
    ranged: bool,
    t_lo: i32,
    t_hi: i32,
    is_day: bool,
) -> Option<ListCubeDeltaOverlay> {
    unsafe {
        let sc = &*sc_ptr;
        if (sc.meta.hdr.flags & SIFT_SMETA_LIST_CUBE) == 0
            || sc.meta.list_cube.len == 0
            || sc.source_arg.is_null()
            || keys.is_empty()
        {
            return None;
        }
        let p_ptr = sc.source_arg.cast::<CScopeParts>();
        let p = &*p_ptr;
        if (p.meta_dual_excl && !p.meta_excl_covered) || p.sc.is_null() || p.store.is_null() {
            return None;
        }
        let cfg = &*p.sc.cast::<CScopeCfgFull>();
        let mut groups = [CSiftScopeListCubeGroup::default(); SIFT_SLC_MAX_GROUPS];
        let ng = sift_f2b_hook_list_cube_detect(p.store, p.sc.cast(), groups.as_mut_ptr());
        if usize::from(gi) >= usize::from(ng) {
            return None;
        }
        let grp = groups[usize::from(gi)];
        if replacement_touches_list_cube(p, cfg, &grp) {
            return None;
        }

        let mut added_by_key: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut removed_by_key: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut all_added_members: Vec<i64> = Vec::new();
        let mut all_removed_members: Vec<i64> = Vec::new();
        let mut key_roots: Vec<(i64, SiftScopeL2RootC)> = Vec::new();

        for &sk in keys {
            let mut rbuf = SiftScopeL2RootC::default();
            let mut r: *const SiftScopeL2RootC = ptr::null();
            sift_rs_f2a_scope_l2_find_ord(&sc.meta, sk, &mut rbuf, ptr::null_mut(), &mut r).ok()?;
            if !r.is_null() {
                key_roots.push((sk, *r));
            }
            if sc.nchanged > 0 {
                let mut ed = SiftScopeEditC::default();
                sift_rs_f2a_scope_overlay_classify(
                    &sc.meta,
                    r,
                    sk,
                    (&raw const sc.entity).cast(),
                    sc.changed,
                    ptr::null(),
                    sc.nchanged,
                    &mut ed,
                )
                .ok()?;
                if !ed.exact {
                    sift_scope_edit_free(&mut ed);
                    return None;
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
            parent_cx,
            c"sift scope slc overlay".as_ptr(),
            false,
            &mut gcx,
            &mut eb,
        ) != SiftStatus::Ok
        {
            return None;
        }

        let grp_sl = {
            let ptr: *const CListCubeGroup = ptr::from_ref(&grp).cast();
            opt_slice(ptr, 1)
        };
        let add_lcb = sift_rs_slc_builder_new(grp_sl, 1);
        let sub_lcb = sift_rs_slc_builder_new(grp_sl, 1);
        configure_overlay_builder(add_lcb.cast(), &grp, cfg, is_day);
        configure_overlay_builder(sub_lcb.cast(), &grp, cfg, is_day);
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
                let mut g = 0u32;
                let s_ptr = sift_f2s_slot_of(p_ptr, gidx, &mut g);
                if s_ptr.is_null() {
                    continue;
                }
                let mut dirty = false;
                if sift_f2b_hook_slot_dirty_run(p_ptr, s_ptr, &mut dirty).is_err() {
                    ok = false;
                    break;
                }
                if !dirty {
                    continue;
                }
                let mut ords_ptr = ptr::null();
                let nd = sift_f2s_granule_gone(p_ptr, s_ptr, g, &mut ords_ptr);
                if nd == 0 {
                    continue;
                }
                let ords = opt_slice(ords_ptr, nd as usize);
                match ctx.scan_granule(s_ptr, g, Some(ords), false, None, |m, tb, es, ev| {
                    for &sk in keys {
                        let is_added = added_by_key
                            .get(&sk)
                            .is_some_and(|v| v.binary_search(&m).is_ok());
                        if !is_added && sift_f2s_owns(p_ptr, m, sk) {
                            sift_rs_slc_builder_add_fact(sub_lcb, 0, sk, m, tb, es, ev);
                            dirty_member_days.insert((sk, m, tb));
                        }
                    }
                }) {
                    Ok(true) => {}
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
        }

        // Source 2: Added rows (L0 tail / cached slabs / unlinked parts / replacement rows)
        if ok && !p.added.is_null() {
            let a = &*p.added;
            let af = &*p.added.cast::<CScopeRowSetFull>();
            let n = a.n as usize;
            let mut by_gran: BTreeMap<(u32, u32), Vec<u16>> = BTreeMap::new();
            let mut by_cslab: BTreeMap<u32, Vec<(usize, i64, i32)>> = BTreeMap::new();
            let mut elem_strs: Vec<[Option<&[u8]>; SIFT_SLC_MAX_STR]> = Vec::new();
            let mut elem_vals: Vec<[Option<f64>; SIFT_SLC_MAX_VAL]> = Vec::new();
            let time_s = sift_pg_base::guard::opt_slice(a.time, n);
            let row_s = sift_pg_base::guard::opt_slice(a.row, n);
            let member_s = sift_pg_base::guard::opt_slice(a.member, n);
            let src_s = sift_pg_base::guard::opt_slice(a.src, n);
            let g_s = sift_pg_base::guard::opt_slice(a.g, n);
            for i in 0..n {
                if !a.time_null.is_null() && *a.time_null.add(i) != 0 {
                    continue;
                }
                let tb = if is_day {
                    scope_day_of(time_s[i])
                } else {
                    scope_month_of(time_s[i])
                };
                if ranged && (tb < t_lo || tb > t_hi) {
                    continue;
                }
                let m = member_s[i];
                if !keys.iter().any(|&sk| sift_f2s_owns(p_ptr, m, sk)) {
                    continue;
                }
                let src = src_s[i];
                if (src & SIFT_F2S_SRC_CACHED_SLAB) != 0 {
                    by_cslab
                        .entry(src & !SIFT_F2S_SRC_CACHED_SLAB)
                        .or_default()
                        .push((i, m, tb));
                } else if (src & SIFT_F2S_SRC_PART) == 0 {
                    ctx.rows_used += 1;
                    if ctx.rows_used > SLC_OVERLAY_MAX_ROWS || a.bufs.is_null() {
                        ok = false;
                        break;
                    }
                    let rb_ptr = (*a.bufs.add(src as usize)).cast::<CRowBuf>();
                    let r = (row_s[i]) as usize;
                    if !extract_and_add_rowbuf(
                        p_ptr,
                        add_lcb.cast(),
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
                    by_gran
                        .entry((slot_idx, g))
                        .or_default()
                        .push(row_ord as u16);
                }
            }
            if ok && !by_cslab.is_empty() {
                for (cidx, items) in by_cslab {
                    ctx.rows_used += items.len();
                    if ctx.rows_used > SLC_OVERLAY_MAX_ROWS || af.cslabs.is_null() {
                        ok = false;
                        break;
                    }
                    let sref = &*af.cslabs.add(cidx as usize);
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
                    let step_ok = (|| -> bool {
                        let mut rb = ptr::null_mut();
                        if sift_pg_w5a_rowbuf_new(p.store.cast(), &mut rb).is_err() || rb.is_null()
                        {
                            return false;
                        }
                        let inner_ok = if sref.is_href {
                            if af.tid.is_null() {
                                false
                            } else {
                                let want_tids: Vec<u64> =
                                    items.iter().map(|&(idx, _, _)| *af.tid.add(idx)).collect();
                                if sift_pg_w5a_href_rows(
                                    p.rel,
                                    p.snap,
                                    &want_tids,
                                    want_tids.len() as u32,
                                    rb,
                                )
                                .is_err()
                                {
                                    false
                                } else {
                                    let rb_tid = (*rb).tid.cast_const();
                                    let rb_n = (*rb).n as usize;
                                    items.iter().all(|&(idx, m, tb)| {
                                        let want_t = *af.tid.add(idx);
                                        (0..rb_n)
                                            .position(|k| *rb_tid.add(k) == want_t)
                                            .is_some_and(|pos| {
                                                extract_and_add_rowbuf(
                                                    p_ptr,
                                                    add_lcb.cast(),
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
                            let mut href = false;
                            sift_pg_w5a_l0_slab_read(
                                p.rel,
                                sref.part_id,
                                sref.slab_blk,
                                rb,
                                p.store.cast(),
                                p.snap,
                                &mut href,
                            )
                            .is_ok()
                                && items.iter().all(|&(idx, m, tb)| {
                                    extract_and_add_rowbuf(
                                        p_ptr,
                                        add_lcb.cast(),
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
                        let _ = sift_pg_w5a_rowbuf_free(rb);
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
                let total_slots = (p.n + p.nadd).max(0) as u32;
                for ((slot_idx, g), mut ords) in by_gran {
                    if slot_idx >= total_slots {
                        ok = false;
                        break;
                    }
                    ords.sort_unstable();
                    ords.dedup();
                    let s_ptr = p.s.add(slot_idx as usize);
                    match ctx.scan_granule(s_ptr, g, Some(&ords), false, None, |m, tb, es, ev| {
                        add_fact_owned_keys(p_ptr, add_lcb.cast(), keys, m, tb, es, ev);
                    }) {
                        Ok(true) => {}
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
                let mut g = 0u32;
                let s_ptr = sift_f2s_slot_of(p_ptr, gidx, &mut g);
                if s_ptr.is_null() {
                    continue;
                }
                match ctx.scan_granule(
                    s_ptr,
                    g,
                    None,
                    false,
                    Some(&all_removed_members),
                    |m, tb, es, ev| {
                        add_fact_from_key_map(sub_lcb.cast(), keys, &removed_by_key, m, tb, es, ev);
                    },
                ) {
                    Ok(true) => {}
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
        }

        // Source 3b: Pair edits — added members (live base rows only)
        if ok && !all_added_members.is_empty() {
            for si in 0..p.n.max(0) as usize {
                let s_ptr = p.s.add(si);
                let ng_slot = (*s_ptr).ng;
                for g in 0..ng_slot {
                    match ctx.scan_granule(
                        s_ptr,
                        g,
                        None,
                        true,
                        Some(&all_added_members),
                        |m, tb, es, ev| {
                            add_fact_from_key_map(
                                add_lcb.cast(),
                                keys,
                                &added_by_key,
                                m,
                                tb,
                                es,
                                ev,
                            );
                        },
                    ) {
                        Ok(true) => {}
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
            if let Some(live_md) = ctx.collect_live_member_days(&base_refs, &probe_mems) {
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
            sift_rs_slc_builder_drop(add_lcb);
            sift_rs_slc_builder_drop(sub_lcb);
            return None;
        }
        let add_raw = finish_overlay_builder(add_lcb.cast());
        let sub_raw = finish_overlay_builder(sub_lcb.cast());
        Some(ListCubeDeltaOverlay {
            add_raw,
            sub_raw,
            removed_members: removed_by_key,
            dead_member_days,
            dirty_member_days,
        })
    }
}
