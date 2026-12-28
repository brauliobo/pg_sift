use super::abi::{
    SIFT_L2_HAS_NULL_TIME, SIFT_L2_NULL_TIME_KNOWN, SIFT_SCOPE_MEMBERS_BATCH, SIFT_SMETA_DUAL_EXCL,
    SIFT_SMETA_NULL_FILTERED, TOPK_KEY_LIMIT,
};
pub use super::topk_fetch::TopkRunArgs;
pub use super::topk_fetch::topk_run;
use crate::f2::cube::abi::{
    SiftScopeEditC, SiftScopeL2RootC, SiftScopeNeedMaskC, SiftScopeNewestC,
};
use crate::f2::scope::common::{Datum, Oid};
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::f2::scope::store::over::core::CSiftF2ScopeCell;
use crate::host::agg_class_of_oid;
use crate::scope::exec::run::core::meta_topk_in_reach_impl;
use crate::scope::exec::run::pg::{
    EntityOp, cstring_to_text, f2s_pg_datum_op, f2s_pg_entity_op, pg_pfree, relation_store_shape,
    scope_excl_cube_checked, scope_key_cube, scope_l2_find, scope_months_live_vec, scope_need,
    scope_root_ordinal_checked, scope_view, scube_free,
};
use crate::shared::{CScopeSpec, SiftScopeCubeAccC};
use core::ffi::c_char;
use core::ptr;
use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64};
use sift_abi::pg::{FLOAT4OID, INT2OID, INT4OID, INT8OID, NUMERICOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{TopRowC, topn_merge_kway, topn_sort_rows};
use sift_f2_agg::scope::exec_ext::{ScopeSpanC, check_int_fk_range};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_NO_MONTH, scope_month_of, scope_year_of};
use sift_pg_base::zero::FromZeros;
const TOPN_WINDOW_READ_MAX: u32 = 4096;
pub(super) unsafe fn rel_schema_first(
    rel: *mut HostRel,
    is_table: bool,
    err: &mut SiftErrBuf,
) -> Result<(*const crate::shared::CColDef, *const i32, *const i16), SiftStatus> {
    let (mut cols_p, mut first_p, mut indkey_p) =
        (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    crate::check_status(unsafe {
        relation_store_shape(is_table, rel, &mut cols_p, &mut first_p, &mut indkey_p, err)
    })?;
    Ok((cols_p.cast(), first_p.cast(), indkey_p.cast()))
}
pub unsafe fn cell_datum(
    scale: i32,
    typid: Oid,
    c: &CSiftF2ScopeCell,
    err: &mut SiftErrBuf,
) -> Result<Datum, SiftStatus> {
    unsafe {
        match agg_class_of_oid(typid) {
            SAGG_C_I32 => Ok((c.i as i32 as u32) as Datum),
            SAGG_C_I64 => {
                if typid == NUMERICOID {
                    let mut out = 0usize;
                    let hi = if c.i < 0 { -1 } else { 0 };
                    let st = f2s_pg_datum_op(crate::scope::leaf::custom_scan::F2sPgDatumOpArgs {
                        op: 4,
                        fval: 0.0,
                        lo: c.i as u64,
                        hi,
                        i0: scale,
                        i1: 0,
                        k0: 0,
                        s: ptr::null(),
                        out: &mut out,
                        err,
                    });
                    if st != SiftStatus::Ok {
                        Err(st)
                    } else {
                        Ok(out)
                    }
                } else {
                    Ok(c.i as Datum)
                }
            }
            SAGG_C_F64 => {
                if typid == FLOAT4OID {
                    let mut out = 0usize;
                    let st = f2s_pg_datum_op(crate::scope::leaf::custom_scan::F2sPgDatumOpArgs {
                        op: 1,
                        fval: c.f,
                        lo: 0,
                        hi: 0,
                        i0: 0,
                        i1: 0,
                        k0: 0,
                        s: ptr::null(),
                        out: &mut out,
                        err,
                    });
                    if st != SiftStatus::Ok {
                        Err(st)
                    } else {
                        Ok(out)
                    }
                } else {
                    Ok(c.f.to_bits() as Datum)
                }
            }
            SAGG_C_BOOL => Ok(usize::from(c.i != 0)),
            _ => cstring_to_text(c.s, c.len as i32, err),
        }
    }
}
pub(super) fn convert_int_fk(from_type: Oid, d: Datum, to_type: Oid) -> Option<Datum> {
    let to_b = match to_type {
        INT2OID => 2u8,
        INT4OID => 4u8,
        INT8OID => 8u8,
        _ => 0u8,
    };
    let v = match from_type {
        INT2OID => i64::from(d as i16),
        INT4OID => i64::from(d as i32),
        INT8OID => d as i64,
        _ => return None,
    };
    if !check_int_fk_range(v, to_b) {
        return None;
    }
    Some(match to_b {
        2 => (v as i16 as u16) as Datum,
        4 => (v as i32 as u32) as Datum,
        _ => v as Datum,
    })
}
unsafe fn excl_time_never_null(
    sc: *mut sift_abi::HostScope,
    root: *const SiftScopeL2RootC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let sv = scope_view(sc);
        let key_ord = scope_root_ordinal_checked(sv.meta, root, err)?;
        if key_ord == u32::MAX {
            return Ok(true);
        }
        let mut ex = SiftScopeCubeAccC::default();
        if !scope_excl_cube_checked(sv.meta, key_ord, SIFT_SCOPE_NO_MONTH, false, &mut ex, err)? {
            return Ok(true);
        }
        let ex_rows = ex.row_count;
        if ex_rows == 0 || !ex.has_time {
            scube_free(&mut ex);
            return Ok(ex_rows == 0);
        }
        let y0 = scope_year_of(scope_month_of(ex.time_min));
        let y1 = scope_year_of(scope_month_of(ex.time_max));
        scube_free(&mut ex);
        let mut in_years = 0u64;
        if y1 - y0 >= 0 && y1 - y0 <= 200 {
            for yr in y0..=y1 {
                if in_years >= ex_rows {
                    break;
                }
                let mut yc = SiftScopeCubeAccC::default();
                if scope_excl_cube_checked(sv.meta, key_ord, yr, true, &mut yc, err)? {
                    in_years = in_years.wrapping_add(yc.row_count);
                    scube_free(&mut yc);
                }
            }
            if in_years == ex_rows {
                return Ok(true);
            }
        }
        if in_years == 0 {
            let (mut em, mut nem) = (ptr::null_mut(), 0u32);
            let st = crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_months(
                sv.meta, key_ord, &mut em, &mut nem, err,
            );
            st.into_result()?;
            let mut in_m = 0u64;
            for i in 0..(nem as usize) {
                if in_m >= ex_rows {
                    break;
                }
                let mo = *em.add(i);
                let mut mc = SiftScopeCubeAccC::default();
                let got = match scope_excl_cube_checked(sv.meta, key_ord, mo, false, &mut mc, err) {
                    Ok(g) => g,
                    Err(st) => {
                        pg_pfree(em);
                        return Err(st);
                    }
                };
                if got {
                    in_m = in_m.wrapping_add(mc.row_count);
                    scube_free(&mut mc);
                }
            }
            pg_pfree(em);
            return Ok(in_m == ex_rows);
        }
        Ok(false)
    }
}
pub unsafe fn known_timed(
    sc: *mut sift_abi::HostScope,
    root: *const SiftScopeL2RootC,
    key: i64,
    excl: bool,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let sv = scope_view(sc);
        if root.is_null() || sv.nchanged != 0 {
            return Ok(false);
        }
        let rf = (*root).flags;
        if (rf & SIFT_L2_NULL_TIME_KNOWN) == 0 || (rf & SIFT_L2_HAS_NULL_TIME) != 0 {
            return Ok(false);
        }
        let mut added_nt = false;
        crate::check_status(crate::guard::run_ffi(err, || {
            crate::f2::scope::store::added_rows::sift_rs_f2b_added_null_time(sc, key, &mut added_nt)
        }))?;
        if added_nt {
            return Ok(false);
        }
        let excl_len = (*sv.meta).excl.len;
        if !excl || excl_len == 0 {
            return Ok(true);
        }
        excl_time_never_null(sc, root, err)
    }
}
unsafe fn time_never_null(
    sc: *mut sift_abi::HostScope,
    root: *const SiftScopeL2RootC,
    key: i64,
    stored: bool,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let sv = scope_view(sc);
        if root.is_null() || (stored && sv.nchanged > 0) {
            return Ok(false);
        }
        let m = &*sv.meta;
        let dual_unfiltered = !stored
            && (m.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0
            && (m.hdr.flags & SIFT_SMETA_NULL_FILTERED) == 0;
        if sv.nchanged == 0 && ((*root).flags & SIFT_L2_NULL_TIME_KNOWN) != 0 {
            let mut added_nt = false;
            crate::check_status(crate::guard::run_ffi(err, || {
                crate::f2::scope::store::added_rows::sift_rs_f2b_added_null_time(
                    sc,
                    key,
                    &mut added_nt,
                )
            }))?;
            if ((*root).flags & SIFT_L2_HAS_NULL_TIME) != 0 || added_nt {
                return Ok(false);
            }
            if !dual_unfiltered || m.excl.len == 0 || { excl_time_never_null(sc, root, err)? } {
                return Ok(true);
            }
        }
        if stored && sv.has_added_cube() {
            return Ok(false);
        }
        let mut q = CSiftScopeQueryNeeds {
            month: SIFT_SCOPE_NO_MONTH,
            has_need: true,
            need: scope_need(sc),
            unfiltered_excl: !stored && (m.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
            ..CSiftScopeQueryNeeds::default()
        };
        let all = if stored {
            (*root).row_count
        } else {
            let (mut c, mut exact) = (SiftScopeCubeAccC::default(), false);
            if !(scope_key_cube(sc, key, &q, &mut c, &mut exact, err)?) {
                return Ok(exact);
            }
            let rc = c.row_count;
            scube_free(&mut c);
            rc
        };
        let months = scope_months_live_vec(sv.meta, root, sv.entity, err)?;
        let mut in_months = 0u64;
        for mo in months {
            if in_months >= all {
                break;
            }
            q.month = mo;
            let mut c = SiftScopeCubeAccC::default();
            let got = if stored {
                let mut h = false;
                crate::check_status(
                    crate::f2::cube::object::sift_rs_f2a_scope_key_cube_mask_stored(
                        sv.meta,
                        root,
                        q.month,
                        SiftScopeNeedMaskC::default(),
                        &raw mut c,
                        &mut h,
                        err,
                    ),
                )?;
                h
            } else {
                let mut exact = false;
                scope_key_cube(sc, key, &q, &mut c, &mut exact, err)?
            };
            if got {
                in_months = in_months.wrapping_add(c.row_count);
                scube_free(&mut c);
            }
        }
        Ok(in_months == all)
    }
}
struct TopnCollectKeyArgs<'a0, 'a1, 'a2, 'a3> {
    sc: *mut sift_abi::HostScope,
    sp: &'a0 CScopeSpec,
    w: &'a1 ScopeMonthWindowC,
    ring: i32,
    key: i64,
    tie_leaf: i32,
    why: &'a2 mut *const c_char,
    err: &'a3 mut SiftErrBuf,
}
unsafe fn topn_collect_key(
    TopnCollectKeyArgs {
        sc,
        sp,
        w,
        ring,
        key,
        tie_leaf,
        why,
        err,
    }: TopnCollectKeyArgs<'_, '_, '_, '_>,
) -> Result<Option<Vec<TopRowC>>, SiftStatus> {
    let sv = unsafe { scope_view(sc) };
    let mut rbuf = SiftScopeL2RootC::default();
    let root = unsafe { scope_l2_find(&*sv.meta, key, &mut rbuf, err)? };
    let edited = sv.nchanged > 0;
    let want = if edited { sp.limit * 2 } else { sp.limit } as u32;
    let lo = if w.ranged { w.lo } else { i64::MIN };
    let hi = if w.ranged && !w.hi_max {
        w.hi - 1
    } else {
        i64::MAX
    };
    if w.ranged && ring != 0 {
        *why = c"a window of the facts is read from the ring of their time leaf alone".as_ptr();
        return Ok(None);
    }
    let not_null = w.ranged
        || sp.leaf_not_null
        || (ring == 0
            && sp.nulls_first
            && unsafe { time_never_null(sc, root, key, sp.excl_col > 0, err)? });
    if !unsafe {
        crate::f2::cube::topk::sift_scope_ring_serves(
            sv.meta,
            ring as u32,
            sp.nulls_first,
            not_null,
        )
    } {
        *why = c"a row of the key may have a NULL order value, which sorts first".as_ptr();
        return Ok(None);
    }
    if ring != 0 && edited {
        let mut arank = false;
        crate::check_status(unsafe {
            crate::guard::run_ffi(err, || {
                crate::f2::scope::store::delta::serve::sift_rs_f2b_scope_added_rank(
                    sc,
                    key,
                    ring,
                    sp.limit,
                    ptr::null(),
                    &mut arank,
                )
            })
        })?;
        if arank {
            *why = c"rows the summary lacks rank among the newest of a ring the pair edits leave unchecked".as_ptr();

            return Ok(None);
        }
    }
    if !root.is_null() && w.ranged && hi < i64::MAX && ring == 0 && !edited {
        if !unsafe { meta_topk_in_reach_impl(sv.meta, &key, 1, hi, want as i32, err)? } {
            *why = c"the rows of the key above the window are more than a read of its ring takes"
                .as_ptr();

            return Ok(None);
        }
    }
    let mut rows: Vec<SiftScopeNewestC> = Vec::new();
    let mut complete = true;
    let mut tie_at_cut = false;
    if !root.is_null() {
        let mut req = want.max(1);
        loop {
            rows.resize(req as usize, SiftScopeNewestC::default());
            let mut from_ring = 0u32;
            let mut got = 0u32;
            let tac_ptr = if sp.tie_col > 0 {
                &raw mut tie_at_cut
            } else {
                ptr::null_mut()
            };
            crate::check_status(unsafe {
                crate::f2::cube::topk::sift_rs_f2a_scope_latest_ring(
                    crate::cube::topk::rings::SiftRsF2aScopeLatestRingArgs {
                        m: sv.meta,
                        r: &*root,
                        ring: ring as u32,
                        n: req,
                        filtered: false,
                        e: sv.entity,
                        out: rows.as_mut_ptr(),
                        from_ring: &mut from_ring,
                        tie_at_cut: tac_ptr,
                        got_out: &mut got,
                        err,
                    },
                )
            })?;
            let got_u = got as usize;
            complete = got < req || (got_u > 0 && rows[got_u - 1].time < lo);
            let last_got_time = if got_u > 0 { rows[got_u - 1].time } else { 0 };
            let mut in_n = 0usize;
            for i in 0..got_u {
                if rows[i].time >= lo && rows[i].time <= hi {
                    rows[in_n] = rows[i];
                    in_n += 1;
                }
            }
            if complete || (in_n as u32) >= want || req * 4 > TOPN_WINDOW_READ_MAX {
                if sp.tie_col > 0 {
                    tie_at_cut &= in_n > 0 && rows[in_n - 1].time == last_got_time;
                }
                rows.truncate(in_n);
                break;
            }
            req *= 4;
        }
    }
    if !complete && (rows.len() as u32) < want {
        *why =
            c"the rows of the key above the window are more than a read of its ring takes".as_ptr();

        return Ok(None);
    }
    let mut flat = rows;
    if sp.tie_col > 0 && !flat.is_empty() && tie_at_cut {
        let cut_time = flat[flat.len() - 1].time;
        let mut ties_ptr = ptr::null_mut();
        let mut nties = 0u32;
        crate::check_status(unsafe {
            crate::f2::cube::topk::sift_rs_f2a_scope_ring_ties(
                crate::cube::topk::rings::SiftRsF2aScopeRingTiesArgs {
                    m: sv.meta,
                    r: root,
                    ring: ring as u32,
                    value: cut_time,
                    e: sv.entity,
                    out: &mut ties_ptr,
                    n_out: &mut nties,
                    err,
                },
            )
        })?;
        let keep = flat.iter().take_while(|r| r.time != cut_time).count();
        let total = keep + nties as usize;
        if total < flat.len() {
            unsafe {
                pg_pfree(ties_ptr);
                *why = c"the ring keeps fewer of the rows tied at its cut than the limit needs"
                    .as_ptr();
            }
            return Ok(None);
        }
        flat.truncate(keep);
        let ties_sl = unsafe { crate::guard::opt_slice(ties_ptr, nties as usize) };
        flat.extend_from_slice(ties_sl);
        unsafe { pg_pfree(ties_ptr) };
    }
    if edited && !flat.is_empty() {
        let mut m: Vec<CSiftF2ScopeCell> = vec![FromZeros::new_zeroed(); flat.len()];
        let ml = sv.member_leaf;
        crate::check_status(unsafe {
            crate::guard::run_ffi(err, || {
                crate::f2::scope::store::map_cells::sift_rs_f2b_scope_cells(
                    sc,
                    flat.as_ptr().cast(),
                    flat.len() as i32,
                    &ml,
                    1,
                    m.as_mut_ptr(),
                )
            })
        })?;
        let mut ow = 0usize;
        for i in 0..flat.len() {
            let mut owns = false;
            crate::check_status(unsafe {
                crate::f2::scope::store::mem_replace::sift_rs_f2b_owns_cell(
                    sc, &m[i], key, &mut owns, err,
                )
            })?;
            if owns {
                flat[ow] = flat[i];
                ow += 1;
            }
        }
        flat.truncate(ow);
    }
    if edited && !complete && (flat.len() as i32) < sp.limit {
        *why = c"the members the key lost since the summary leave its ring short of the limit"
            .as_ptr();

        return Ok(None);
    }
    let mut added_ptr: *mut crate::f2::scope::store::added_rows::CSiftF2ScopeAdded =
        ptr::null_mut();
    let mut nadded = 0u32;
    crate::check_status(unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::scope::store::added_rows::sift_rs_f2b_added_top_ring(
                crate::scope::store::added_rows::SiftRsF2bAddedTopRingArgs {
                    sc,
                    key,
                    ring,
                    n: sp.limit as u32,
                    lo,
                    hi,
                    out: &mut added_ptr,
                    count_out: &mut nadded,
                },
            )
        })
    })?;
    if nadded == u32::MAX {
        *why =
            c"the rows the summary lacks at the cut of the key exceed the overlay limit".as_ptr();

        return Ok(None);
    }
    let added = unsafe { crate::guard::opt_slice(added_ptr, nadded as usize) };
    let mut tr = Vec::new();
    let mut ta = Vec::new();
    if sp.tie_col > 0 {
        tr.resize(flat.len(), FromZeros::new_zeroed());
        ta.resize(added.len(), FromZeros::new_zeroed());
        if !flat.is_empty() {
            let st = unsafe {
                crate::guard::run_ffi(err, || {
                    crate::f2::scope::store::map_cells::sift_rs_f2b_scope_cells(
                        sc,
                        flat.as_ptr().cast(),
                        flat.len() as i32,
                        &tie_leaf,
                        1,
                        tr.as_mut_ptr(),
                    )
                })
            };
            if st != SiftStatus::Ok {
                unsafe { pg_pfree(added_ptr) };
                return Err(st);
            }
        }
        if !added.is_empty() {
            let st = unsafe {
                crate::guard::run_ffi(err, || {
                    crate::f2::scope::store::added_rows::sift_rs_f2b_added_cells(
                        sc,
                        added.as_ptr(),
                        added.len() as i32,
                        &tie_leaf,
                        1,
                        ta.as_mut_ptr(),
                    )
                })
            };
            if st != SiftStatus::Ok {
                unsafe { pg_pfree(added_ptr) };
                return Err(st);
            }
        }
    }
    let mut c_rows = Vec::with_capacity(flat.len() + added.len());
    for (i, r) in flat.iter().enumerate() {
        if sp.tie_col > 0 && tr[i].isnull {
            unsafe {
                pg_pfree(added_ptr);
                *why = c"a row of the key has a NULL tie value".as_ptr();
            }
            return Ok(None);
        }
        c_rows.push(TopRowC {
            time: r.time,
            tie: if sp.tie_col > 0 { tr[i].i } else { 0 },
            key,
            seq: c_rows.len() as i32,
            added: false,
            ring_time: r.time,
            ring_gidx: r.gidx,
            ring_row_ord: r.row_ord,
            add_time: 0,
            add_src: 0,
            add_g: 0,
            add_row: 0,
        });
    }
    for (i, a) in added.iter().enumerate() {
        if sp.tie_col > 0 && ta[i].isnull {
            unsafe {
                pg_pfree(added_ptr);
                *why = c"a row of the key has a NULL tie value".as_ptr();
            }
            return Ok(None);
        }
        c_rows.push(TopRowC {
            time: a.time,
            tie: if sp.tie_col > 0 { ta[i].i } else { 0 },
            key,
            seq: c_rows.len() as i32,
            added: true,
            ring_time: 0,
            ring_gidx: 0,
            ring_row_ord: 0,
            add_time: a.time,
            add_src: a.src,
            add_g: a.g,
            add_row: a.row,
        });
    }
    unsafe { pg_pfree(added_ptr) };
    topn_sort_rows(&mut c_rows, sp.tie_desc);
    let have = c_rows.len().min(sp.limit.max(0) as usize);
    if (have as i32) != sp.limit && !not_null {
        *why =
            c"the key has fewer rows than the limit, and rows with a NULL order value may follow"
                .as_ptr();

        return Ok(None);
    }
    if edited {
        let cut = if (have as i32) == sp.limit {
            c_rows[have - 1].time
        } else {
            i64::MIN
        };
        let mut ed = SiftScopeEditC::default();
        crate::check_status(unsafe {
            crate::f2::cube::overlay::sift_rs_f2a_scope_overlay_classify(
                crate::cube::overlay::SiftRsF2aScopeOverlayClassifyArgs {
                    m: sv.meta,
                    r: root,
                    key,
                    e: sv.entity,
                    changed: sv.changed,
                    kept: ptr::null(),
                    n: sv.nchanged,
                    out: &mut ed,
                    err,
                },
            )
        })?;
        let (gained, ng) = if ed.exact {
            (ed.added, ed.nadded as usize)
        } else {
            (ed.own, ed.nown as usize)
        };
        let mut cubes: Vec<SiftScopeCubeAccC> =
            vec![FromZeros::new_zeroed(); SIFT_SCOPE_MEMBERS_BATCH];
        let mut has = [false; SIFT_SCOPE_MEMBERS_BATCH];
        let mut rank = false;
        let mut from = 0usize;
        while from < ng && !rank {
            let nb = SIFT_SCOPE_MEMBERS_BATCH.min(ng - from);
            has[..nb].fill(false);
            let st = unsafe {
                f2s_pg_entity_op(crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                    sc,
                    op: EntityOp::KeyCubes,
                    a0: 0,
                    a1: nb as u32,
                    span: ScopeSpanC::ALL,
                    p0: gained.add(from).cast(),
                    p1: cubes.as_mut_ptr().cast(),
                    p2: has.as_mut_ptr().cast(),
                    u_out: ptr::null_mut(),
                    b_out: ptr::null_mut(),
                    err,
                })
            };
            if st != SiftStatus::Ok {
                unsafe { crate::f2::cube::overlay::sift_scope_edit_free(&mut ed) };
                return Err(st);
            }
            for i in 0..nb {
                if has[i] {
                    rank |= cubes[i].has_time && cubes[i].time_max >= cut;
                    unsafe { scube_free(&mut cubes[i]) };
                }
            }
            from += nb;
        }
        unsafe { crate::f2::cube::overlay::sift_scope_edit_free(&mut ed) };
        if rank {
            *why = c"a member the key gained since the summary has rows among the newest".as_ptr();

            return Ok(None);
        }
    }
    c_rows.truncate(have);
    Ok(Some(c_rows))
}
pub(super) struct TopnMultiArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(super) sc: *mut sift_abi::HostScope,
    pub(super) sp: &'a0 CScopeSpec,
    pub(super) w: &'a1 ScopeMonthWindowC,
    pub(super) keys: &'a2 [i64],
    pub(super) tie_leaf: i32,
    pub(super) leaves: &'a3 [i32],
    pub(super) why: &'a4 mut *const c_char,
    pub(super) err: &'a5 mut SiftErrBuf,
}
pub(super) unsafe fn topn_multi(
    TopnMultiArgs {
        sc,
        sp,
        w,
        keys,
        tie_leaf,
        leaves,
        why,
        err,
    }: TopnMultiArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<Option<(Vec<CSiftF2ScopeCell>, Vec<i64>)>, SiftStatus> {
    unsafe {
        let (mut rings_ok, mut ring_u) = (false, 0u32);
        crate::check_status(f2s_pg_entity_op(
            crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                sc,
                op: EntityOp::RingColumn,
                a0: i64::from(sp.ring_col),
                a1: 0,
                span: ScopeSpanC::ALL,
                p0: ptr::null_mut(),
                p1: ptr::null_mut(),
                p2: ptr::null_mut(),
                u_out: &mut ring_u,
                b_out: &mut rings_ok,
                err,
            },
        ))?;
        let ring = ring_u as i32;
        if !rings_ok || ring < 0 || (keys.len() as u32) > TOPK_KEY_LIMIT {
            *why = if ring < 0 {
                c"the summary keeps no ring of the order column".as_ptr()
            } else {
                c"more keys than one top-N merges".as_ptr()
            };
            return Ok(None);
        }
        if keys.is_empty() || w.empty {
            return Ok(Some((Vec::new(), Vec::new())));
        }
        let mut streams: Vec<Vec<TopRowC>> = Vec::with_capacity(keys.len());
        for &k in keys {
            let Some(rows) = topn_collect_key(TopnCollectKeyArgs {
                sc,
                sp,
                w,
                ring,
                key: k,
                tie_leaf,
                why,
                err,
            })?
            else {
                return Ok(None);
            };
            if !rows.is_empty() {
                streams.push(rows);
            }
        }
        let slice_refs: Vec<&[TopRowC]> = streams.iter().map(|v| v.as_slice()).collect();
        let merged = topn_merge_kway(&slice_refs, sp.limit.max(0) as usize, sp.tie_desc, sp.once);
        let row_keys: Vec<i64> = merged.iter().map(|r| r.key).collect();
        let nleaves = leaves.len();
        if nleaves == 0 || merged.is_empty() {
            return Ok(Some((Vec::new(), row_keys)));
        }
        let (mut rr, mut aa) = (Vec::new(), Vec::new());
        for m in &merged {
            if m.added {
                aa.push(crate::f2::scope::store::added_rows::CSiftF2ScopeAdded {
                    time: m.add_time,
                    src: m.add_src,
                    g: m.add_g,
                    row: m.add_row,
                    pad: 0,
                });
            } else {
                rr.push(SiftScopeNewestC {
                    time: m.ring_time,
                    gidx: m.ring_gidx,
                    row_ord: m.ring_row_ord,
                });
            }
        }
        let mut cr: Vec<CSiftF2ScopeCell> = vec![FromZeros::new_zeroed(); rr.len() * nleaves];
        let mut ca: Vec<CSiftF2ScopeCell> = vec![FromZeros::new_zeroed(); aa.len() * nleaves];
        if !rr.is_empty() {
            crate::check_status(crate::guard::run_ffi(err, || {
                crate::f2::scope::store::map_cells::sift_rs_f2b_scope_cells(
                    sc,
                    rr.as_ptr().cast(),
                    rr.len() as i32,
                    leaves.as_ptr(),
                    nleaves as i32,
                    cr.as_mut_ptr(),
                )
            }))?;
        }
        if !aa.is_empty() {
            crate::check_status(crate::guard::run_ffi(err, || {
                crate::f2::scope::store::added_rows::sift_rs_f2b_added_cells(
                    sc,
                    aa.as_ptr(),
                    aa.len() as i32,
                    leaves.as_ptr(),
                    nleaves as i32,
                    ca.as_mut_ptr(),
                )
            }))?;
        }
        let mut out: Vec<CSiftF2ScopeCell> = vec![FromZeros::new_zeroed(); merged.len() * nleaves];
        let (mut ir, mut ia) = (0usize, 0usize);
        for (i, m) in merged.iter().enumerate() {
            let src = if m.added {
                let s = &ca[ia * nleaves..(ia + 1) * nleaves];
                ia += 1;
                s
            } else {
                let s = &cr[ir * nleaves..(ir + 1) * nleaves];
                ir += 1;
                s
            };
            out[i * nleaves..(i + 1) * nleaves].copy_from_slice(src);
        }
        Ok(Some((out, row_keys)))
    }
}
