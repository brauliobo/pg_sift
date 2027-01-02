use super::hot_cache::CSiftScopeNeedMask;
use super::query_rt::{
    SIFT_PART_READ_PAGE_SIZE, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_MEAS_CAP, rmask_want, rmask_want_span,
    sift_pg_over_decode_rows, sift_pg_over_rowset_append_rows, sift_pg_over_rowset_finish,
    sift_pg_over_rowset_new_room, sift_pg_over_slot_dv, sift_pg_over_slot_excl, sift_pg_over_slot_gdir,
    sift_pg_part_swap_read_page, sift_pg_xs_add_gone,
};
use super::structs::{CScopeDvDeltaEntry, CScopeParts, CScopeSlot};
use crate::c::sift_host_free;
use crate::cube::object::root_at;
use crate::f2::cube::abi::{SiftScopeMonthBucketC, SiftScopeNeedMaskC, SiftScopeReadMaskC, SiftScopeRowsFullC};
use crate::f2::cube::object::sift_rs_f2a_scope_l2_find_ord;
use crate::f2::cube::topk::{sift_rs_f2a_scope_monthmap_buckets, sift_rs_f2a_scope_monthmap_nmonths};

use core::ptr;

impl CScopeParts {
    pub(crate) fn dv_excludes(&self, slot: &CScopeSlot, span: super::caches::CSiftScopeSpan) -> bool {
        let d = &slot.d;
        if span.all || d.section_flags & 16 == 0 {
            return false;
        }
        if d.dv_nrows == 0 {
            return true;
        }
        let sc = self.cfg();
        d.col_delta_blk == super::INVALID_BLOCK_NUMBER
            && sc.time_leaf >= 0
            && self.store().spec.time_cols[0] - 1 == sc.time_leaf
            && !super::over::exec::sift_rs_f2b_span_meets_scaled(span, d.dv_time_min, d.dv_time_max, sc.time_unit)
    }
}

/* ---- DV entry / slot_dirty / gone orchestration ---- */
pub(crate) fn sift_f2b_hook_dv_entry_rows(e_ptr: &CScopeDvDeltaEntry, out_ptr: &mut SiftScopeRowsFullC) {
    unsafe {
        let e = &*e_ptr;
        let mut r = SiftScopeRowsFullC {
            n: e.nrows,
            member: e.member,
            time: e.time,
            time_null: e.time_null,
            ..Default::default()
        };
        for d in 0..usize::from(e.ndims).min(SIFT_SCOPE_DIMS_CAP) {
            r.dim[d] = e.dim[d];
        }
        for m in 0..usize::from(e.nmeas).min(SIFT_SCOPE_MEAS_CAP) {
            r.meas[m] = e.meas[m];
            r.meas_null[m] = e.meas_null[m];
        }
        ptr::write(out_ptr, r);
    }
}
pub(crate) unsafe fn copy_dims_meas_row(
    dst_dim: &[*mut i64],
    dst_meas: &[*mut i64],
    dst_meas_null: &[*mut u8],
    k: usize,
    src_dim: &[*const i64],
    src_meas: &[*const i64],
    src_meas_null: &[*const u8],
    i: usize,
    nd: usize,
    nm: usize,
) {
    unsafe {
        for d in 0..nd {
            if !dst_dim[d].is_null() && !src_dim[d].is_null() {
                *dst_dim[d].add(k) = *src_dim[d].add(i);
            }
        }
        for m in 0..nm {
            if !dst_meas[m].is_null() && !src_meas[m].is_null() {
                *dst_meas[m].add(k) = *src_meas[m].add(i);
                *dst_meas_null[m].add(k) = *src_meas_null[m].add(i);
            }
        }
    }
}
fn copy_dv_row(out: &mut CScopeDvDeltaEntry, rows: &SiftScopeRowsFullC, i: usize) {
    let n = out.nrows as usize;
    out.nrows += 1;
    unsafe {
        *out.member.add(n) = *rows.member.add(i);
        if out.has_time {
            *out.time.add(n) = *rows.time.add(i);
            *out.time_null.add(n) = *rows.time_null.add(i);
        }
        copy_dims_meas_row(
            &out.dim,
            &out.meas,
            &out.meas_null,
            n,
            &rows.dim,
            &rows.meas,
            &rows.meas_null,
            i,
            usize::from(out.ndims),
            usize::from(out.nmeas),
        );
    }
}
pub(crate) fn sift_f2b_hook_dv_apply_granule(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    g: u32,
    need: CSiftScopeNeedMask,
    prefix: Option<&CScopeDvDeltaEntry>,
    rows: &[u16],
    matches: &[i32],
    missing: &[u16],
    out: &mut CScopeDvDeltaEntry,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut prior = SiftScopeRowsFullC::default();
        if let Some(prefix) = prefix {
            sift_f2b_hook_dv_entry_rows(prefix, &mut prior);
        }
        let mut r = SiftScopeRowsFullC {
            want_filter: p.meta_excl_covered,
            has_need: true,
            need: ptr::read((&raw const need).cast::<SiftScopeNeedMaskC>()),
            ..Default::default()
        };
        if !missing.is_empty() {
            let gcx = p.granule_cx()?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
            let st = sift_pg_over_decode_rows(p, s, g, &missing, &mut r);
            drop(_mcxt);
            st?;
        }
        let mut j = 0usize;
        for (i, &mi) in matches.iter().enumerate() {
            let mut inc = mi >= 0;
            if mi >= 0 {
                copy_dv_row(out, &prior, mi as usize);
            } else if mi == -1 {
                let mnull = *r.member_null.add(j) != 0;
                let excl = !r.excluded.is_null() && *r.excluded.add(j) != 0;
                inc = !mnull && !excl;
                if inc {
                    copy_dv_row(out, &r, j);
                }
                j += 1;
            }
            if !out.selected.is_null() {
                let rv = rows[i];
                let idx = out.nselected as usize;
                out.nselected += 1;
                *out.selected.add(idx) = (((u64::from(g) << 16) | u64::from(rv)) << 1) | u64::from(inc);
            }
        }
        Ok(())
    }
}
pub(crate) fn slot_dirty(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
) -> Result<bool, sift_host::SiftError> {
    if s.pruned.get() {
        return Ok(false);
    }
    if s.dirty {
        return Ok(true);
    }
    let slot_idx = p.slot_index(s);
    let check_excl = (!p.gone_read.get() || p.gone_span.get().all || !s.excl_zones.get().is_null())
        && (slot_idx >= p.n.get() || p.need_summary_excl);
    if !check_excl {
        return Ok(false);
    }
    let mut dirty = false;
    unsafe { sift_pg_over_slot_excl(p, s, &mut dirty)? };
    Ok(dirty)
}
/// Forgets the deleted rows read before, and names the granules to read them from.
pub(crate) fn gone_begin(p: &CScopeParts) -> Result<SiftScopeReadMaskC, sift_host::SiftError> {
    p.gone_read.set(false);
    p.gone.set(ptr::null_mut());
    p.gone_many.set(false);
    p.gone_cx.reset(p, c"sift scope gone rows")?;
    let span = p.gone_span.get();
    if !p.meta.is_null() && (!p.keys.is_empty() || !span.all) {
        p.keys_mask(&span)
    } else {
        Ok(SiftScopeReadMaskC::default())
    }
}
pub(crate) fn sift_f2b_hook_gone_slot_granules(
    p: &crate::scope::store::structs::CScopeParts,
    idx: i32,
    mask: &SiftScopeReadMaskC,
) -> Result<Vec<u32>, sift_host::SiftError> {
    unsafe {
        let s = &p.slots()[idx as usize];
        if s.part_gen == 0 || !rmask_want_span(mask, s.base, s.ng) || !slot_dirty(p, s)? {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        if !s.unseen.get() && !p.need_summary_excl {
            if !p.dv_excludes(s, p.gone_span.get()) {
                sift_pg_over_slot_dv(p, s)?;
                let dv = s.dv.get();
                if !dv.is_null() {
                    let dv = &*dv;
                    let nd = dv.ndirty;
                    let gran_s = sift_pg_base::guard::opt_slice(dv.gran, nd.max(0) as usize);
                    for d in 0..(nd.max(0) as usize) {
                        let g = gran_s[d].granule_id;
                        if g >= s.phys_first && g < s.phys_first + s.ng && rmask_want(mask, s.base + (g - s.phys_first))
                        {
                            out.push(g);
                        }
                    }
                }
            }
        } else if !s.unseen.get() {
            let mut dir = ptr::null();
            sift_pg_over_slot_gdir(p, s, &mut dir)?;
            let mut any_excl = false;
            sift_pg_over_slot_excl(p, s, &mut any_excl)?;
            sift_pg_over_slot_dv(p, s)?;
            let dv = s.dv.get();
            let mut dv_rest = if dv.is_null() {
                &[][..]
            } else {
                sift_pg_base::guard::opt_slice((*dv).gran, (*dv).ndirty.max(0) as usize)
            };
            for off in 0..s.ng {
                let g = s.phys_first + off;
                if !rmask_want(mask, s.base + off) {
                    continue;
                }
                let skip = dv_rest.iter().take_while(|dg| dg.granule_id < g).count();
                dv_rest = &dv_rest[skip..];
                let has_dv = dv_rest.first().is_some_and(|dg| dg.granule_id == g);
                let has_excl = any_excl && {
                    let z = &*s.excl_zones.get().add(g as usize);
                    z.nnull != u32::from((*dir.add(g as usize)).nrows)
                };
                if has_dv || has_excl {
                    out.push(g);
                }
            }
        } else {
            for off in 0..s.ng {
                if rmask_want(mask, s.base + off) {
                    out.push(s.phys_first + off);
                }
            }
        }
        Ok(out)
    }
}
pub(crate) fn materialize_gone(
    p: &CScopeParts,
    total: u32,
    grans: &[super::over::dv::GoneGran],
    ok: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if ok && !grans.is_empty() {
            let gone_cx = p.gone_cx.get(p, c"sift scope gone rows")?;
            let guard = sift_pg_base::pg::PgMcxtGuard::switch(gone_cx);
            let rowset = sift_pg_over_rowset_new_room(p, total)?;
            let page = super::host_palloc(SIFT_PART_READ_PAGE_SIZE, true)?;
            let result = grans.iter().try_for_each(|gr| {
                let (slot_idx, g, rows) = (gr.slot_idx, gr.g, &gr.rows);
                let n = rows.len() as u32;
                let s = &p.slots()[slot_idx as usize];
                let part = s.open_part(p)?.as_ptr();
                let gcx = p.granule_cx()?;
                let mut r = SiftScopeRowsFullC::default();
                r.want_filter = p.meta_excl_covered;
                let _g_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
                let (mut saved_rp, mut saved_mask) = (ptr::null_mut(), 0u8);
                sift_pg_part_swap_read_page(
                    &mut *part,
                    page.cast::<core::ffi::c_void>().as_mut(),
                    0,
                    &mut saved_rp,
                    &mut saved_mask,
                );
                let st = sift_pg_over_decode_rows(p, s, g, &rows[..n as usize], &mut r);
                let (mut dummy_rp, mut dummy_m) = (ptr::null_mut(), 0u8);
                sift_pg_part_swap_read_page(&mut *part, saved_rp.as_mut(), saved_mask, &mut dummy_rp, &mut dummy_m);
                drop(_g_mcxt);
                st?;
                sift_pg_over_rowset_append_rows(p, &mut *rowset.cast(), &r, &rows[..n as usize])
            });
            sift_host_free(page);
            if let Err(e) = result {
                drop(guard);
                note_gone(p, false, 0);
                return Err(e);
            }
            sift_pg_over_rowset_finish(p, &mut *rowset.cast())?;
            p.gone.set(rowset.cast());
        }
        note_gone(p, ok, grans.len() as u32);
        Ok(())
    }
}
fn note_gone(p: &CScopeParts, ok: bool, ngran: u32) {
    unsafe {
        if !ok {
            p.gone_many.set(true);
        }
        let gone_rows = if p.gone.get().is_null() { 0u64 } else { u64::from((*p.gone.get()).n) };
        sift_pg_xs_add_gone(gone_rows, u64::from(ngran));
        p.gone_loaded.set(p.gone_span.get());
        p.gone_read.set(true);
    }
}
pub(crate) fn gone_months(
    meta: &crate::cube::abi::SiftScopeMetaC,
    key: i64,
) -> Result<Option<Vec<SiftScopeMonthBucketC>>, sift_host::SiftError> {
    unsafe {
        let Some((_, root)) = sift_rs_f2a_scope_l2_find_ord(meta, key)? else { return Ok(None) };
        let mut n = 0;
        sift_rs_f2a_scope_monthmap_nmonths(meta, &root, &mut n)?;
        let mut buckets = vec![SiftScopeMonthBucketC::default(); n as usize];
        if n > 0 {
            sift_rs_f2a_scope_monthmap_buckets(meta, &root, &mut buckets, n, &mut 0)?;
        }
        Ok(Some(buckets))
    }
}
pub(crate) fn gone_keys(p: &CScopeParts) -> Result<Option<std::borrow::Cow<'_, [i64]>>, sift_host::SiftError> {
    if !p.keys.is_empty() {
        return Ok(Some(std::borrow::Cow::Borrowed(&p.keys)));
    }
    let Some(meta) = (unsafe { p.meta.as_ref() }) else { return Ok(None) };
    if meta.hdr.nkeys > 256 {
        return Ok(None);
    }
    let keys = (0..meta.hdr.nkeys).map(|i| root_at(meta, i).map(|r| r.scope_key)).collect::<Result<Vec<_>, _>>()?;
    Ok(Some(std::borrow::Cow::Owned(keys)))
}
