use super::abi::{
    CSiftScopeListCubeGroup, CSiftScopeListCubeHdr, CSiftScopeListCubeKeyEntry,
    SIFT_SLC_MAX_GROUPS, SIFT_SMETA_DUAL_EXCL, spec_has_agg_kind, spec_has_member_lookup,
    spec_is_scalar, to_f2b_span,
};
use super::dim_fetch::read_cube;
use super::time_member::read_member;
use crate::f2::cube::abi::{SiftScopeL2RootC, SiftScopeMonthTableC};
use crate::f2::scope::common::{Datum, Oid, check_interrupts};
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::exec::run::core::{
    bucket_datum, bucket_ok, scope_group_kr, scope_key_datum, switch_cx,
};
use crate::scope::exec::run::exec::{add_row, dim_push_row};
use crate::scope::exec::run::pg::{
    EntityOp, cstring_to_text, f2s_pg_datum_op, f2s_pg_entity_op, list_str, pg_mcxt_create,
    pg_mcxt_delete, pg_mcxt_reset, pg_pfree, scope_l2_find, scope_need, scope_root_at, scope_view,
    scube_free, scube_none, state_tail,
};
use crate::shared::{SCOPE_LAYOUT_LC_STR, SiftScopeCubeAccC};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{
    LcAggAccC, LcAggDescC, LcCellC, LcFilterDescC, LcGroupKeyC, ListCubeExecTable, SLC_FLT_EQ,
    SLC_FLT_NE, lc_dict_find,
};
use sift_f2_agg::scope::exec_ext::{ScopeSpanC, window_to_span};
use sift_f2_agg::scope::merge_lookup::{SCOPE_COL_KEY, SCOPE_COL_MONTH, scope_col_decode};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_NO_MONTH, scope_month_end, scope_month_first};
const SCOPE_COL_LC_STR: i32 = 7;
unsafe fn lc_float_to_datum(
    val: f64,
    restype: Oid,
    err: &mut SiftErrBuf,
) -> Result<Datum, SiftStatus> {
    unsafe {
        match restype {
            FLOAT8OID => Ok(val.to_bits() as Datum),
            INT8OID => Ok((val.round_ties_even() as i64) as Datum),
            INT4OID => Ok((val.round_ties_even() as i32 as u32) as Datum),
            INT2OID => Ok((val.round_ties_even() as i16 as u16) as Datum),
            FLOAT4OID | NUMERICOID => {
                let op = if restype == FLOAT4OID { 1 } else { 2 };
                let mut out = 0usize;
                let st = f2s_pg_datum_op(crate::scope::leaf::custom_scan::F2sPgDatumOpArgs {
                    op,
                    fval: val,
                    lo: 0,
                    hi: 0,
                    i0: 0,
                    i1: 0,
                    k0: 0,
                    s: ptr::null(),
                    out: &mut out,
                    err,
                });
                if st.is_ok() { Ok(out) } else { Err(st) }
            }
            _ => Ok(val.to_bits() as Datum),
        }
    }
}
unsafe fn lc_emit_group(
    st_ptr: *mut sift_abi::PgCustomScanState,
    gk: &LcGroupKeyC,
    aggs: &[LcAggAccC],
    dict_offs: &[u32],
    dict_data: *const u8,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        let old = switch_cx(st.row_cx);
        let ncols = sp.ncols.max(0) as usize;
        let mut v = vec![0usize; ncols.max(1)];
        let mut n = vec![false; ncols.max(1)];
        let mut res = Ok(());
        for (i, &c) in sift_pg_base::guard::opt_slice(sp.col, ncols)
            .iter()
            .enumerate()
        {
            if c == SCOPE_COL_KEY {
                match scope_key_datum(sp.key_type, st.km.cast(), gk.scope_key, err) {
                    Ok(d) => v[i] = d,
                    Err(s) => {
                        res = Err(s);
                        break;
                    }
                }
            } else if c == SCOPE_COL_MONTH {
                match bucket_datum(sp, st.time_grain, gk.bucket, err) {
                    Ok(d) => v[i] = d,
                    Err(s) => {
                        res = Err(s);
                        break;
                    }
                }
            } else if let Some((SCOPE_COL_LC_STR, lcs)) = scope_col_decode(c) {
                let sid = gk.str_id[lcs];
                if sid < 0 {
                    n[i] = true;
                } else {
                    let s0 = dict_offs[sid as usize] as usize;
                    let s1 = dict_offs[sid as usize + 1] as usize;
                    match cstring_to_text(dict_data.add(s0).cast(), (s1 - s0) as i32, err) {
                        Ok(d) => v[i] = d,
                        Err(s) => {
                            res = Err(s);
                            break;
                        }
                    }
                }
            } else if c >= 0 && c < sp.naggs {
                let a = &*sp.agg.add(c as usize);
                let acc = &aggs[c as usize];
                if a.kind == SAGG_COUNT_STAR || a.kind == SAGG_COUNT {
                    v[i] = acc.cnt as Datum;
                } else if acc.cnt == 0 {
                    n[i] = true;
                } else {
                    let val = match a.kind {
                        SAGG_SUM => Some(acc.sum + acc.comp),
                        SAGG_AVG => Some((acc.sum + acc.comp) / (acc.cnt as f64)),
                        SAGG_MIN => Some(acc.mn),
                        SAGG_MAX => Some(acc.mx),
                        _ => None,
                    };
                    if let Some(fv) = val {
                        match lc_float_to_datum(fv, a.restype, err) {
                            Ok(d) => v[i] = d,
                            Err(s) => {
                                res = Err(s);
                                break;
                            }
                        }
                    } else {
                        n[i] = true;
                    }
                }
            } else {
                n[i] = true;
            }
        }
        if res.is_ok() {
            res = dim_push_row(st_ptr, &mut v, &mut n, err);
        }
        switch_cx(old.cast());
        pg_mcxt_reset(st.row_cx);
        res
    }
}
pub unsafe fn list_cube_run(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    w: &ScopeMonthWindowC,
    keys: &[i64],
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        if !st.merge.is_null()
            || !crate::f2::scope::store::list::cube::sift_f2_scope_list_cube_clean(sc)
        {
            st.inexact = true;
            st.fallback = c"list cube summary has unrefreshed overlay changes".as_ptr();
            return Ok(false);
        }
        if w.ranged
            && !w.empty
            && ((w.has_lo && scope_month_first(w.first) != w.lo)
                || (!w.hi_max && scope_month_end(w.last) != w.hi))
        {
            st.inexact = true;
            st.fallback = c"list cube time window is not calendar-month aligned".as_ptr();
            return Ok(false);
        }
        let mut hdr = CSiftScopeListCubeHdr::default();
        let mut groups = [CSiftScopeListCubeGroup::default(); SIFT_SLC_MAX_GROUPS];
        let mut hdr_ok = false;
        crate::check_status(f2s_pg_entity_op(
            crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                sc,
                op: EntityOp::ListCubeHeader,
                a0: 0,
                a1: 0,
                span: ScopeSpanC::ALL,
                p0: (&raw mut hdr).cast(),
                p1: groups.as_mut_ptr().cast(),
                p2: ptr::null_mut(),
                u_out: ptr::null_mut(),
                b_out: &mut hdr_ok,
                err,
            },
        ))?;
        if !hdr_ok
            || u16::from(sp.lc_group_idx) >= hdr.ngroups
            || groups[usize::from(sp.lc_group_idx)].complete == 0
        {
            st.inexact = true;
            st.fallback = c"list cube section is missing or incomplete".as_ptr();
            return Ok(false);
        }
        let work_cx = pg_mcxt_create(ptr::null_mut(), c"sift scope list cube run".as_ptr(), err)?;
        let old_cx = switch_cx(work_cx);
        let res = (|| -> Result<bool, SiftStatus> {
            let mut dict_offs_p: *mut u32 = ptr::null_mut();
            let mut dict_data_p: *mut u8 = ptr::null_mut();
            crate::check_status(f2s_pg_entity_op(
                crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                    sc,
                    op: EntityOp::ListCubeStrings,
                    a0: 0,
                    a1: 0,
                    span: ScopeSpanC::ALL,
                    p0: (&raw mut hdr).cast(),
                    p1: (&raw mut dict_offs_p).cast(),
                    p2: (&raw mut dict_data_p).cast(),
                    u_out: ptr::null_mut(),
                    b_out: ptr::null_mut(),
                    err,
                },
            ))?;
            let dict_offs = if !dict_offs_p.is_null() && hdr.nstrings > 0 {
                slice::from_raw_parts(dict_offs_p, hdr.nstrings as usize + 1)
            } else {
                &[]
            };
            let dict_data = if !dict_offs.is_empty() && !dict_data_p.is_null() {
                slice::from_raw_parts(dict_data_p, dict_offs[hdr.nstrings as usize] as usize)
            } else {
                &[]
            };
            let mut flts: Vec<LcFilterDescC> = Vec::with_capacity(usize::from(sp.lc_nfilters));
            for f in 0..usize::from(sp.lc_nfilters) {
                let lf = sp.lc_filters[f];
                let tid = if lf.op == SLC_FLT_EQ || lf.op == SLC_FLT_NE {
                    let (s_p, s_len) = list_str(sp.lc_filter_vals.cast(), i32::from(lf.val_idx));
                    let s_sl = crate::guard::opt_slice(s_p.cast::<u8>(), s_len as usize);
                    if dict_offs.is_empty() {
                        -2
                    } else {
                        lc_dict_find(dict_offs, dict_data, s_sl)
                    }
                } else {
                    -1
                };
                flts.push(LcFilterDescC {
                    str_idx: lf.str_idx,
                    op: lf.op,
                    is_where: lf.is_where != 0,
                    target_id: tid,
                });
            }
            let naggs = sp.naggs.max(0) as usize;
            let mut aggs: Vec<LcAggDescC> = Vec::with_capacity(naggs);
            for a in sift_pg_base::guard::opt_slice(sp.agg, naggs) {
                aggs.push(LcAggDescC {
                    kind: a.kind,
                    attno: a.arg.attno,
                    fclause: a.fclause,
                });
            }
            let mut tab = ListCubeExecTable::new(naggs.max(1));
            if !w.empty {
                let bound = sp.key_given || sp.key_rel;
                let niter = if bound {
                    keys.len()
                } else {
                    hdr.nkeys as usize
                };
                for ki in 0..niter {
                    check_interrupts(err)?;
                    let sk = if bound {
                        keys[ki]
                    } else {
                        let mut ke = CSiftScopeListCubeKeyEntry::default();
                        let off = hdr.key_dir_off
                            + (ki as u64) * (size_of::<CSiftScopeListCubeKeyEntry>() as u64);
                        crate::check_status(f2s_pg_entity_op(
                            crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                                sc,
                                op: EntityOp::ListCubeKey,
                                a0: off as i64,
                                a1: size_of::<CSiftScopeListCubeKeyEntry>() as u32,
                                span: ScopeSpanC::ALL,
                                p0: (&raw mut ke).cast(),
                                p1: ptr::null_mut(),
                                p2: ptr::null_mut(),
                                u_out: ptr::null_mut(),
                                b_out: ptr::null_mut(),
                                err,
                            },
                        ))?;
                        ke.scope_key
                    };
                    st.keys_read += 1;
                    let mut cells_p: *mut LcCellC = ptr::null_mut();
                    let mut ncells = 0u32;
                    let mut read_ok = false;
                    crate::check_status(f2s_pg_entity_op(
                        crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                            sc,
                            op: EntityOp::ListCubeCells,
                            a0: sk,
                            a1: 0,
                            span: ScopeSpanC::ALL,
                            p0: (&raw mut hdr).cast(),
                            p1: (&raw mut cells_p).cast(),
                            p2: ptr::null_mut(),
                            u_out: &mut ncells,
                            b_out: &mut read_ok,
                            err,
                        },
                    ))?;
                    if !read_ok {
                        st.inexact = true;
                        return Ok(false);
                    }
                    if !cells_p.is_null() && ncells > 0 {
                        let cs = slice::from_raw_parts(cells_p, ncells as usize);
                        tab.fold_cells(sift_f2_agg::scope::exec::FoldCellsArgs {
                            scope_key: sk,
                            cells: cs,
                            lc_group_idx: sp.lc_group_idx,
                            ranged: w.ranged,
                            first_month: w.first,
                            last_month: w.last,
                            by_key: sp.by_key,
                            by_month: sp.by_month,
                            grain: st.time_grain,
                            group_strs: &sp.lc_group_str[..usize::from(sp.lc_ngroup_strs)],
                            filters: &flts,
                            agg_descs: &aggs,
                        });
                    }
                    pg_pfree(cells_p);
                }
            }
            if sp.by_month {
                for gk in &tab.keys {
                    if !bucket_ok(sp, st.time_grain, gk.bucket, err)? {
                        st.inexact = true;
                        return Ok(false);
                    }
                }
            }
            let stride = naggs.max(1);
            if !tab.keys.is_empty() {
                for (i, gk) in tab.keys.iter().enumerate() {
                    lc_emit_group(
                        st_ptr,
                        gk,
                        &tab.aggs[i * stride..(i + 1) * stride],
                        dict_offs,
                        dict_data_p,
                        err,
                    )?;
                }
            } else if !sp.by_key && !sp.by_month && sp.lc_ngroup_strs == 0 && !sp.grouped_const {
                let gk = LcGroupKeyC {
                    scope_key: 0,
                    bucket: 0,
                    str_id: [-1; SCOPE_LAYOUT_LC_STR],
                };
                let zeros = vec![LcAggAccC::default(); stride];
                lc_emit_group(st_ptr, &gk, &zeros, dict_offs, dict_data_p, err)?;
            }
            Ok(true)
        })();
        switch_cx(old_cx.cast());
        pg_mcxt_delete(work_cx);
        res
    }
}
unsafe fn read_key(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    root: *const SiftScopeL2RootC,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        st.keys_read += 1;
        let mut cube = SiftScopeCubeAccC::default();
        if read_cube(crate::scope::exec::run::dim_fetch::args::ReadCubeArgs {
            sc,
            root,
            key,
            q: *q,
            w,
            out: &mut cube,
            inexact: &mut st.inexact,
            err,
        })? {
            let res = add_row(st_ptr, &cube, key, 0, err);
            scube_free(&mut cube);
            res
        } else if spec_is_scalar(st.spec) {
            add_row(st_ptr, &*scube_none(), 0, 0, err)
        } else {
            Ok(())
        }
    }
}
enum ScopeReadOp {
    Months(*const SiftScopeL2RootC, i64),
    Merged(*const i64, u32),
}
unsafe fn read_scope_op(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    q: &CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    op: ScopeReadOp,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp_p = st.spec.cast();
        let q_p = core::ptr::from_ref(q).cast();
        let (mut ok, mut inexact, mut fallback) = (false, false, ptr::null());
        let status = match op {
            ScopeReadOp::Months(root, key) => {
                crate::f2::scope::exec::read::sift_rs_scope_read_months(
                    crate::scope::exec::read::SiftRsScopeReadMonthsArgs {
                        sc,
                        sp: sp_p,
                        grain: st.time_grain,
                        merging: !st.merge.is_null(),
                        root: root.cast(),
                        key,
                        q: q_p,
                        w,
                        add_row: ptr::null(),
                        add_arg: st_ptr,
                        keys_read: &mut st.keys_read,
                        inexact: &mut inexact,
                        fallback: &mut fallback,
                        ok_out: &mut ok,
                        err,
                    },
                )
            }
            ScopeReadOp::Merged(keys_ptr, nkeys) => {
                crate::f2::scope::exec::read::sift_rs_scope_read_merged(
                    crate::scope::exec::read::SiftRsScopeReadMergedArgs {
                        sc,
                        sp: sp_p,
                        keys: keys_ptr,
                        nkeys,
                        q: q_p,
                        w,
                        add_row: ptr::null(),
                        add_arg: st_ptr,
                        keys_read: &mut st.keys_read,
                        merged_keys: &mut st.merged_keys,
                        inexact: &mut inexact,
                        ok_out: &mut ok,
                        err,
                    },
                )
            }
        };
        if status != SiftStatus::Ok {
            Err(status)
        } else {
            let st = state_tail(st_ptr);
            st.inexact |= inexact;
            if !fallback.is_null() {
                st.fallback = fallback;
            }
            Ok(ok && !st.inexact)
        }
    }
}
#[inline]
unsafe fn read_months_for(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    root: *const SiftScopeL2RootC,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe { read_scope_op(st_ptr, sc, q, w, ScopeReadOp::Months(root, key), err) }
}
#[inline]
unsafe fn read_merged_call(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    keys_ptr: *const i64,
    nkeys: u32,
    q: &CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe { read_scope_op(st_ptr, sc, q, w, ScopeReadOp::Merged(keys_ptr, nkeys), err) }
}
pub unsafe fn read_summary(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    w: &ScopeMonthWindowC,
    keys: &[i64],
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        let sv = scope_view(sc);
        let meta_flags = (*sv.meta).hdr.flags;
        let need = scope_need(sc);
        let q = CSiftScopeQueryNeeds {
            minmax: spec_has_agg_kind(st.spec, false),
            distinct: spec_has_agg_kind(st.spec, true),
            dim_bins: sp.has_dim_usage && need.dim_bins,
            month: SIFT_SCOPE_NO_MONTH,
            has_need: true,
            need,
            unfiltered_excl: sp.excl_col == 0 && (meta_flags & SIFT_SMETA_DUAL_EXCL) != 0,
            ..CSiftScopeQueryNeeds::default()
        };
        let keys_bound = sp.key_given || sp.key_rel;
        let keys_listed = sp.key_array || sp.key_rel;
        if !w.empty && (!keys_bound || !keys.is_empty()) {
            let mut pe_ok = false;
            crate::check_status(crate::guard::run_ffi(err, || {
                crate::f2::scope::store::over::dv::sift_rs_f2b_prepare_exclusions(
                    sc,
                    to_f2b_span(window_to_span(w)),
                    &mut pe_ok,
                )
            }))?;
            if !pe_ok {
                st.fallback = c"the exclusion overlay exceeds its row limit".as_ptr();
                return Ok(false);
            }
        }
        if sp.by_member || spec_has_member_lookup(sp) {
            if sp.nlookups > 0 {
                let kd = if st.emit_key && !keys.is_empty() {
                    scope_key_datum(sp.key_type, st.km.cast(), keys[0], err)?
                } else {
                    0
                };
                let mut ok = false;
                let status = crate::f2::scope::exec::lookup_exec::sift_rs_scope_lookup_read_member(
                    crate::scope::exec::lookup_exec::SiftRsScopeLookupReadMemberArgs {
                        sc,
                        sp: st.spec.cast(),
                        dx: (&raw const st.dx).cast(),
                        ext: (&raw const st.dim_ext),
                        grain: st.time_grain,
                        w,
                        key: if keys.is_empty() { 0 } else { keys[0] },
                        kdatum: kd,
                        nkeys: keys.len() as u32,
                        emit_fn: ptr::null(),
                        emit_arg: st_ptr,
                        keys_read: &mut st.keys_read,
                        inexact: &mut st.inexact,
                        fallback: &mut st.fallback,
                        ok_out: &mut ok,
                        err,
                    },
                );
                return if status != SiftStatus::Ok {
                    Err(status)
                } else {
                    Ok(ok)
                };
            }
            let mut rollup = SiftScopeCubeAccC::default();
            let mut has_rollup = false;
            let ok = if keys.is_empty() {
                true
            } else {
                let mut cb =
                    |c: &SiftScopeCubeAccC, k: i64, mo: i32, eb: &mut sift_abi::SiftErrBuf| {
                        add_row(st_ptr, c, k, mo, eb)
                    };
                read_member(
                    sc,
                    sp,
                    st.time_grain,
                    w,
                    keys[0],
                    if sp.member_rollup {
                        Some(&mut rollup)
                    } else {
                        None
                    },
                    if sp.member_rollup {
                        Some(&mut has_rollup)
                    } else {
                        None
                    },
                    &mut st.keys_read,
                    &mut st.inexact,
                    &mut st.fallback,
                    &mut cb,
                    err,
                )?
            };
            if ok && sp.member_rollup {
                st.member_is_null = true;
                let res = if has_rollup {
                    let r = add_row(st_ptr, &rollup, 0, 0, err);
                    scube_free(&mut rollup);
                    r
                } else if sp.nperiods == 0 {
                    add_row(st_ptr, &*scube_none(), 0, 0, err)
                } else {
                    Ok(())
                };
                st.member_is_null = false;
                res?;
            } else if has_rollup {
                scube_free(&mut rollup);
            }
            return Ok(ok && !st.inexact);
        }
        if sp.nkey_rel_groups > 0 && !sp.by_key {
            let kv_sl = crate::guard::opt_slice(st.kr_vals, keys.len());
            let kn_sl = crate::guard::opt_slice(st.kr_nulls, keys.len());
            let groups = scope_group_kr(sp, keys, kv_sl, kn_sl, err)?;
            let mut ok = true;
            for grp in groups {
                if !ok || st.inexact {
                    break;
                }
                st.cur_kr_vals = grp.vals;
                st.dim_ext.cur_kr_vals = grp.vals;
                st.cur_kr_nulls = grp.nulls;
                st.dim_ext.cur_kr_nulls = grp.nulls;
                if !sp.by_month {
                    ok = read_merged_call(
                        st_ptr,
                        sc,
                        grp.keys.as_ptr(),
                        grp.keys.len() as u32,
                        &q,
                        w,
                        err,
                    )?;
                } else if sp.has_dim_usage {
                    let mut mt = SiftScopeMonthTableC::default();
                    crate::f2::cube::cube::sift_smonth_init(&raw mut mt);
                    st.kr_mt = &mut mt;
                    for &k in &grp.keys {
                        if !ok {
                            break;
                        }
                        let mut rbuf = SiftScopeL2RootC::default();
                        let r = match scope_l2_find(&*sv.meta, k, &mut rbuf, err) {
                            Ok(p) => p,
                            Err(s) => {
                                st.kr_mt = ptr::null_mut();
                                crate::f2::cube::cube::sift_smonth_free(&raw mut mt);
                                return Err(s);
                            }
                        };
                        match read_months_for(st_ptr, sc, r, k, &q, w, err) {
                            Ok(o) => ok = o,
                            Err(s) => {
                                st.kr_mt = ptr::null_mut();
                                crate::f2::cube::cube::sift_smonth_free(&raw mut mt);
                                return Err(s);
                            }
                        }
                    }
                    st.kr_mt = ptr::null_mut();
                    let mut err_out = SiftStatus::Ok;
                    if ok && !st.inexact {
                        crate::f2::cube::cube::sift_smonth_sort(&raw const mt);
                        for i in 0..(mt.n as usize) {
                            if st.inexact {
                                break;
                            }
                            let e = &*mt.e.add(i);
                            if e.cube.row_count > 0 {
                                if let Err(s) = add_row(st_ptr, &e.cube, 0, e.month_id, err) {
                                    err_out = s;
                                    break;
                                }
                            }
                        }
                    }
                    crate::f2::cube::cube::sift_smonth_free(&raw mut mt);
                    err_out.into_result()?;
                } else {
                    let saved = st.merge;
                    let mut km_ptr = ptr::null_mut();
                    crate::check_status(crate::f2::scope::exec::merge::sift_rs_scope_merge_begin(
                        st.spec.cast(),
                        &mut km_ptr,
                        err,
                    ))?;
                    st.merge = km_ptr;
                    for &k in &grp.keys {
                        if !ok {
                            break;
                        }
                        let mut rbuf = SiftScopeL2RootC::default();
                        let r = match scope_l2_find(&*sv.meta, k, &mut rbuf, err) {
                            Ok(p) => p,
                            Err(s) => {
                                st.merge = saved;
                                crate::f2::scope::exec::merge::sift_scope_merge_free(km_ptr.cast());
                                return Err(s);
                            }
                        };
                        match read_months_for(st_ptr, sc, r, k, &q, w, err) {
                            Ok(o) => ok = o,
                            Err(s) => {
                                st.merge = saved;
                                crate::f2::scope::exec::merge::sift_scope_merge_free(km_ptr.cast());
                                return Err(s);
                            }
                        }
                    }
                    st.merge = saved;
                    if ok && !st.inexact {
                        crate::check_status(
                            crate::f2::scope::exec::merge::sift_rs_scope_merge_emit_counted(
                                km_ptr.cast(),
                                (1usize as *const u8).cast(),
                                st_ptr,
                                &mut st.merged_keys,
                                err,
                            ),
                        )?;
                    } else {
                        crate::f2::scope::exec::merge::sift_scope_merge_free(km_ptr.cast());
                    }
                }
            }
            return Ok(ok && !st.inexact);
        }
        if !keys_bound && !sp.by_key {
            let n_all = (*sv.meta).hdr.nkeys;
            return read_merged_call(st_ptr, sc, ptr::null(), n_all, &q, w, err);
        }
        if keys_listed && !sp.by_key {
            return read_merged_call(st_ptr, sc, keys.as_ptr(), keys.len() as u32, &q, w, err);
        }
        if keys_bound {
            if keys.is_empty() {
                if spec_is_scalar(st.spec) {
                    add_row(st_ptr, &*scube_none(), 0, 0, err)?;
                }
                return Ok(!st.inexact);
            }
            let mut ok = true;
            for (i, &k) in keys.iter().enumerate() {
                let mut rbuf = SiftScopeL2RootC::default();
                let root = scope_l2_find(&*sv.meta, k, &mut rbuf, err)?;
                if !st.kr_vals.is_null() {
                    let (kv, kn) = (*st.kr_vals.add(i), *st.kr_nulls.add(i));
                    st.cur_kr_vals = kv;
                    st.dim_ext.cur_kr_vals = kv;
                    st.cur_kr_nulls = kn;
                    st.dim_ext.cur_kr_nulls = kn;
                }
                if sp.by_month {
                    ok = ok && read_months_for(st_ptr, sc, root, k, &q, w, err)?;
                } else {
                    read_key(st_ptr, sc, root, k, &q, w, err)?;
                }
            }
            return Ok(ok && !st.inexact);
        }
        let mut ak_p = ptr::null_mut();
        let mut na = 0u32;
        crate::check_status(crate::f2::scope::store::added_rows::sift_rs_f2b_added_keys(
            sc, &mut ak_p, &mut na, err,
        ))?;
        let ak = crate::guard::opt_slice(ak_p, na as usize);
        let n_meta = (*sv.meta).hdr.nkeys;
        let (mut i, mut j) = (0u32, 0usize);
        let mut ok = true;
        while i < n_meta || j < ak.len() {
            let mut rbuf = SiftScopeL2RootC::default();
            let r = if i < n_meta {
                match scope_root_at(sv.meta, i, &mut rbuf, err) {
                    Ok(p) => p,
                    Err(s) => {
                        pg_pfree(ak_p);
                        return Err(s);
                    }
                }
            } else {
                ptr::null()
            };
            let (key, root) = if !r.is_null() && (j == ak.len() || (*r).scope_key <= ak[j]) {
                let k = (*r).scope_key;
                i += 1;
                if j < ak.len() && ak[j] == k {
                    j += 1;
                }
                (k, r)
            } else {
                let k = ak[j];
                j += 1;
                (k, ptr::null())
            };
            let step = if sp.by_month {
                read_months_for(st_ptr, sc, root, key, &q, w, err).map(|o| ok &= o)
            } else {
                read_key(st_ptr, sc, root, key, &q, w, err)
            };
            if let Err(s) = step {
                pg_pfree(ak_p);
                return Err(s);
            }
        }
        pg_pfree(ak_p);
        Ok(ok && !st.inexact)
    }
}
