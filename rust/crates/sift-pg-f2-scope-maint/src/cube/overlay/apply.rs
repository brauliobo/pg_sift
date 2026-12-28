use super::*;
use core::ffi::c_void;
use sift_pg_base::zero::FromZeros;
unsafe fn parts_clean(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    e: *const sift_abi::HostScopeEntity,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut prev = 0u64;
        for j in 0..r.l1_count {
            let mut nd = SiftScopeL1NodeC::default();
            crate::check_status(sift_f2a_scope_node_at(m, r.l1_first + j, &mut nd, err))?;
            let clean = for_each_node_part_gen(m, &nd, err, |_, gen_val| {
                if gen_val == prev {
                    return Ok(true);
                }
                let mut dirty = false;
                crate::check_status(sift_f2a_ent_part_dirty(e, gen_val, &mut dirty, &mut *err))?;
                if dirty {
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
#[derive(Debug)]
pub struct SiftRsF2aScopeOverlayKeyCubeArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub m: *const crate::cube::abi::SiftScopeMetaC,
    pub r: *const SiftScopeL2RootC,
    pub shape: SiftScopeShapeC,
    pub q: &'a0 SiftScopeQueryNeedsC,
    pub e: *const sift_abi::HostScopeEntity,
    pub ed: &'a1 SiftScopeEditC,
    pub out: *mut SiftScopeCubeAccC,
    pub exact: &'a2 mut bool,
    pub have_out: &'a3 mut bool,
    pub err: &'a4 mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_scope_overlay_key_cube(
    SiftRsF2aScopeOverlayKeyCubeArgs {
        m,
        r,
        shape,
        q,
        e,
        ed,
        out,
        exact,
        have_out,
        err,
    }: SiftRsF2aScopeOverlayKeyCubeArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let (qr, edr) = (q, &*ed);
        *exact = true;
        if edr.nchanged == 0 {
            if !r.is_null() {
                let (mut stats, mut has) = (SiftScopeDeltaStatsC::default(), false);
                let st = sift_f2a_scope_cube_live(
                    crate::cube::delta::patch::SiftRsF2aScopeCubeLiveArgs {
                        m,
                        r,
                        q: qr,
                        e,
                        out,
                        st_in: &mut stats,
                        has_out: &mut has,
                        err,
                    },
                );
                if st.is_ok() {
                    *exact = !stats.aborted;
                    *have_out = has;
                }
                return st;
            }
            crate::try_status!(scube_init_inner(out, shape, err));
            sift_scube_free(out);
            *have_out = false;
            return SiftStatus::Ok;
        }
        let nedit = edr.nadded + edr.nremoved;
        let try_patch = if edr.exact && nedit <= SIFT_SCOPE_PATCH_MEMBERS {
            if r.is_null() {
                true
            } else {
                match parts_clean(m, &*r, e, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                }
            }
        } else {
            false
        };
        if try_patch {
            let mut have = false;
            if !r.is_null() {
                crate::try_status!(sift_f2a_scope_key_gross_cube(m, r, qr, out, &mut have, err));
            }
            if !have {
                crate::try_status!(scube_init_inner(out, shape, err));
            }
            let mut patch_res = 0u32;
            let st =
                sift_f2a_scope_cube_patch(crate::cube::delta::patch::SiftRsF2aScopeCubePatchArgs {
                    acc: out,
                    q: qr,
                    e,
                    added: edr.added,
                    nadded: edr.nadded,
                    removed: edr.removed,
                    nremoved: edr.nremoved,
                    rc_out: &mut patch_res,
                    err,
                });
            if !st.is_ok() {
                sift_scube_free(out);
                return st;
            }
            if patch_res == SIFT_PATCH_OK {
                let has = (*out).row_count > 0;
                if !has {
                    sift_scube_free(out);
                }
                *have_out = has;
                return SiftStatus::Ok;
            }
            sift_scube_free(out);
        }
        let mut meta_flags = 0u32;
        let mut slot_cut: *const [f64; 2] = ptr::null();
        sift_f2a_meta_overlay_info(m, &mut meta_flags, &mut slot_cut);
        let ex = sift_pg_base::try_status!(
            value,
            nodes_cube(crate::cube::overlay::NodesCubeArgs {
                m,
                meta_flags,
                slot_cut,
                r,
                shape,
                q: qr,
                e,
                ed: edr,
                out,
                err
            })
        );
        let has = (*out).row_count > 0;
        if !has {
            sift_scube_free(out);
        }
        *exact = ex;
        *have_out = has;
        SiftStatus::Ok
    }
}
unsafe fn strides_overlap(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    span: &SiftScopeSpanC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let (mut st_ptr, mut n) = (ptr::null(), 0u32);
        crate::check_status(sift_f2a_ent_strides(e, gidx, &mut st_ptr, &mut n, err))?;
        if n == 0 {
            return Ok(true);
        }
        let strides = slice::from_raw_parts(st_ptr, n as usize);
        for s in strides {
            if span_meets(span, s.time_min, s.time_max) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
unsafe fn span_granules(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    span: &SiftScopeSpanC,
    nrefs: u32,
    err: &mut SiftErrBuf,
) -> Result<Vec<u32>, SiftStatus> {
    unsafe {
        let mut ng = 0u32;
        crate::check_status(sift_f2a_monthmap_ngranules(m, r, &mut ng, err))?;
        let cap = ng.max(1);
        let mut ords = vec![0u32; cap as usize];
        let mut held = vec![0u8; nrefs as usize];
        let mo_lo = scope_month_of(span.lo);
        let mo_hi = span_last_month(span);
        for mo in mo_lo..=mo_hi {
            let mut k = 0u32;
            let st = sift_f2a_monthmap_granules(m, r, mo, ords.as_mut_ptr(), cap, &mut k, err);
            st.into_result()?;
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
struct KeyGranulesSliceArgs<'a0, 'a1, 'a2, 'a3> {
    m: *const crate::cube::abi::SiftScopeMetaC,
    meta_flags: u32,
    slot_cut: *const [f64; 2],
    r: &'a0 SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    e: *const sift_abi::HostScopeEntity,
    span: &'a1 SiftScopeSpanC,
    skip: &'a2 [i64],
    acc: *mut SiftScopeCubeAccC,
    err: &'a3 mut SiftErrBuf,
}
unsafe fn key_granules_slice(
    KeyGranulesSliceArgs {
        m,
        meta_flags,
        slot_cut,
        r,
        q,
        e,
        span,
        skip,
        acc,
        err,
    }: KeyGranulesSliceArgs<'_, '_, '_, '_>,
) -> Result<u32, SiftStatus> {
    unsafe {
        let mut nrefs = 0u32;
        crate::check_status(sift_f2a_scope_key_refs(
            m,
            r,
            ptr::null_mut(),
            &mut nrefs,
            err,
        ))?;
        if nrefs == 0 {
            return Ok(0);
        }
        let mut refs = vec![SiftScopeGranRefC::default(); nrefs as usize];
        let mut got = 0u32;
        crate::check_status(sift_f2a_scope_key_refs(
            m,
            r,
            refs.as_mut_ptr(),
            &mut got,
            err,
        ))?;
        let want = span_granules(m, r, span, nrefs, err)?;
        let unfilt = if q.is_null() {
            false
        } else {
            (*q).unfiltered_excl
        };
        let want_filter =
            (meta_flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 && !unfilt;
        let mut read = 0u32;
        for w in want {
            let gidx = refs[w as usize].global_granule_idx;
            if !strides_overlap(e, gidx, span, err)? {
                continue;
            }
            let mut rows: SiftScopeRowsFullC = FromZeros::new_zeroed();
            let rows = {
                let p = &raw mut rows;
                (*p).want_filter = want_filter;
                if !q.is_null() && (*q).has_need {
                    (*p).has_need = true;
                    (*p).need = (*q).need;
                }
                (*p).span = ptr::from_ref(span).cast::<c_void>();
                &mut rows
            };
            let (mut dead, mut map) = (ptr::null(), ptr::null());
            crate::check_status(sift_f2a_ent_granule_rows(
                e, gidx, rows, &mut dead, &mut map, err,
            ))?;
            let rows = rows.as_rows();
            read += 1;
            for i in 0..rows.n {
                if !row_wanted(rows, i as usize, dead, SIFT_SCOPE_NO_MONTH) {
                    continue;
                }
                if rows.time.is_null() {
                    continue;
                }
                let tnull = !rows.time_null.is_null() && { *rows.time_null.add(i as usize) != 0 };
                let ts = *rows.time.add(i as usize);
                if !span_has(span, ts, tnull) {
                    continue;
                }
                let mem = *rows.member.add(i as usize);
                if skip.binary_search(&mem).is_ok() {
                    continue;
                }
                let mut owns = false;
                crate::check_status(sift_f2a_ent_owns(e, mem, r.scope_key, &mut owns, err))?;
                if owns {
                    crate::check_status(scube_add_row_inner(acc, rows, i, map, slot_cut, err))?;
                }
            }
        }
        Ok(read)
    }
}
#[derive(Debug)]
pub struct SiftRsF2aScopeOverlaySliceArgs<'a0, 'a1> {
    pub m: *const crate::cube::abi::SiftScopeMetaC,
    pub r: *const SiftScopeL2RootC,
    pub key: i64,
    pub q: *const SiftScopeQueryNeedsC,
    pub e: *const sift_abi::HostScopeEntity,
    pub changed: *const i64,
    pub nchanged: u32,
    pub span: SiftScopeSpanC,
    pub acc: *mut SiftScopeCubeAccC,
    pub read_out: &'a0 mut u32,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_scope_overlay_slice(
    SiftRsF2aScopeOverlaySliceArgs {
        m,
        r,
        key,
        q,
        e,
        changed,
        nchanged,
        span,
        acc,
        read_out,
        err,
    }: SiftRsF2aScopeOverlaySliceArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        if span.all {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope slice: a span of the time leaf",
            );
        }
        if span_empty(&span) {
            *read_out = 0;
            return SiftStatus::Ok;
        }
        let mut own = Vec::with_capacity(nchanged as usize);
        for &mem in sift_pg_base::guard::opt_slice(changed, nchanged.max(0) as usize) {
            let mut owns = false;
            crate::try_status!(sift_f2a_ent_owns(e, mem, key, &mut owns, err));
            if owns {
                own.push(mem);
            }
        }
        let mut meta_flags = 0u32;
        let mut slot_cut: *const [f64; 2] = ptr::null();
        sift_f2a_meta_overlay_info(m, &mut meta_flags, &mut slot_cut);
        let mut read = 0u32;
        if !r.is_null() {
            read = match key_granules_slice(KeyGranulesSliceArgs {
                m,
                meta_flags,
                slot_cut,
                r: &*r,
                q,
                e,
                span: &span,
                skip: &own,
                acc,
                err,
            }) {
                Ok(v) => v,
                Err(st) => return st,
            };
        }
        if !own.is_empty() {
            let (cubes, has) =
                match crate::f2::cube::delta::patch::fetch_member_cubes(e, &own, span, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            crate::try_status!(merge_and_free_cubes(acc, cubes, &has[..own.len()], err));
        }
        let mut added: SiftScopeCubeAccC = FromZeros::new_zeroed();
        let mut has_added = false;
        crate::try_status!(sift_f2a_ent_added_cube(
            e,
            key,
            span,
            &raw mut added,
            &mut has_added,
            err
        ));
        if has_added {
            let mst = scube_merge_inner(acc, &added, ptr::null(), err);
            sift_scube_free(&mut added);
            crate::try_status!(mst);
        }
        *read_out = read;
        SiftStatus::Ok
    }
}
