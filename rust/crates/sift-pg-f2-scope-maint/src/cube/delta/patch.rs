use super::*;
use crate::cube::object::root_at;
use crate::scope::store::entity::store_span;
/// The cube of each member asked for that has rows; `free_member_cubes` frees them.
pub(crate) type MemberCubes = Vec<Option<SiftScopeCubeAccC>>;
pub(crate) unsafe fn sift_rs_f2a_scope_cube_live(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    q: &SiftScopeQueryNeedsC,
    e: ScopeEntity<'_>,
    out: &mut SiftScopeCubeAccC,
    st_in: *mut SiftScopeDeltaStatsC,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut local = SiftScopeDeltaStatsC::default();
        let st_ptr = if st_in.is_null() { &mut local } else { st_in };
        let have = sift_rs_f2a_scope_object_cube_live(m, r, q, e, out, &mut *st_ptr)?;
        if (&*st_ptr).aborted {
            *has_out = false;
            return Ok(());
        }
        let (rr, qr) = (&*r, &*q);
        let read = e.added_cube(rr.scope_key, store_span(span_month(qr.month))).inspect_err(|_| {
            if have {
                crate::f2::cube::cube::scube_free_inner(out);
            }
        })?;
        let Some(mut added) = read else {
            *has_out = have;
            return Ok(());
        };
        if have {
            let st = scube_merge_inner(&mut *out, &added);
            crate::f2::cube::cube::scube_free_inner(&mut added);
            if !st.is_ok() {
                crate::f2::cube::cube::scube_free_inner(out);
                return st;
            }
        } else {
            *out = added;
        }
        *has_out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_scope_months_live(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    e: ScopeEntity<'_>,
    months: &mut *mut i32,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mr, rr) = (m, &*r);
        let mut nm = 0u32;
        sift_rs_f2a_scope_monthmap_nmonths(m, &*r, &mut nm)?;
        let more = e.added_months(rr.scope_key)?;
        let (mut excl_m, mut nexcl) = (ptr::null_mut(), 0u32);
        if (mr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0 && mr.excl.len() > 0 {
            let ord = sift_rs_f2a_scope_root_ordinal(m, &*r)?;
            if ord != u32::MAX {
                sift_rs_f2a_scope_excl_months(m, ord, &mut excl_m, &mut nexcl)?;
            }
        }
        let mut bk = vec![SiftScopeMonthBucketC::default(); (nm as usize).max(1)];
        if nm > 0 {
            let mut got = 0u32;
            let st = sift_rs_f2a_scope_monthmap_buckets(m, &*r, &mut bk, nm, &mut got);
            if !st.is_ok() {
                pfree(excl_m);
                return st;
            }
        }
        let total = more.len() + (nm + nexcl) as usize;
        let mut v = Vec::with_capacity(total);
        for b in &bk[..nm as usize] {
            v.push(b.month_id);
        }
        v.extend_from_slice(&more);
        if nexcl > 0 && !excl_m.is_null() {
            v.extend_from_slice(sift_pg_base::guard::opt_slice(excl_m, nexcl as usize));
        }
        pfree(excl_m);
        v.sort_unstable();
        v.dedup();
        let out_p = palloc(v.len().max(1) * size_of::<i32>(), false).cast::<i32>();
        sift_pg_base::guard::write_slice(out_p, v.as_ref());
        *months = out_p;
        *n_out = v.len() as u32;
        Ok(())
    }
}
pub(in crate::cube) fn sift_rs_f2a_scope_cube_patch(
    acc: &mut SiftScopeCubeAccC,
    q: &SiftScopeQueryNeedsC,
    e: ScopeEntity<'_>,
    added: &[i64],
    removed: &[i64],
) -> Result<bool, sift_host::SiftError> {
    if added.len() + removed.len() > SIFT_SCOPE_PATCH_MEMBERS as usize {
        return Err(crate::err_of(
            SiftStatus::ErrInvariant,
            "scope patch: more changed members than the fast path takes",
        ));
    }
    let mut all = Vec::with_capacity(added.len() + removed.len());
    all.extend_from_slice(added);
    all.extend_from_slice(removed);
    all.sort_unstable();
    all.dedup();
    let mut cubes = fetch_member_cubes(e, &all, span_month(q.month))?;
    let done = patch_members(acc, q, &all, &cubes, added, removed);
    free_member_cubes(&mut cubes);
    done
}
fn patch_members(
    acc: &mut SiftScopeCubeAccC,
    q: &SiftScopeQueryNeedsC,
    all: &[i64],
    cubes: &MemberCubes,
    added: &[i64],
    removed: &[i64],
) -> Result<bool, sift_host::SiftError> {
    let cube_of = |member: i64| all.binary_search(&member).ok().and_then(|at| cubes[at].as_ref());
    {
        for &member in removed {
            if let Some(cube) = cube_of(member) {
                let mut ok = false;
                sift_rs_f2a_scope_cube_take_out(acc, cube, q, &mut ok)?;
                if !ok {
                    return Ok(false);
                }
            }
        }
        for &member in added {
            if let Some(cube) = cube_of(member) {
                scube_merge_inner(acc, cube)?;
            }
        }
    }
    Ok(true)
}
pub(crate) fn fetch_member_cubes(
    e: ScopeEntity<'_>,
    ids: &[i64],
    span: SiftScopeSpanC,
) -> Result<MemberCubes, sift_host::SiftError> {
    let (mut cubes, mut has) =
        (ids.iter().map(|_| SiftScopeCubeAccC::default()).collect::<Vec<_>>(), vec![false; ids.len()]);
    if !ids.is_empty() {
        e.members_cubes(ids, store_span(span), &mut cubes, &mut has)?;
    }
    Ok(cubes.into_iter().zip(has).map(|(cube, has)| has.then_some(cube)).collect())
}
pub(crate) fn free_member_cubes(cubes: &mut MemberCubes) {
    for cube in cubes.iter_mut().flatten() {
        // SAFETY: `fetch_member_cubes` filled the cube, which the caller frees once.
        crate::f2::cube::cube::scube_free_inner(cube);
    }
}
pub(in crate::cube) fn sift_rs_f2a_inspect_roots_with_ring(
    m: &SiftScopeMetaC,
    out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    let (mr, mut n) = (m, 0i32);
    for k in 0..mr.hdr.nkeys {
        let root = root_at(m, k)?;
        if root.topk_count > 0 {
            n += 1;
        }
    }
    *out = n;
    Ok(())
}
