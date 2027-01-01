use super::abi::SIFT_SCOPE_MEMBERS_BATCH;
use super::cube::OwnedCube;
use super::member_read::check_month_utc_safe;
use crate::f2::cube::abi::SiftScopeNeedMaskC;
use crate::f2::scope::common::check_interrupts_rs;
use crate::f2::scope::exec::map_each::EmCubeReader;
use crate::scope::exec::run::abi::to_f2b_span;
use crate::scope::exec::run::pg::{scope_entity_months_vec, scube_copy, scube_free, scube_merge};
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{CScopeSpec, SiftScopeCubeAccC};
use sift_f2_agg::scope::exec_ext::{DistWindowPartsC, ScopeSpanC};
use sift_f2_cube::shape::{scope_month_end, scope_month_first, scope_month_of};
use sift_host::SiftError;

/// The rows of each member in edge `e`, to be added to the member's stored whole months if the window has any.
/// Stored months keep no distinct sets, so the edges that join them are read without theirs.
pub(crate) fn joined_edge_cubes(
    sc: &ScopeHandle,
    members: &[i64],
    dp: &DistWindowPartsC,
    e: usize,
    cubes: &mut [SiftScopeCubeAccC],
    has: &mut [bool],
) -> Result<(), SiftError> {
    sc.entity().members_cubes(members, to_f2b_span(dp.edges[e]), cubes, has)?;
    if dp.has_whole {
        // A set that the shape no longer counts stays owned by its cube, which frees it.
        cubes.iter_mut().for_each(|cube| cube.shape.ndsets = 0);
    }
    Ok(())
}
pub(super) unsafe fn read_member_partial<F>(
    sc: &ScopeHandle,
    meta: &crate::f2::cube::abi::SiftScopeMetaC,
    sp: &CScopeSpec,
    incl_excl: bool,
    need: SiftScopeNeedMaskC,
    dp: &DistWindowPartsC,
    members: &[i64],
    rollup_out: &mut Option<&mut SiftScopeCubeAccC>,
    has_rollup: &mut Option<&mut bool>,
    inexact: &mut bool,
    fallback: &mut Option<&'static core::ffi::CStr>,
    add_row: &mut F,
) -> Result<(), SiftError>
where
    F: FnMut(&SiftScopeCubeAccC, i64, i32, &mut bool) -> Result<(), SiftError>,
{
    unsafe {
        let mut reader = EmCubeReader::open(meta, need)?;
        let mut edge_cubes: Vec<SiftScopeCubeAccC> = super::super::empty_cubes(SIFT_SCOPE_MEMBERS_BATCH);
        let mut edge_has = [false; SIFT_SCOPE_MEMBERS_BATCH];
        if sp.by_month {
            if dp.has_whole {
                for &eid in members {
                    if *inexact {
                        break;
                    }
                    check_interrupts_rs()?;
                    for mo in scope_entity_months_vec(meta, eid, incl_excl)? {
                        if *inexact {
                            break;
                        }
                        if mo < dp.whole_lo || mo > dp.whole_hi {
                            continue;
                        }
                        if !check_month_utc_safe(sp, mo, fallback, inexact)? {
                            break;
                        }
                        let mut acc = OwnedCube::default();
                        let got = reader.read_cube(sc, eid, mo, mo, incl_excl, None, &mut acc.0, inexact)?;
                        if *inexact {
                            break;
                        }
                        if got && acc.0.row_count > 0 {
                            add_row(&acc.0, eid, mo, inexact)?;
                        }
                    }
                }
            }
            // dist_window_split coalesces adjacent partial edges into one span; split by month.
            let mut month_edges = [(0i32, ScopeSpanC::default()); 2];
            let mut nme = 0usize;
            for e in 0..(dp.nedges as usize) {
                let spn = dp.edges[e];
                let m0 = scope_month_of(spn.lo);
                let m1 = scope_month_of(spn.hi - 1);
                if m0 == m1 {
                    month_edges[nme] = (m0, spn);
                    nme += 1;
                } else {
                    month_edges[nme] =
                        (m0, ScopeSpanC { all: false, hi_open: false, lo: spn.lo, hi: scope_month_end(m0) });
                    month_edges[nme + 1] =
                        (m1, ScopeSpanC { all: false, hi_open: false, lo: scope_month_first(m1), hi: spn.hi });
                    nme += 2;
                }
            }
            for &(edge_mo, edge_span) in &month_edges[..nme] {
                if *inexact || !check_month_utc_safe(sp, edge_mo, fallback, inexact)? {
                    break;
                }
                for batch in members.chunks(SIFT_SCOPE_MEMBERS_BATCH) {
                    if *inexact {
                        break;
                    }
                    check_interrupts_rs()?;
                    let nb = batch.len();
                    sc.entity().members_cubes(
                        batch,
                        to_f2b_span(edge_span),
                        &mut edge_cubes[..nb],
                        &mut edge_has[..nb],
                    )?;
                    let mut err_opt: Option<SiftError> = None;
                    for (i, &eid) in batch.iter().enumerate() {
                        if !edge_has[i] {
                            continue;
                        }
                        if err_opt.is_none() && !*inexact && edge_cubes[i].row_count > 0 {
                            if let Err(err) = crate::f2::cube::abi::sift_f2a_scope_meta_fit(meta, &mut edge_cubes[i])
                                .and_then(|()| add_row(&edge_cubes[i], eid, edge_mo, inexact))
                            {
                                err_opt = Some(err);
                            }
                        }
                        scube_free(&mut edge_cubes[i]);
                    }
                    if let Some(err) = err_opt {
                        return Err(err);
                    }
                }
            }
            return Ok(());
        }
        for batch in members.chunks(SIFT_SCOPE_MEMBERS_BATCH) {
            if *inexact {
                break;
            }
            check_interrupts_rs()?;
            let nb = batch.len();
            let mut accs: Vec<OwnedCube> = (0..nb).map(|_| OwnedCube::default()).collect();
            let mut have = [false; SIFT_SCOPE_MEMBERS_BATCH];
            if dp.has_whole {
                for (i, &eid) in batch.iter().enumerate() {
                    have[i] = reader.read_cube(
                        sc,
                        eid,
                        dp.whole_lo,
                        dp.whole_hi,
                        incl_excl,
                        None,
                        &mut accs[i].0,
                        inexact,
                    )?;
                    if *inexact {
                        break;
                    }
                }
            }
            for e in 0..(dp.nedges as usize) {
                joined_edge_cubes(sc, batch, dp, e, &mut edge_cubes[..nb], &mut edge_has[..nb])?;
                let mut err_opt: Option<SiftError> = None;
                for i in 0..nb {
                    if !edge_has[i] {
                        continue;
                    }
                    if err_opt.is_none() {
                        if have[i] {
                            if let Err(err) = scube_merge(&mut accs[i].0, &edge_cubes[i]) {
                                err_opt = Some(err);
                            }
                            scube_free(&mut edge_cubes[i]);
                        } else {
                            accs[i].0 = core::mem::take(&mut edge_cubes[i]);
                            have[i] = true;
                            if let Err(err) = crate::f2::cube::abi::sift_f2a_scope_meta_fit(meta, &mut accs[i].0) {
                                err_opt = Some(err);
                            }
                        }
                    } else {
                        scube_free(&mut edge_cubes[i]);
                    }
                }
                if let Some(err) = err_opt {
                    return Err(err);
                }
            }
            for (i, &eid) in batch.iter().enumerate() {
                if *inexact {
                    break;
                }
                if have[i] && accs[i].0.row_count > 0 {
                    add_row(&accs[i].0, eid, 0, inexact)?;
                    if sp.member_rollup
                        && let (Some(ro), Some(hr)) = (rollup_out.as_deref_mut(), has_rollup.as_deref_mut())
                    {
                        if *hr {
                            scube_merge(ro, &accs[i].0)?;
                        } else {
                            *ro = scube_copy(&accs[i].0)?;
                            *hr = true;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
