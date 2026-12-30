use super::*;
use crate::f2::cube::abi::{SiftScopeCubeAccC, SiftScopeNeedMaskC, SiftScopeReadMaskC};
use crate::f2::cube::mask::sift_rmask_want_span;
use crate::host::sift_pin_cache_unpin;
use crate::scope::store::INVALID_BLOCK_NUMBER;
use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::cfg::structs::{CScopeCfgFull, base_measures_of};
use crate::scope::store::cow::api::{
    sift_scope_dv_delta_put, sift_scope_live_cube_get, sift_scope_live_cube_put,
};
use crate::scope::store::delta::api::{
    sift_f2s_decode_dv_granules, sift_f2s_dv_entry_rows, sift_f2s_sink_add, sift_f2s_slot_dirty,
};
use crate::scope::store::ent_rt::sift_f2s_owns;
use crate::scope::store::hot_cache::{CSiftDvDeltaKey, CSiftLiveCubeKey};
use crate::scope::store::hot_cache_mvcc::sift_scope_dv_delta_get;
use crate::scope::store::over::core::{CSiftMeasMask, span_has};
use crate::scope::store::over::exec::{DvSigStampFfi, sift_rs_f2b_live_dv_sig};
use crate::scope::store::over::rowset::{sift_rs_f2b_dv_entry_alloc, sift_rs_f2b_match_slab_tids};
use crate::scope::store::pg::sift_pg_over_dv_meta_excludes;
use crate::scope::store::pg_leaf::{
    sift_host_current_mcxt, sift_pg_invariant_fail, sift_pg_mcxt_create,
};
use crate::scope::store::query_rt::{sift_pg_vis_part_inserts_settled, sift_pg_vis_snap_xmin};
use crate::scope::store::slot_abi::{
    CCachedSlabRef, CScopeAdded, CScopeRowSetFull, CScopeSlotFull, OFF_PARTS_LIVE_ALL_SETTLED,
    OFF_PARTS_LIVE_DV_SIG, OFF_PARTS_LIVE_SETTLED_AFTER, OFF_PARTS_LIVE_SIG_READY, parts_field,
    sift_pg_w5a_f2_rel_hash, sift_pg_w5a_href_rows, sift_pg_w5a_l0_slab_read,
    sift_pg_w5a_part_set_read_page, sift_pg_w5a_read_mask, sift_pg_w5a_rowbuf_copy_cells,
    sift_pg_w5a_rowbuf_free, sift_pg_w5a_rowbuf_new, sift_pg_w5a_xs_bypass, slot_part_open,
};
use crate::scope::store::slot_meta_rt::{sift_f2s_granule_gone, sift_f2s_slot_dv};
use crate::scope::store::structs::{CScopeDvDeltaEntry, CScopeParts};
use crate::scope::store::types::sift_pg_rel_locator_copy;
use crate::shared::{SiftCachePin, SiftMeasMaskC};
use core::ffi::c_void;
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
use std::collections::HashSet;
unsafe fn cached_slab_cells_inner(
    p_ptr: *mut CScopeParts,
    sref_ptr: &CCachedSlabRef,
    order: *const *const CScopeAdded,
    count: i32,
    base: *const CScopeAdded,
    leaves: *const i32,
    nleaves: i32,
    cells: *mut u8,
    out: *mut sift_abi::HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = &*p_ptr;
        let (a, sref) = (&*p.added.cast::<CScopeRowSetFull>(), sref_ptr);
        let mut rb = ptr::null_mut();
        sift_pg_w5a_rowbuf_new(p.store.cast(), &mut rb)?;
        let cnt = count.max(0) as usize;
        let cell_stride = (nleaves as usize) * 32;
        if sref.is_href {
            let want_tids: Vec<u64> = (0..cnt)
                .map(|q| *a.tid.add((*(*order.add(q))).row as usize))
                .collect();
            let mut at_arr = vec![0u32; cnt.max(1)];
            let mut missing_tid = 0u64;
            sift_pg_w5a_href_rows(
                p.rel,
                p.snap,
                opt_slice(want_tids.as_ptr(), (cnt as u32) as usize),
                cnt as u32,
                rb,
            )?;
            let rb_tid = (*rb).tid.cast_const();
            if !sift_rs_f2b_match_slab_tids(
                opt_slice(want_tids.as_ptr(), (cnt as u32) as usize),
                opt_slice(rb_tid, ((*rb).n as u32) as usize),
                opt_slice_mut(at_arr.as_mut_ptr(), (cnt as u32) as usize),
                &mut missing_tid,
            ) {
                return sift_pg_invariant_fail(
                    c"scope cached slab: winning Top-K row tid not found in heap".as_ptr(),
                );
            }
            let order_s = sift_pg_base::guard::opt_slice(order, cnt);
            for q in 0..cnt {
                let off = order_s[q].offset_from(base) as usize;
                sift_pg_w5a_rowbuf_copy_cells(
                    rb,
                    at_arr[q] as i32,
                    leaves,
                    nleaves,
                    cells.add(off * cell_stride).cast(),
                    out,
                )?;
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
            )?;
            let order_s = sift_pg_base::guard::opt_slice(order, cnt);
            for q in 0..cnt {
                let raw_r = *a.row.add((*(order_s[q])).row as usize);
                if raw_r >= (*rb).n as u32 {
                    return sift_pg_invariant_fail(c"scope cached slab: row out of range".as_ptr());
                }
                let off = order_s[q].offset_from(base) as usize;
                sift_pg_w5a_rowbuf_copy_cells(
                    rb,
                    raw_r as i32,
                    leaves,
                    nleaves,
                    cells.add(off * cell_stride).cast(),
                    out,
                )?;
            }
        }
        sift_pg_w5a_rowbuf_free(rb);
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2s_cached_slab_cells(
    p_ptr: *mut CScopeParts,
    sref_ptr: &CCachedSlabRef,
    order: *const *const CScopeAdded,
    count: i32,
    base: *const CScopeAdded,
    leaves: *const i32,
    nleaves: i32,
    cells: *mut u8,
    out: *mut sift_abi::HostMemCtx,
) {
    unsafe {
        let rel = (*p_ptr).rel;
        crate::pg_result(rel, || {
            cached_slab_cells_inner(
                p_ptr, sref_ptr, order, count, base, leaves, nleaves, cells, out,
            )
        });
    }
}
pub(crate) unsafe fn fold_dv_entry(
    p_ptr: *mut CScopeParts,
    e_ptr: *const CScopeDvDeltaEntry,
    scope_key: i64,
    span: CSiftScopeSpan,
    k: *mut c_void,
) {
    unsafe {
        let p = &*p_ptr;
        let (sc, e) = (&*p.sc.cast::<CScopeCfgFull>(), &*e_ptr);
        let mut rows = sift_f2s_dv_entry_rows(e_ptr.cast());
        let comb = CSiftMeasMask {
            w: p.need.meas_mask.w,
        }
        .or(CSiftMeasMask {
            w: p.need.map_mask.w,
        });
        rows.dset_filter_meas_p1 = if sc.shape.ndsets >= 2
            && sc.dset_filter_meas >= 0
            && comb.test(sc.dset_filter_meas as u32)
        {
            (sc.dset_filter_meas + 1) as u8
        } else {
            0
        };
        let member_s = sift_pg_base::guard::opt_slice(e.member, e.nrows as usize);
        let time_null_s = sift_pg_base::guard::opt_slice(e.time_null, e.nrows as usize);
        for i in 0..e.nrows as usize {
            if !sift_f2s_owns(p_ptr, member_s[i], scope_key) {
                continue;
            }
            let t = if !e.time.is_null() { *e.time.add(i) } else { 0 };
            if !span.all && (e.time.is_null() || !span_has(&span, t, time_null_s[i] != 0)) {
                continue;
            }
            sift_f2s_sink_add(k.cast(), (&raw const rows).cast(), i as u32, t);
        }
    }
}
pub(crate) unsafe fn sift_f2s_dv_delta_sink(
    p_ptr: *mut CScopeParts,
    scope_key: i64,
    span: CSiftScopeSpan,
    k: *mut c_void,
) -> bool {
    let p = unsafe { &*p_ptr };
    if p.need_summary_excl || !unsafe { sift_f2s_snap_cacheable(&*p_ptr) } {
        return false;
    }
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let snap_xmin = unsafe { sift_pg_vis_snap_xmin(p.snap) };
    let mut mask = SiftScopeReadMaskC::default();
    if !p.meta.is_null() {
        unsafe {
            crate::pg_result(p.rel, || {
                sift_pg_w5a_read_mask(
                    p_ptr, p.meta, &scope_key, 1, p.changed, p.nchanged, &span, &mut mask,
                )
            });
        }
    }
    let free_mask = |m: &SiftScopeReadMaskC| {
        if !m.want.is_null() {
            unsafe { crate::c::sift_host_free(m.want) };
        }
    };
    for i in 0..p.n.max(0) as usize {
        let s_ptr = unsafe { p.s.add(i) };
        let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
        if s.part_gen == 0
            || !unsafe { sift_rmask_want_span(&mask, s.base, s.ng) }
            || !unsafe { sift_f2s_slot_dirty(p_ptr, s_ptr.cast()) }
        {
            continue;
        }
        if s.unseen || s.d.dv_blk == INVALID_BLOCK_NUMBER {
            unsafe {
                sift_pg_w5a_xs_bypass(if s.unseen {
                    c"unsettled_xid".as_ptr()
                } else {
                    c"no_dv".as_ptr()
                })
            };
            free_mask(&mask);
            return false;
        }
    }
    let nbase = base_measures_of(sc).max(0) as u32;
    let base_mask = crate::f2::scope::store::common::meas_mask_low_bits(nbase);
    let plain_mask = base_mask.andnot(sc.path_meas);
    let all_dims = if sc.shape.ndims >= 32 {
        u32::MAX
    } else {
        (1u32 << sc.shape.ndims) - 1
    };
    let decode_need = SiftScopeNeedMaskC {
        meas_mask: SiftMeasMaskC {
            w: plain_mask
                .or(CSiftMeasMask {
                    w: p.need.meas_mask.w,
                })
                .w,
        },
        dim_mask: all_dims | p.need.dim_mask,
        map_mask: p.need.map_mask,
        distinct: true,
        ..FromZeros::new_zeroed()
    };
    let excl_key = if p.meta_excl_covered { p.excl_leaf } else { -1 };
    let mut loc = CRelFileLocator::default();
    unsafe { sift_pg_rel_locator_copy(p.rel, &mut loc) };
    let relhash = unsafe { sift_pg_w5a_f2_rel_hash(p.rel) };
    let ok = unsafe {
        crate::pg_result_val(p.rel, || -> Result<bool, sift_host::SiftError> {
            let mut seen_gens = HashSet::new();
            for i in 0..p.n.max(0) as usize {
                let s_ptr = p.s.add(i);
                let s = &*s_ptr.cast::<CScopeSlotFull>();
                let mut meta_excl = false;
                sift_pg_over_dv_meta_excludes(p_ptr, s_ptr, &span, &mut meta_excl)?;
                if s.part_gen == 0
                    || !sift_rmask_want_span(&mask, s.base, s.ng)
                    || !sift_f2s_slot_dirty(p_ptr, s_ptr.cast())
                    || !seen_gens.insert(s.part_gen)
                    || meta_excl
                {
                    continue;
                }
                let st = slot_dv_stamp(p_ptr, s_ptr);
                let key = CSiftDvDeltaKey {
                    locator: loc,
                    summary: sc.summary,
                    relhash,
                    has_relhash: true,
                    pad0: [0; 3],
                    part_gen: s.part_gen,
                    dv_gen: s.d.dv_gen,
                    dv_lsn: st.lsn,
                    dv_count: st.count,
                    dv_pages: st.pages,
                    ord: sc.ord,
                    meta_gen: p.pair_gen,
                    excl_key,
                    pad1: 0,
                    need: *(&raw const decode_need).cast(),
                };
                let (mut pin, mut exact) = (ptr::null_mut::<SiftCachePin>(), false);
                let cached =
                    sift_scope_dv_delta_get(&key, p.snap, snap_xmin, &mut pin, &mut exact);
                if !cached.is_null() && exact {
                    fold_dv_entry(p_ptr, cached.cast(), scope_key, span, k);
                    sift_pin_cache_unpin(pin);
                    continue;
                }
                let ins_ok = sift_pg_vis_part_inserts_settled((&raw const s.d).cast(), snap_xmin);
                let dv_ok = snap_xmin != 0 && (st.max_xid == 0 || st.max_xid < snap_xmin);
                let settled = ins_ok && dv_ok;
                let settled_after = if settled {
                    max_fxid(s.d.max_xid, st.max_xid)
                } else {
                    0
                };
                let mut cx = ptr::null_mut();
                let parent = sift_host_current_mcxt();
                sift_pg_base::guard::call_host(|eb| {
                    sift_pg_mcxt_create(
                        parent,
                        c"sift scope DV rows".as_ptr(),
                        false,
                        &mut cx,
                        eb,
                    )
                })?;
                let mut built: CScopeDvDeltaEntry = FromZeros::new_zeroed();
                let mut built_ok = true;
                let step_res: Result<(), sift_host::SiftError> = (|| {
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                    built.nmeas = sc.shape.nmeas;
                    built.ndims = sc.shape.ndims;
                    built.has_time = sc.time_leaf >= 0;
                    let _ = sift_f2s_slot_dv(p_ptr, s_ptr, 0);
                    let dv = &*(*s_ptr.cast::<CScopeSlotFull>()).dv;
                    let mut total = 0u32;
                    for d in 0..dv.ndirty.max(0) as usize {
                        let mut rows_p = ptr::null();
                        total += sift_f2s_granule_gone(
                            p_ptr,
                            s_ptr,
                            (*dv.gran.add(d)).granule_id,
                            &mut rows_p,
                        );
                        if total > SIFT_DV_PART_CACHE_MAX_ROWS {
                            built_ok = false;
                            break;
                        }
                    }
                    if built_ok && total > 0 {
                        let retain_sel = settled && st.pages != 0;
                        sift_rs_f2b_dv_entry_alloc(
                            (&raw mut built).cast(),
                            total,
                            retain_sel,
                            decode_need,
                        )?;
                        let part = slot_part_open(p_ptr, s_ptr);
                        let (mut saved_rp, mut saved_mask) = (ptr::null_mut(), 0u8);
                        sift_pg_w5a_part_set_read_page(part, true, &mut saved_rp, &mut saved_mask)?;
                        sift_f2s_decode_dv_granules(
                            p_ptr,
                            s_ptr.cast(),
                            core::ptr::from_ref(dv).cast(),
                            *(&raw const decode_need).cast(),
                            cached,
                            total,
                            (&raw mut built).cast(),
                        );
                        sift_pg_w5a_part_set_read_page(
                            part,
                            false,
                            &mut saved_rp,
                            &mut saved_mask,
                        )?;
                    }
                    Ok(())
                })();
                if !cached.is_null() {
                    sift_pin_cache_unpin(pin);
                }
                if let Err(e) = step_res {
                    sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
                    free_mask(&mask);
                    return Err(e);
                }
                if !built_ok {
                    sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
                    return Ok(false);
                }
                if st.pages == 0
                    || st.pages == (*s_ptr.cast::<CScopeSlotFull>()).dv_stream_len
                {
                    sift_scope_dv_delta_put(
                        &key,
                        p.snap,
                        settled,
                        settled_after,
                        (&raw const built).cast(),
                    );
                }
                fold_dv_entry(p_ptr, &built, scope_key, span, k);
                sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
            }
            Ok(true)
        })
    };
    free_mask(&mask);
    ok
}
#[inline]
fn mix_sig_u64(h: u64, v: u64) -> u64 {
    let mut x = h ^ v.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}
pub(crate) unsafe fn ensure_live_sig(p_ptr: *mut CScopeParts) -> bool {
    unsafe {
        let p = &*p_ptr;
        if p.nchanged != 0 || p.need_summary_excl {
            sift_pg_w5a_xs_bypass(if p.nchanged != 0 {
                c"changed_pairs".as_ptr()
            } else {
                c"null_filter".as_ptr()
            });
        }
        if !p.any_dirty
            || p.pair_gen == 0
            || p.nchanged != 0
            || p.need_summary_excl
            || !sift_f2s_snap_cacheable(&*p_ptr)
        {
            return false;
        }
        let ready = parts_field::<bool>(p_ptr, OFF_PARTS_LIVE_SIG_READY);
        let dv_sig = parts_field::<u64>(p_ptr, OFF_PARTS_LIVE_DV_SIG);
        if *ready {
            return *dv_sig != 0;
        }
        let snap_xmin = sift_pg_vis_snap_xmin(p.snap);
        let (mut all_settled, mut settled_after) = (snap_xmin != 0, 0u64);
        let mut stamps = Vec::with_capacity(p.n.max(1) as usize);
        let mut cd_sig = 0u64;
        for i in 0..p.n.max(0) as usize {
            let s_ptr = p.s.add(i);
            let s = &*s_ptr.cast::<CScopeSlotFull>();
            if s.part_gen == 0 || !sift_f2s_slot_dirty(p_ptr, s_ptr.cast()) {
                continue;
            }
            let has_dv = s.d.dv_blk != INVALID_BLOCK_NUMBER;
            let has_repl = s.nreplaced != 0;
            let only_repl_unseen = has_repl
                && s.px.is_null()
                && !s.px_lazy
                && sift_pg_vis_part_inserts_settled((&raw const s.d).cast(), snap_xmin);
            if (s.unseen && !only_repl_unseen) || (!has_dv && !has_repl) {
                sift_pg_w5a_xs_bypass(if s.unseen && !only_repl_unseen {
                    c"unsettled_xid".as_ptr()
                } else {
                    c"no_dv".as_ptr()
                });
                *ready = true;
                *dv_sig = 0;
                return false;
            }
            if has_dv {
                let st = slot_dv_stamp(p_ptr, s_ptr);
                stamps.push(DvSigStampFfi {
                    part_gen: s.part_gen,
                    dv_gen: s.d.dv_gen,
                    lsn: st.lsn,
                    count: st.count,
                    pages: st.pages,
                    pad: 0,
                });
                all_settled &= sift_pg_vis_part_inserts_settled((&raw const s.d).cast(), snap_xmin)
                    && (st.max_xid == 0 || st.max_xid < snap_xmin);
                if all_settled {
                    settled_after = max_fxid(settled_after, max_fxid(s.d.max_xid, st.max_xid));
                }
            }
            if has_repl {
                cd_sig = mix_sig_u64(cd_sig, s.part_gen);
                cd_sig = mix_sig_u64(cd_sig, u64::from(s.d.col_delta_blk));
                cd_sig = mix_sig_u64(cd_sig, u64::from(s.d.col_delta_nblocks));
                cd_sig = mix_sig_u64(cd_sig, s.d.col_delta_gen);
                cd_sig = mix_sig_u64(cd_sig, u64::from(s.nreplaced));
                for &r in opt_slice(s.replaced, s.nreplaced as usize) {
                    cd_sig = mix_sig_u64(cd_sig, r);
                }
                if s.partition >= 0 && !p.tails.is_null() {
                    let tv = &*p.tails.add(s.partition as usize);
                    cd_sig = mix_sig_u64(cd_sig, tv.tail_gen);
                    cd_sig = mix_sig_u64(cd_sig, tv.tail_seq);
                    cd_sig = mix_sig_u64(cd_sig, u64::from(tv.col_delta.delta_head_blkno));
                    cd_sig = mix_sig_u64(cd_sig, u64::from(tv.col_delta.npages));
                    cd_sig = mix_sig_u64(cd_sig, u64::from(tv.col_delta.flags));
                    cd_sig = mix_sig_u64(cd_sig, tv.col_delta.min_xid);
                    cd_sig = mix_sig_u64(cd_sig, tv.col_delta.max_xid);
                    let cd_settled = tv.tail_backed
                        && tv.col_delta.max_xid != 0
                        && snap_xmin != 0
                        && tv.col_delta.max_xid < snap_xmin;
                    all_settled &= cd_settled;
                    if all_settled {
                        settled_after = max_fxid(settled_after, tv.col_delta.max_xid);
                    }
                } else {
                    all_settled = false;
                }
            }
        }
        let mut sig = sift_rs_f2b_live_dv_sig(&stamps);
        if cd_sig != 0 {
            sig = mix_sig_u64(sig ^ 0x517c_c1b7_2722_0a95, cd_sig);
            if sig == 0 {
                sig = 1;
            }
        }
        *dv_sig = sig;
        *parts_field::<bool>(p_ptr, OFF_PARTS_LIVE_ALL_SETTLED) = all_settled;
        *parts_field::<u64>(p_ptr, OFF_PARTS_LIVE_SETTLED_AFTER) =
            if all_settled { settled_after } else { 0 };
        *ready = true;
        true
    }
}
pub(crate) unsafe fn live_key(
    p_ptr: *const CScopeParts,
    scope_key: i64,
    month: i32,
    unfiltered_excl: bool,
    distinct: bool,
) -> CSiftLiveCubeKey {
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let mut loc = CRelFileLocator::default();
    unsafe { sift_pg_rel_locator_copy(p.rel, &mut loc) };
    CSiftLiveCubeKey {
        locator: loc,
        summary: sc.summary,
        relhash: unsafe { sift_pg_w5a_f2_rel_hash(p.rel) },
        has_relhash: true,
        pad0: [0; 3],
        meta_gen: p.pair_gen,
        dv_sig: unsafe { *parts_field::<u64>(p_ptr.cast_mut(), OFF_PARTS_LIVE_DV_SIG) },
        ord: sc.ord,
        excl_leaf: p.excl_leaf,
        unfiltered_excl,
        distinct,
        pad1: [0; 6],
        scope_key,
        month_id: month,
        pad2: 0,
        need: unsafe { *(&raw const p.need).cast() },
    }
}
pub(crate) unsafe fn sift_f2s_live_cube_lookup(
    p_ptr: *mut CScopeParts,
    scope_key: i64,
    month: i32,
    unfiltered_excl: bool,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
    have: &mut bool,
) -> bool {
    unsafe {
        if !ensure_live_sig(p_ptr) {
            return false;
        }
        let key = live_key(p_ptr, scope_key, month, unfiltered_excl, distinct);
        let (mut is_empty, snap) = (false, (*p_ptr).snap);
        if !(sift_scope_live_cube_get(
            &raw const key,
            snap,
            sift_pg_vis_snap_xmin(snap),
            out.cast(),
            &mut is_empty,
        )) {
            return false;
        }
        *have = !is_empty;
        true
    }
}
pub(crate) unsafe fn sift_f2s_live_cube_store(
    p_ptr: *mut CScopeParts,
    scope_key: i64,
    month: i32,
    unfiltered_excl: bool,
    distinct: bool,
    cube: *const SiftScopeCubeAccC,
) {
    unsafe {
        if !ensure_live_sig(p_ptr) {
            return;
        }
        let key = live_key(p_ptr, scope_key, month, unfiltered_excl, distinct);
        sift_scope_live_cube_put(
            &key,
            (*p_ptr).snap,
            *parts_field::<bool>(p_ptr, OFF_PARTS_LIVE_ALL_SETTLED),
            *parts_field::<u64>(p_ptr, OFF_PARTS_LIVE_SETTLED_AFTER),
            cube.cast(),
        );
    }
}
