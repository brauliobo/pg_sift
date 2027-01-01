use super::*;
use crate::cube::object::node_at;
use crate::scope::store::entity::{RowsAsked, store_span};
unsafe fn parts_clean(
    m: &crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    e: ScopeEntity<'_>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut prev = 0u64;
        for j in 0..r.l1_count {
            let nd = node_at(m, r.l1_first + j)?;
            let clean = for_each_node_part_gen(m, &nd, |_, gen_val| {
                if gen_val == prev {
                    return Ok(true);
                }
                if e.part_dirty(gen_val)? {
                    return Ok(false);
                }
                prev = gen_val;
                Ok(true)
            })?;
            if !clean {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub unsafe fn sift_rs_f2a_scope_overlay_key_cube(
    m: &crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    shape: SiftScopeShapeC,
    q: &SiftScopeQueryNeedsC,
    e: ScopeEntity<'_>,
    ed: &SiftScopeEditC,
    out: *mut SiftScopeCubeAccC,
    exact: &mut bool,
    have_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (qr, edr) = (q, &*ed);
        *exact = true;
        if edr.nchanged == 0 {
            if !r.is_null() {
                let (mut stats, mut has) = (SiftScopeDeltaStatsC::default(), false);
                sift_f2a_scope_cube_live(m, r, qr, e, out, &mut stats, &mut has)?;
                *exact = !stats.aborted;
                *have_out = has;
                return Ok(());
            }
            scube_init_inner(out, shape)?;
            sift_scube_free(out);
            *have_out = false;
            return Ok(());
        }
        let nedit = edr.nadded + edr.nremoved;
        let try_patch = if edr.exact && nedit <= SIFT_SCOPE_PATCH_MEMBERS {
            if r.is_null() { true } else { parts_clean(m, &*r, e)? }
        } else {
            false
        };
        if try_patch {
            let mut have = false;
            if !r.is_null() {
                sift_f2a_scope_key_gross_cube(m, r, qr, out, &mut have)?;
            }
            if !have {
                scube_init_inner(out, shape)?;
            }
            let added = opt_slice(edr.added, edr.nadded as usize);
            let removed = opt_slice(edr.removed, edr.nremoved as usize);
            if sift_f2a_scope_cube_patch(&mut *out, qr, e, added, removed).inspect_err(|_| sift_scube_free(out))? {
                let has = (&*out).row_count > 0;
                if !has {
                    sift_scube_free(out);
                }
                *have_out = has;
                return Ok(());
            }
            sift_scube_free(out);
        }
        let (meta_flags, slot_cut) = ((*m).hdr.flags, (*m).map_meas.slot_cut.as_ptr());
        let ex = nodes_cube(m, meta_flags, slot_cut, r, shape, qr, e, edr, out)?;
        let has = (&*out).row_count > 0;
        if !has {
            sift_scube_free(out);
        }
        *exact = ex;
        *have_out = has;
        Ok(())
    }
}
fn strides_overlap(e: ScopeEntity<'_>, gidx: u32, span: &SiftScopeSpanC) -> Result<bool, sift_host::SiftError> {
    let strides = e.strides(gidx)?;
    Ok(strides.is_empty() || strides.iter().any(|s| span_meets(span, s.time_min, s.time_max)))
}
unsafe fn span_granules(
    m: &crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    span: &SiftScopeSpanC,
    nrefs: u32,
) -> Result<Vec<u32>, sift_host::SiftError> {
    unsafe {
        let mut ng = 0u32;
        sift_f2a_monthmap_ngranules(m, r, &mut ng)?;
        let cap = ng.max(1);
        let mut ords = vec![0u32; cap as usize];
        let mut held = vec![0u8; nrefs as usize];
        let mo_lo = scope_month_of(span.lo);
        let mo_hi = span_last_month(span);
        for mo in mo_lo..=mo_hi {
            let mut k = 0u32;
            sift_f2a_monthmap_granules(m, r, mo, ords.as_mut_ptr(), cap, &mut k)?;
            for &o in &ords[..k as usize] {
                held[o as usize] = 1;
            }
        }
        let mut want = Vec::new();
        for (o, &h) in held.iter().enumerate() {
            if h != 0 {
                want.push(o as u32);
            }
        }
        Ok(want)
    }
}
unsafe fn key_granules_slice(
    m: &crate::cube::abi::SiftScopeMetaC,
    meta_flags: u32,
    slot_cut: *const [f64; 2],
    r: &SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    e: ScopeEntity<'_>,
    span: &SiftScopeSpanC,
    skip: &[i64],
    acc: *mut SiftScopeCubeAccC,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let mut nrefs = 0u32;
        sift_f2a_scope_key_refs(m, r, ptr::null_mut(), &mut nrefs)?;
        if nrefs == 0 {
            return Ok(0);
        }
        let mut refs = vec![SiftScopeGranRefC::default(); nrefs as usize];
        let mut got = 0u32;
        sift_f2a_scope_key_refs(m, r, refs.as_mut_ptr(), &mut got)?;
        let want = span_granules(m, r, span, nrefs)?;
        let unfilt = if q.is_null() { false } else { (&*q).unfiltered_excl };
        let want_filter = (meta_flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 && !unfilt;
        let mut read = 0u32;
        for w in want {
            let gidx = refs[w as usize].global_granule_idx;
            if !strides_overlap(e, gidx, span)? {
                continue;
            }
            let need = q.as_ref().filter(|q| q.has_need).map(|q| q.need);
            let (rows, dead) = e.granule_rows(gidx, RowsAsked { filter: want_filter, need, span: Some(*span) })?;
            let rows = rows.as_rows();
            read += 1;
            let member_s = sift_pg_base::guard::opt_slice(rows.member, (rows.n) as usize);
            for i in 0..rows.n {
                if !row_wanted(rows, i as usize, dead, SIFT_SCOPE_NO_MONTH) {
                    continue;
                }
                if rows.time.is_null() {
                    continue;
                }
                let tnull = !rows.time_null.is_null() && {
                    sift_pg_base::guard::opt_slice(rows.time_null, rows.n as usize)[i as usize] != 0
                };
                let ts = sift_pg_base::guard::opt_slice(rows.time, rows.n as usize)[i as usize];
                if !span_has(span, ts, tnull) {
                    continue;
                }
                let mem = member_s[i as usize];
                if skip.binary_search(&mem).is_ok() {
                    continue;
                }
                if e.owns(mem, r.scope_key)? {
                    scube_add_row_inner(acc, rows, i, slot_cut)?;
                }
            }
        }
        Ok(read)
    }
}
pub unsafe fn sift_rs_f2a_scope_overlay_slice(
    m: &crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    key: i64,
    q: *const SiftScopeQueryNeedsC,
    e: ScopeEntity<'_>,
    changed: *const i64,
    nchanged: u32,
    span: SiftScopeSpanC,
    acc: *mut SiftScopeCubeAccC,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        if span.all {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope slice: a span of the time leaf"));
        }
        if span_empty(&span) {
            return Ok(0);
        }
        let mut own = Vec::with_capacity(nchanged as usize);
        for &mem in sift_pg_base::guard::opt_slice(changed, nchanged.max(0) as usize) {
            if e.owns(mem, key)? {
                own.push(mem);
            }
        }
        let (meta_flags, slot_cut) = ((*m).hdr.flags, (*m).map_meas.slot_cut.as_ptr());
        let mut read = 0u32;
        if !r.is_null() {
            read = key_granules_slice(m, meta_flags, slot_cut, &*r, q, e, &span, &own, acc)?;
        }
        if !own.is_empty() {
            merge_and_free_cubes(&mut *acc, fetch_member_cubes(e, &own, span)?)?;
        }
        if let Some(mut added) = e.added_cube(key, store_span(span))? {
            let mres = scube_merge_inner(acc, &added);
            sift_scube_free(&mut added);
            mres?;
        }
        Ok(read)
    }
}
