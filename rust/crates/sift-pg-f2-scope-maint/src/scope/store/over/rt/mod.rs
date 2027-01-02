#![allow(private_interfaces)]
use crate::f2::cube::abi::{SiftScopeCubeAccC, SiftScopeReadMaskC};
use crate::f2::cube::cube::sift_scube_free;
use crate::f2::cube::mask::sift_rmask_want_span;
use crate::scope::store::Phase;
use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::cfg::maps::{sift_rs_f2b_map_part_exact, sift_rs_f2b_maps_slot_complete};
use crate::scope::store::cfg::structs::{CRowBuf, CScopeCfgFull, base_measures_of, sift_pg_store_is_table};
use crate::scope::store::dims::decode_rt::sift_f2s_dim_slab;
use crate::scope::store::ent_rt::sift_f2s_owns_any;
use crate::scope::store::list::decode_rt::{sift_f2s_leaf_path_exact, sift_f2s_list_part_exact, sift_f2s_list_slab};
use crate::scope::store::maps_rt::sift_f2b_hook_map_slab_eval;
use crate::scope::store::mem_replace::{sift_rs_f2b_mem_hold, sift_rs_f2b_mem_release, sift_rs_f2b_mem_slab};
use crate::scope::store::over::core::{
    CSiftF2sSink, CSiftMeasMask, sift_rs_f2b_px_may_hit, sift_rs_f2b_rowset_index, sift_rs_f2b_rowset_run_sink,
    sift_rs_f2b_rowset_sink, sift_rs_f2b_slot_pending,
};
use crate::scope::store::over::delta_rt::sift_f2s_slab_meas_null;
use crate::scope::store::over::exec::sift_rs_f2b_slab_row_in_span;
use crate::scope::store::over::rowset::{
    sift_rs_f2b_rowset_finish_cols, sift_rs_f2b_rowset_put_rows, sift_rs_f2b_rowset_room,
};
use crate::scope::store::pg::pred::ScopePredicate;
use crate::scope::store::query_rt::sift_pg_vis_snap_xmin;
use crate::scope::store::slot_abi::{
    SiftScopeRowsFullC, scale_time_i64, sift_pg_w5a_cdi_read_tids, sift_pg_w5a_part_read_vers,
    sift_pg_w5a_pdel_idx_chain, sift_pg_w5a_pdel_idx_has, sift_pg_w5a_pending_dead_head, sift_pg_w5a_seg_corrupt,
    sift_pg_w5a_tier_host_prime, sift_pg_w5a_vis_granule_inserts_settled, sift_pg_w5a_vis_inserted_cached,
    slot_part_open,
};
use crate::scope::store::slot_meta_rt::{sift_f2s_slot_gdir, sift_f2s_slot_gran_map};
use crate::scope::store::structs::CScopeRowSet;
use crate::scope::store::structs::{CScopeParts, CScopeSlot};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_EXT_REMOTE};
use sift_f2_scope_store::over_exec::select_key_runs;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_f2_storage::storage::col_delta::view::GranuleDeltas;
mod overlay_ingest;
pub(crate) use self::overlay_ingest::*;
pub(crate) const ROWSET_FIRST_CAP: u32 = 256;
pub(crate) use crate::abi::consts::SEC_TID_INDEX;
pub(crate) use crate::f2::consts::{SIFT_L0B_HAS_TIME0, SIFT_L0B_HAS_TIME1, SIFT_TIER_FETCH_BATCH};
pub(crate) use crate::f2::scope::common::{
    SIFT_F2S_NEED_ALL, SIFT_F2S_NEED_MEMBER, SIFT_PARTENTRY_HAS_TIME0, SIFT_PARTENTRY_HAS_TIME1,
};
pub(crate) const OVERLAY_DIRTY_TIME0: u32 = sift_pg_base::abi::consts_shared::SIFT_CDLA_DIRTY_TIME0 as u32;
pub(crate) const OVERLAY_DIRTY_TIME1: u32 = sift_pg_base::abi::consts_shared::SIFT_CDLA_DIRTY_TIME1 as u32;
use crate::scope::store::build_rt::sift_f2s_parts_rows;
impl CScopeSlot {
    fn tid_index<'a>(
        &'a self,
        p: &'a CScopeParts,
    ) -> Result<&'a [sift_abi::ffi::CSiftTidIndexEntry], sift_host::SiftError> {
        use sift_host::SiftError;
        use sift_pg_f2_storage::storage::abi::PartViewRef;
        unsafe {
            if let Some(index) = self.tix.get() {
                return Ok(index.as_ref());
            }
            let part = self.open_part(p)?;
            let header = part.as_ref().hdr();
            let view = sift_pg_col::host::types::OpenPart::borrow(part.as_ptr())
                .ok()
                .map(PartViewRef::from)
                .ok_or_else(|| SiftError::invariant("The part is not open."))?;
            if let Some(section) = view.section(SEC_TID_INDEX) {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(p.cx);
                let bytes = section.read(p.relation())?.leak();
                // SAFETY: the parts context owns the bytes. Each entry contains three u64 fields.
                let (prefix, entries, suffix) = bytes.align_to::<sift_abi::ffi::CSiftTidIndexEntry>();
                if prefix.is_empty() && suffix.is_empty() && entries.len() == header.ngranules as usize {
                    self.tix.set(Some(core::ptr::NonNull::from(entries)));
                    return Ok(entries);
                }
            }
            sift_pg_w5a_seg_corrupt(
                p.relation().as_ptr(),
                header.part_gen,
                c"The part has no usable TID index.".as_ptr(),
            )?;
            Err(SiftError::invariant("a damaged part was accepted"))
        }
    }
}
pub(crate) fn slot_px(p_ptr: &CScopeParts, s: &CScopeSlot) -> *const c_void {
    unsafe {
        if !s.px_lazy.get() {
            return s.px.get();
        }
        let p = p_ptr;
        let px_part = p_ptr.px_part;
        let px_built = p_ptr.px_built;
        for (k, entry) in { p.mr.entries() }.iter().enumerate() {
            if entry.part_id != s.part_id {
                continue;
            }
            if !{ *px_built.add(k) } {
                let (mut dead, mut ndead) = (ptr::null_mut::<u64>(), 0i32);
                let mut idx = ptr::null();
                {
                    crate::pg_try_fn(p.relation().as_ptr(), || {
                        sift_pg_w5a_pending_dead_head(
                            p.relation().as_ptr(),
                            s.part_id,
                            (*p.tails.add(k)).pd_head,
                            p.snap,
                            &mut dead,
                            &mut ndead,
                        )?;
                        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(p_ptr.cx);
                        let rs = sift_pg_w5a_pdel_idx_chain(dead, ndead, &mut idx);
                        drop(_mcxt);
                        sift_pg_base::guard::free_opt(dead);
                        rs
                    });
                    *px_part.add(k) = idx;
                    *px_built.add(k) = true;
                }
            }
            s.px.set(
                {
                    crate::pg_result_val(p_ptr.base_relation(), || {
                        sift_rs_f2b_slot_pending(
                            p_ptr,
                            s,
                            (*px_part.add(k)).cast::<crate::shared::CSiftPendDelIndex>().as_ref(),
                        )
                    })
                }
                .cast(),
            );
        }
        s.px_lazy.set(false);
        s.px.get()
    }
}
pub(crate) fn sift_f2s_unseen_rows(p_ptr: &CScopeParts, s: &CScopeSlot, g: u32, rows: &mut [u16], n: u32) -> u32 {
    unsafe {
        if !s.unseen.get() {
            return n;
        }
        let _ = { slot_px(p_ptr, s) };
        let p = p_ptr;
        let dir = { sift_f2s_slot_gdir(p_ptr, s) };
        let part = { slot_part_open(p_ptr, s) };
        let xmin = { sift_pg_vis_snap_xmin(p.snap) };
        let mut tids = ptr::null_mut();
        let mut vers: *mut [u32; 2] = ptr::null_mut();
        let px = s.px.get();
        {
            crate::pg_try_fn(p.relation().as_ptr(), || {
                if !px.is_null() {
                    let gm = sift_f2s_slot_gran_map(p_ptr, s, g);
                    let hit = gm.is_some_and(GranuleDeltas::moves_rows)
                        || sift_rs_f2b_px_may_hit(
                            p_ptr,
                            s,
                            g,
                            s.tid_index(p_ptr)?
                                .get(g as usize)
                                .ok_or_else(|| sift_host::SiftError::invariant("granule outside TID index"))?,
                        )?;
                    if hit {
                        let gm = gm.map_or(ptr::null(), |g| g.map());
                        sift_pg_w5a_cdi_read_tids(p.relation().as_ptr(), part, dir, g, gm, &mut tids)?;
                    }
                }
                if !sift_pg_w5a_vis_granule_inserts_settled(
                    &*(&raw const s.d).cast(),
                    &*dir.add(g as usize).cast(),
                    xmin,
                ) {
                    return sift_pg_w5a_part_read_vers(p.base_relation(), &mut *part, dir.as_ref(), g, &mut vers);
                }
                Ok(())
            });
        }
        if tids.is_null() && vers.is_null() {
            return n;
        }
        let nr = u32::from({ (*dir.add(g as usize)).nrows });
        let xc = p_ptr.xc.as_ptr().cast::<c_void>();
        let mut own = Vec::with_capacity(nr as usize);
        for r in 0..nr as usize {
            let hit_del = !tids.is_null() && { sift_pg_w5a_pdel_idx_has(px, *tids.add(r)) };
            let unseen_ins = !vers.is_null()
                && !{
                    let v = *vers.add(r);
                    sift_pg_w5a_vis_inserted_cached(xc.cast(), v[0], v[1])
                };
            if hit_del || unseen_ins {
                own.push(r as u16);
            }
        }
        let gr = SIFT_GRANULE_ROWS;
        let mut merged = vec![0u16; gr];
        let existing = &rows[..n as usize];
        let k = crate::scope::store::common::union_u16(existing, &own, &mut merged) as usize;
        rows[..k].copy_from_slice(&merged[..k]);
        k as u32
    }
}
pub(crate) fn sift_f2s_rowset_room(a_ptr: &mut CScopeRowSet, sc: &CScopeCfgFull, extra: u32) {
    unsafe {
        pg_global::result(|| {
            sift_rs_f2b_rowset_room(
                &mut *a_ptr,
                extra,
                sc.time_leaf >= 0,
                sc.nrings.max(0) as u32,
                sc.shape.ndims,
                sc.shape.nmeas,
            )
        });
    }
}
pub(crate) fn sift_f2s_rowset_new(p: &CScopeParts, owned_only: bool) -> *mut CScopeRowSet {
    unsafe {
        let sc = p.cfg();
        let mut a: *mut CScopeRowSet = ptr::null_mut();
        {
            pg_rs_call(p.relation().as_ptr(), |eb| {
                a = crate::f2::scope::store::common::host_alloc_cur(size_of::<CScopeRowSet>(), true, eb).cast();
                if a.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
            });
            let ar = &mut *a;
            ar.only_keys = if owned_only && !p.keys.is_empty() { p } else { ptr::null() };
            ar.want_rings = owned_only;
            ar.shape = sc.shape;
            ar.need = p.need;
            sift_f2s_rowset_room(&mut *a, sc, ROWSET_FIRST_CAP);
        }
        a
    }
}
pub(crate) fn sift_f2s_rowset_append(
    a_ptr: &mut CScopeRowSet,
    sc: &CScopeCfgFull,
    r_ptr: &SiftScopeRowsFullC,
    i: u32,
    row: u32,
) {
    unsafe {
        let (a, r) = (&*a_ptr, &*r_ptr);
        if opt_slice(r.member_null, r.n as usize)[i as usize] != 0 {
            return;
        }
        if !a.only_keys.is_null() {
            let member = opt_slice(r.member, r.n as usize)[i as usize];
            if !sift_f2s_owns_any(&*a.only_keys, member) {
                return;
            }
        }
        sift_rs_f2b_rowset_put_rows(
            a_ptr,
            r_ptr,
            core::iter::once((i as usize, row)),
            sc.nrings.max(0) as u32,
            sc.shape.ndims,
            sc.shape.nmeas,
        );
    }
}
pub(crate) fn sift_f2s_added_rows(
    a: &mut CScopeRowSet,
    p_ptr: &CScopeParts,
    rb: &CRowBuf,
    px: Option<&crate::shared::CSiftPendDelIndex>,
    buf: u32,
    g: u32,
    selected: Option<&[u16]>,
) {
    unsafe {
        Phase::AddedRows.visit();
        let n = selected.map_or(rb.n.max(0) as u32, |rows| rows.len() as u32);
        let p = p_ptr;
        let sc = p.cfg();
        sift_f2s_rowset_room(a, sc, n);
        if !sc.mem.is_null() {
            sift_pg_base::pg::frame::global::result(|| sift_rs_f2b_mem_hold(&mut *sc.mem.cast()));
        }
        let row_count = rb.n.max(0) as usize;
        let rb_xmin = opt_slice(rb.xmin, row_count);
        let rb_cmin = opt_slice(rb.cmin, row_count);
        let rb_tid = opt_slice(rb.tid, row_count);
        let rows = selected.unwrap_or_default();
        let xc = p_ptr.xc.as_ptr().cast::<c_void>();
        let bm = base_measures_of(sc).max(0) as usize;
        let float_mm = CSiftMeasMask { w: sc.shape.float_meas.w };
        for i in 0..n as usize {
            let r = if !rows.is_empty() { usize::from(rows[i]) } else { i };
            let in_span = sift_rs_f2b_slab_row_in_span(
                p.added_span,
                sc.time_leaf >= 0,
                if sc.time_leaf >= 0 { *(*rb.isnull.add(sc.time_leaf as usize)).add(r) } else { false },
                if sc.time_leaf >= 0 { *(*rb.i.add(sc.time_leaf as usize)).add(r) } else { 0 },
                sc.time_unit,
            );
            if !in_span {
                continue;
            }
            if rows.is_empty() && !sift_pg_w5a_vis_inserted_cached(xc.cast(), rb_xmin[r], rb_cmin[r]) {
                continue;
            }
            if px.is_some_and(|index| sift_pg_w5a_pdel_idx_has(ptr::from_ref(index).cast(), rb_tid[r])) {
                continue;
            }
            if p.excl_leaf >= 0 && !*(*rb.isnull.add(p.excl_leaf as usize)).add(r) {
                continue;
            }
            let (mut member, mut ok) = (0i64, false);
            crate::pg_try_fn(core::ptr::null_mut(), || sift_rs_f2b_mem_slab(sc, rb, r as i32, &mut member, &mut ok));
            if !ok {
                continue;
            }
            if !a.only_keys.is_null() && !sift_f2s_owns_any(p_ptr, member) {
                continue;
            }
            let keeps = |test: &ScopePredicate| {
                crate::pg_result_val(p.base_relation(), || test.keeps_buffered(p, &*ptr::from_ref(rb).cast(), r))
            };
            if !p.predicate().is_none_or(keeps) {
                continue;
            }
            let k = a.n as usize;
            *a.member.add(k) = member;
            *a.src.add(k) = buf;
            *a.g.add(k) = g;
            *a.row.add(k) = r as u32;
            if !a.tid.is_null() {
                *a.tid.add(k) = rb_tid[r];
            }
            if !a.time.is_null() {
                let tl = sc.time_leaf as usize;
                *a.time.add(k) = scale_time_i64(*(*rb.i.add(tl)).add(r), sc.time_unit);
                *a.time_null.add(k) = u8::from(*(*rb.isnull.add(tl)).add(r));
            }
            if a.want_rings {
                for q in 1..(sc.nrings.max(0) as usize).min(4) {
                    if !a.ring[q - 1].is_null() {
                        let rl = sc.ring_leaf[q - 1] as usize;
                        *a.ring[q - 1].add(k) = scale_time_i64(*(*rb.i.add(rl)).add(r), sc.ring_unit[q - 1]);
                        *a.ring_null[q - 1].add(k) = u8::from(*(*rb.isnull.add(rl)).add(r));
                    }
                }
            }
            for d in 0..usize::from(sc.shape.ndims).min(8) {
                if !a.dim[d].is_null() {
                    *a.dim[d].add(k) = sift_f2s_dim_slab(p_ptr, rb, r as i32, d as i32);
                }
            }
            for m in 0..usize::from(sc.shape.nmeas).min(128) {
                if a.meas[m].is_null() {
                    continue;
                }
                if m >= bm {
                    if sc.list_slot_mask.test(m as u32) {
                        sift_f2s_list_slab(p_ptr, rb, r as i32, m as i32, a.meas[m].add(k), a.meas_null[m].add(k));
                    } else {
                        let value = sift_f2b_hook_map_slab_eval(p_ptr, rb, r as i32, m as i32);
                        *a.meas[m].add(k) = value.unwrap_or_default();
                        *a.meas_null[m].add(k) = u8::from(value.is_none());
                    }
                    continue;
                }
                let leaf = sc.meas_leaf[m] as usize;
                *a.meas[m].add(k) = if float_mm.test(m as u32) {
                    (*(*rb.f.add(leaf)).add(r)).to_bits() as i64
                } else {
                    *(*rb.i.add(leaf)).add(r)
                };
                *a.meas_null[m].add(k) = sift_f2s_slab_meas_null(rb, leaf as i32, r as i32);
            }
            a.n += 1;
        }
        if !sc.mem.is_null() {
            sift_pg_base::pg::frame::global::result(|| sift_rs_f2b_mem_release(&mut *sc.mem.cast()));
        }
    }
}
pub(crate) fn sift_f2s_rowset_finish(p_ptr: &CScopeParts, a_ptr: &mut CScopeRowSet) {
    unsafe {
        let a = &mut *a_ptr;
        let sc = p_ptr.cfg();
        let comb = CSiftMeasMask { w: a.need.meas_mask.w }.or(CSiftMeasMask { w: a.need.map_mask.w });
        let dset_p1 = if sc.shape.ndsets >= 2 && sc.dset_filter_meas >= 0 && comb.test(sc.dset_filter_meas as u32) {
            (sc.dset_filter_meas + 1) as u8
        } else {
            0
        };
        crate::pg_result(p_ptr.relation().as_ptr(), || {
            sift_rs_f2b_rowset_finish_cols(a, sc.nrings.max(0) as u32, sc.shape.ndims, sc.shape.nmeas, dset_p1)?;
            sift_rs_f2b_rowset_index(p_ptr, a)
        });
    }
}
pub(crate) fn sift_f2s_rowset_member_sink(a: &CScopeRowSet, member: i64, span: CSiftScopeSpan, k: &mut CSiftF2sSink) {
    unsafe {
        if a.nruns == 0 || a.member.is_null() {
            return;
        }
        if let Some(run) = sift_f2_scope_store::over_exec::find_member_run(
            opt_slice(a.member, a.n as usize),
            opt_slice(a.run_first, a.nruns as usize + 1),
            member,
        ) {
            sift_pg_base::pg::frame::global::result(|| sift_rs_f2b_rowset_run_sink(a, run, span, k));
        }
    }
}
pub(crate) fn key_runs(p: &CScopeParts, a: &CScopeRowSet, key: i64) -> Result<Vec<u32>, sift_host::SiftError> {
    unsafe {
        let nkr = if a.nkeys > 0 && !a.key_off.is_null() { *a.key_off.add(a.nkeys as usize) } else { 0 };
        select_key_runs(
            opt_slice(a.key_val, a.nkeys as usize),
            opt_slice(a.key_off, if a.nkeys == 0 { 0 } else { a.nkeys as usize + 1 }),
            opt_slice(a.key_run, nkr as usize),
            opt_slice(a.member, a.n as usize),
            opt_slice(a.run_first, if a.nruns == 0 { 0 } else { a.nruns as usize + 1 }),
            &*p.pair_changed,
            key,
            |member| crate::scope::store::entity::ScopeEntity::new(p).owns(member, key),
        )
    }
}
pub(crate) fn sift_f2s_added_cube(
    p: &CScopeParts,
    scope_key: i64,
    span: CSiftScopeSpan,
    out: &mut SiftScopeCubeAccC,
) -> bool {
    unsafe {
        crate::pg_result(p.relation().as_ptr(), || {
            let mut k = CSiftF2sSink::single(out, p.cfg())?;
            sift_rs_f2b_rowset_sink(p, &*p.added.get().cast(), scope_key, span, &mut k)
        });
        if (*out).row_count > 0 {
            return true;
        }
        sift_scube_free(out);
        false
    }
}
pub extern "C" fn sift_f2s_overlay_rows(object_rows: u64) -> u64 {
    sift_f2_scope_store::over_exec::overlay_row_cap(object_rows)
}
pub(crate) fn sift_f2s_overlay_cap(p: &CScopeParts) -> u64 {
    sift_f2s_overlay_rows(sift_f2s_parts_rows(p))
}
pub(crate) fn sift_f2s_prime_slots(
    p: &CScopeParts,
    first: i32,
    end: i32,
    mask: Option<&SiftScopeReadMaskC>,
    gone: bool,
) {
    unsafe {
        let mut parts = [ptr::null::<CSiftPartDesc>(); SIFT_TIER_FETCH_BATCH];
        let mut n = 0usize;
        for i in first..end {
            let s = &p.slots()[i as usize];
            if s.pruned.get()
                || !s.part.get().is_null()
                || (s.d.ext_flags & SIFT_PART_EXT_REMOTE) == 0
                || (gone && !s.dirty && !p.need_summary_excl)
                || mask.is_some_and(|m| i < p.n.get() && !sift_rmask_want_span(m, s.base, s.ng))
            {
                continue;
            }
            parts[n] = &s.d;
            n += 1;
        }
        if n > 1 {
            crate::pg_result(p.relation().as_ptr(), || {
                sift_pg_w5a_tier_host_prime(p.relation().as_ptr(), parts.as_ptr(), n as i32)
            });
        }
    }
}
pub(crate) fn slot_paths_exact(p_ptr: &CScopeParts, s: &CScopeSlot) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let p = p_ptr;
        let sc = p.cfg();
        let list_meas = p_ptr.list_meas;
        if p.excl_leaf >= 0 && { sift_pg_store_is_table(p.store_ptr()) } {
            let phys = { s.column(p, p.excl_leaf)? }.direct_leaf();
            if !{ s.leaf_exact(p_ptr, phys)? } {
                return Ok(false);
            }
        }
        if p.map_meas.any() && !sc.map_meas.is_null() {
            let mm = { &*sc.map_meas };
            for j in 0..usize::from(mm.n).min(128) {
                if p.map_meas.test(u32::from(mm.entry[j].slot))
                    && !{ sift_rs_f2b_map_part_exact(p_ptr, s, &mm.entry[j]) }?
                {
                    return Ok(false);
                }
            }
        }
        if list_meas.any() && !{ sift_f2s_list_part_exact(p_ptr, s, list_meas) } {
            return Ok(false);
        }
        if p.need_complete_maps && !{ sift_rs_f2b_maps_slot_complete(p, s) }? {
            return Ok(false);
        }
        for j in 0..usize::from(sc.shape.nmeas).min(128) {
            if p.path_meas.test(j as u32) && !{ sift_f2s_leaf_path_exact(p_ptr, s, sc.meas_leaf[j]) } {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
