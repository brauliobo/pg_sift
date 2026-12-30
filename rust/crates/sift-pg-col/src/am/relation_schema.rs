use crate::am::index_options::{
    CSiftColIndexMeta, CSiftColIndexStats, CSiftColRel, SIFT_COL_MAX_LANES, SIFT_COL_PRESENT_ALL,
    SIFT_COL_PRESENT_NULLABLE, sift_col_building,
};
use crate::am::predicate_values::{alloc_arr, build_rel_with_rs, sift_r3_rel_desc_attname};
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, attribute_info, cm_col_ops, cm_opt_str_raw, cm_pstrdup, cm_rel_info,
    sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_pfree,
    sift_cpg_rel_close, sift_cpg_rel_oid, sift_r3_raise_err_try,
};
use crate::host::agg::{
    sift_rs_col_paths_unresolved, sift_rs_col_rekey_matches_any, sift_rs_col_track_ctid,
};
use crate::host::f1::sift_col_row_key_on;
use crate::host::sys::{
    sift_col_att_leaves, sift_col_present_attrs, sift_col_shred_drop_present,
    sift_col_shred_keeps_image, sift_col_shred_leaf, sift_col_shred_nleaves,
    sift_col_shred_set_base,
};
use crate::host::table::{
    sift_rs_col_am_return_walk, sift_rs_col_option_error, sift_rs_cschema_create,
};
use crate::host::types::SiftColSchema;
use crate::leaves::access;
use crate::scope::decl::sift_rs_scope_leaves;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{JSONBOID, NAMEOID};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_core::abi::SiftColDef;
unsafe fn raise_jsonb_needs_paths(att_name: *const c_char) -> Result<(), SiftError> {
    unsafe {
        let nm = sift_pg_base::cstr::cstr_lossy(att_name);
        let msg = std::ffi::CString::new(format!(
            "the jsonb column \"{nm}\" of a sift_col index needs paths"
        ))
        .unwrap();
        let hint = std::ffi::CString::new(format!(
            "Declare them with the paths option: WITH (paths = '{nm}.* float4'), or REINDEX to read them from the documents."
        ))
        .unwrap();
        host_result!(sift_r3_raise_err_try(
            1,
            msg.as_ptr(),
            ptr::null(),
            hint.as_ptr()
        ))
    }
}
unsafe fn alloc_res<T>(mcxt: *mut HostMemCtx, n: usize, zero: bool) -> Result<*mut T, SiftError> {
    let mut eb = SiftErrBuf::default();
    unsafe { alloc_arr(mcxt.cast(), n, zero, &mut eb) }
        .map_err(|st| SiftError::from_err_buf(st, &eb))
}
pub(super) unsafe fn build_rel_with_inner(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    present: u32,
) -> Result<*mut CSiftColRel, SiftError> {
    unsafe {
        let r_ptr: *mut CSiftColRel = alloc_res(mcxt, 1, true)?;
        let r = &mut *r_ptr;
        let info = cm_rel_info(index);
        let (desc, natts) = (info.desc, info.natts as c_int);
        let mut eb = SiftErrBuf::default();
        let ops = crate::common::col_ops_for_index(index, &mut eb)
            .map_err(|st| SiftError::from_err_buf(st, &eb))?;
        let format_flags = access::sift_cm_format_flags(ops.cast_mut());
        let infer_paths = format_flags.infer_paths;
        let max_leaves = host_out(0i64, |o, eb| {
            access::sift_cm_max_leaves(ops.cast_mut(), o, eb)
        })? as c_int;
        let defs: *mut SiftColDef = alloc_res(mcxt, max_leaves as usize, true)?;
        r.hdr_ops = ops;
        r.natts = natts;
        r.nkeyatts = info.nkeys as c_int;
        let slots = (natts + 1) as usize;
        r.attlen = alloc_res(mcxt, slots, false)?;
        r.attbyval = alloc_res(mcxt, slots, false)?;
        r.first = alloc_res(mcxt, slots, false)?;
        r.nleaves = alloc_res(mcxt, slots, false)?;
        r.json = alloc_res(mcxt, slots, true)?;
        r.name = alloc_res(mcxt, slots, true)?;
        r.ret = alloc_res(mcxt, slots, true)?;
        let (paths_raw_p, _) = cm_opt_str_raw(index, 0);
        let paths_raw = if paths_raw_p.is_null() {
            c"".as_ptr()
        } else {
            paths_raw_p
        };
        let paths_unresolved = sift_rs_col_paths_unresolved(paths_raw);
        let shred_out = host_out(ptr::null_mut(), |o, eb| {
            crate::shred::host::col_shred_create_try(mcxt, index.cast(), present, o, eb)
        })?;
        r.shred = shred_out.cast();
        let (_, arrlen_mode) = cm_opt_str_raw(index, 27);
        let mut n = 0i32;
        for a in 1..=natts {
            let aq = attribute_info(desc, a as i16);
            let (att_ptr, att_name, atttypid) = (aq.raw, aq.name, aq.type_oid);
            let isjson = atttypid == JSONBOID;
            let kshred = if !r.shred.is_null() {
                sift_col_shred_nleaves(r.shred.cast(), a)
            } else {
                0
            };
            let mut lanes = [SiftColDef::default(); SIFT_COL_MAX_LANES];
            let mut k0 = 0i32;
            if !isjson {
                let keeps_img = !r.shred.is_null() && sift_col_shred_keeps_image(r.shred.cast(), a);
                let arr_mode = sift_col_am::am_orch::att_array_lane_mode(
                    arrlen_mode as c_int,
                    kshred,
                    keeps_img,
                );
                k0 = sift_col_att_leaves(att_ptr.cast(), lanes.as_mut_ptr(), arr_mode);
                if kshred > 0 {
                    sift_col_shred_set_base(r.shred.cast(), a, k0);
                }
            }
            let k = k0 + kshred;
            let drop_pres = n + k > max_leaves
                && !r.shred.is_null()
                && sift_col_shred_drop_present(r.shred.cast(), a);
            let (k, pending) = match sift_col_am::am_orch::evaluate_rel_att_leaves(
                isjson,
                k,
                infer_paths,
                paths_unresolved,
                n,
                max_leaves,
                drop_pres,
            ) {
                sift_col_am::am_orch::RelAttLeafOutcome::Ok {
                    final_k,
                    paths_pending,
                    ..
                } => (final_k, paths_pending),
                sift_col_am::am_orch::RelAttLeafOutcome::NeedJsonbPaths => {
                    return raise_jsonb_needs_paths(att_name).map(|()| ptr::null_mut());
                }
                sift_col_am::am_orch::RelAttLeafOutcome::TooManyCols { total } => {
                    let nm = sift_pg_base::cstr::cstr_lossy(att_name);
                    let msg = std::ffi::CString::new(format!(
                        "a sift_col index holds at most {max_leaves} columns"
                    ))
                    .unwrap();
                    let det = std::ffi::CString::new(format!(
                        "Column \"{nm}\" brings the index to {total} columns and paths."
                    ))
                    .unwrap();
                    let hint = c"Leave out the columns the queries do not read, or create several indexes: the planner picks among them.";
                    return host_result!(sift_r3_raise_err_try(
                        3,
                        msg.as_ptr(),
                        det.as_ptr(),
                        hint.as_ptr()
                    ))
                    .map(|()| ptr::null_mut());
                }
            };
            let bc = host_out(0u64, |o, eb| {
                access::sift_cm_base_type(u64::from(atttypid), o, eb)
            })?;
            r.paths_pending |= pending;
            *r.first.add(a as usize) = n;
            *r.attlen.add(a as usize) = aq.len;
            *r.attbyval.add(a as usize) = aq.by_value;
            *r.json.add(a as usize) = isjson;
            *r.name.add(a as usize) = bc as u32 == NAMEOID;
            *r.nleaves.add(a as usize) = k;
            for i in 0..k {
                let d = &mut *defs.add((n + i) as usize);
                if i >= k0 {
                    sift_col_shred_leaf(r.shred.cast(), a, i - k0, d);
                } else {
                    *d = lanes[i as usize];
                }
                d.id = (n + i) as i16;
                d.attno = a as i16;
                d.name = att_name;
                d.parent = if d.parent < 0 {
                    -1
                } else {
                    (n + i32::from(d.parent)) as i16
                };
            }
            n += k;
        }
        r.derived_first = n;
        let mut dlc_res = i64::from(max_leaves);
        host_result!(access::sift_cm_derived_leaves(
            ops.cast_mut(),
            index.cast(),
            r_ptr.cast(),
            defs.cast(),
            i64::from(n),
            &mut dlc_res,
        ))?;
        n = dlc_res as c_int;
        r.scope_first = n;
        let (nsp, n_after_scope) = sift_rs_scope_leaves(
            index,
            defs.cast(),
            n,
            max_leaves,
            r.scope_leaf.as_mut_ptr(),
            r.scope_cols.as_mut_ptr().cast(),
        )?;
        r.nscope = nsp;
        n = n_after_scope;
        let (ret_opt_p, _) = cm_opt_str_raw(index, 17);
        let ret_opt = if ret_opt_p.is_null() {
            c"".as_ptr()
        } else {
            ret_opt_p
        };
        let rerr = host_out(ptr::null(), |o, eb| {
            sift_rs_col_am_return_walk(ret_opt, r_ptr.cast(), desc.cast(), o, eb)
        })?;
        if !rerr.is_null() {
            host_result!(sift_rs_col_option_error(
                c"return_columns".as_ptr(),
                ret_opt,
                rerr
            ))?;
        }
        for a in 1..=natts {
            if *r.ret.add(a as usize) && *info.keys.add((a - 1) as usize) == 0 {
                let nm = sift_pg_base::cstr::cstr_lossy(sift_r3_rel_desc_attname(desc, a));
                let why =
                    std::ffi::CString::new(format!("\"{nm}\" is an expression, not a column"))
                        .unwrap();
                host_result!(sift_rs_col_option_error(
                    c"return_columns".as_ptr(),
                    ret_opt,
                    why.as_ptr()
                ))?;
            }
        }
        if n == 0 {
            raise_jsonb_needs_paths(sift_r3_rel_desc_attname(desc, 1))?;
        }
        let schema = sift_rs_cschema_create(mcxt, defs, n, &mut eb);
        if schema.is_null() {
            return Err(SiftError::from_err_buf(
                SiftStatus::from_u32(eb.status),
                &eb,
            ));
        }
        r.schema = schema;
        let names: *mut *mut c_char = alloc_res(mcxt, n as usize, false)?;
        for (i, d) in sift_pg_base::guard::opt_slice(defs, n.max(0) as usize)
            .iter()
            .enumerate()
        {
            let src = if !d.path.is_null() && *d.path != 0 {
                d.path
            } else {
                sift_r3_rel_desc_attname(desc, c_int::from(d.attno))
            };
            *names.add(i) =
                cm_pstrdup(src, &mut eb).map_err(|s| SiftError::from_err_buf(s, &eb))?;
        }
        host_result!(access::sift_cm_init_relation(
            ops.cast_mut(),
            index.cast(),
            r_ptr.cast(),
            defs.cast(),
            names.cast(),
        ))?;
        if sift_col_row_key_on(index) {
            let (rk_p, _) = cm_opt_str_raw(index, 21);
            let rk = if rk_p.is_null() {
                c"auto".as_ptr()
            } else {
                rk_p
            };
            let rk_b = sift_pg_base::cstr::cstr_bytes(rk);
            let Some(id) =
                (0..n).find(|&i| sift_pg_base::cstr::cstr_bytes(*names.add(i as usize)) == rk_b)
            else {
                let rks = sift_pg_base::cstr::cstr_lossy(rk);
                let why = std::ffi::CString::new(format!("\"{rks}\" is not a column of the index"))
                    .unwrap();
                return host_result!(sift_rs_col_option_error(
                    c"track_changes".as_ptr(),
                    rk,
                    why.as_ptr()
                ))
                .map(|()| ptr::null_mut());
            };
            for a in 1..=natts {
                if *r.first.add(a as usize) == id {
                    r.rowkey_attno = a;
                }
            }
            r.rowkey = true;
        }
        let (rk_p, _) = cm_opt_str_raw(index, 21);
        let rk = if rk_p.is_null() {
            c"auto".as_ptr()
        } else {
            rk_p
        };
        r.track = r.rowkey || sift_rs_col_track_ctid(format_flags.tracks_addresses, rk);
        r.meta = CSiftColIndexMeta {
            indexoid: sift_cpg_rel_oid(index),
            heapoid: info.heap_oid,
            valid: false,
            partial: false,
            natts,
            ncols: n,
            cols: (*schema).cols,
            stats: CSiftColIndexStats::default(),
        };
        for i in 0..n as usize {
            sift_cpg_pfree((*names.add(i)).cast());
        }
        for i in r.derived_first as usize..n as usize {
            let p = (*defs.add(i)).path;
            if !p.is_null() {
                sift_cpg_pfree(p.cast_mut().cast());
            }
        }
        sift_cpg_pfree(names.cast());
        sift_cpg_pfree(defs.cast());
        Ok(r_ptr)
    }
}
pub unsafe fn sift_r3_rel_build_with_try(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    present: u32,
) -> Result<(*mut c_void, u32), SiftError> {
    unsafe {
        let r = build_rel_with_rs(index, mcxt, present)?;
        Ok((r.cast(), (*(*r).schema).hash))
    }
}
pub unsafe fn sift_r3_rel_stored_layout_try(
    index: *mut HostRel,
    rel: *mut CSiftColRel,
) -> Result<(bool, u32, u32), SiftError> {
    unsafe {
        if sift_cpg_rel_oid(index) == sift_col_building {
            return Ok((false, 0, 0));
        }
        let (mut stored, mut hash, mut flags) = (false, 0u32, 0u32);
        host_result!(access::sift_cm_stored_layout(
            (*rel).hdr_ops.cast_mut(),
            index.cast(),
            &mut stored,
            &mut hash,
            &mut flags,
        ))?;
        Ok((stored, hash, flags))
    }
}
pub unsafe fn sift_r3_rel_set_status_flags(rel: *mut CSiftColRel, stale: bool, out_flag: bool) {
    let r = unsafe { &mut *rel };
    r.stale = stale;
    r.out = out_flag;
}
pub unsafe fn sift_r3_rel_rekey_run_try(
    index: *mut HostRel,
    attno: c_int,
    from: *const c_char,
    to: *const c_char,
) -> Result<bool, SiftError> {
    unsafe {
        let cx = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_mcxt_create(
                sift_cpg_mcxt_current(),
                c"sift col rekey".as_ptr(),
                true,
                o,
                eb,
            )
        })?;
        let run = (|| -> Result<bool, SiftError> {
            let mut eb = SiftErrBuf::default();
            let ops = cm_col_ops(index, &mut eb).map_err(|s| SiftError::from_err_buf(s, &eb))?;
            let (mut stored, mut hash, mut flags) = (false, 0u32, 0u32);
            host_result!(access::sift_cm_stored_layout(
                ops.cast_mut(),
                index.cast(),
                &mut stored,
                &mut hash,
                &mut flags,
            ))?;
            if !stored {
                return Ok(true);
            }
            let layouts = [
                sift_col_present_attrs(index.cast(), SIFT_COL_PRESENT_NULLABLE),
                0u32,
                sift_col_present_attrs(index.cast(), SIFT_COL_PRESENT_ALL),
            ];
            let mut sc = [ptr::null_mut::<SiftColSchema>(); 3];
            for i in 0..3 {
                let r = build_rel_with_rs(index, cx, layouts[i])?;
                sc[i] = (*r).schema;
            }
            let h0 = crate::views::ColSchemaView::from_raw(sc[0]).map_or(0, |v| v.raw.hash);
            let h1 = crate::views::ColSchemaView::from_raw(sc[1]).map_or(0, |v| v.raw.hash);
            let h2 = crate::views::ColSchemaView::from_raw(sc[2]).map_or(0, |v| v.raw.hash);
            if sift_rs_col_rekey_matches_any(h0, h1, h2, hash) {
                return Ok(true);
            }
            let old = sift_cpg_mcxt_switch(cx);
            let rekeyed = (|| -> Result<bool, SiftError> {
                for s_ptr in sc {
                    if host_out(false, |o, eb| {
                        access::sift_cm_rekey_layout(
                            ops.cast_mut(),
                            index.cast(),
                            s_ptr.cast(),
                            u64::from(hash),
                            i64::from(attno),
                            from.cast_mut().cast(),
                            to.cast_mut().cast(),
                            o,
                            eb,
                        )
                    })? {
                        return Ok(true);
                    }
                }
                Ok(false)
            })();
            sift_cpg_mcxt_switch(old);
            rekeyed
        })();
        let mut deb = SiftErrBuf::default();
        let _ = crate::pg_prim::sift_host_pg_mcxt_delete(cx, &mut deb);
        let rekeyed = run?;
        host_result!(access::sift_cm_invalidate(index.cast()))?;
        Ok(rekeyed)
    }
}
pub fn sift_r3_rel_oid_format_try(indexoid: u32, serving: bool) -> Result<u16, SiftError> {
    unsafe {
        let (mut b0, mut am) = (false, 0u64);
        host_result!(access::sift_cm_derived_am(
            u64::from(indexoid),
            &mut am,
            &mut b0
        ))?;
        if am as u32 != crate::am::tramps::sift_col_am_oid() {
            host_result!(access::sift_cm_foreign_probe())?;
            return Ok(0);
        }
        let idx = host_out(ptr::null_mut(), |o, eb| {
            access::sift_cm_try_open(u64::from(indexoid), i64::from(ACCESS_SHARE_LOCK), o, eb)
        })?;
        if idx.is_null() {
            return Ok(0);
        }
        let res = (|| -> Result<u16, SiftError> {
            let info = cm_rel_info(idx.cast());
            if !serving {
                host_out(0u16, |o, eb| access::sift_cm_diagnostic_major(idx, o, eb))
            } else if info.partitioned
                || !info.valid
                || crate::host::agg::sift_index_quarantined(idx.cast())
            {
                Ok(0)
            } else {
                let mut eb = SiftErrBuf::default();
                let ops =
                    cm_col_ops(idx.cast(), &mut eb).map_err(|s| SiftError::from_err_buf(s, &eb))?;
                Ok(access::sift_cm_format_flags(ops.cast_mut()).major as u16)
            }
        })();
        sift_cpg_rel_close(idx.cast(), ACCESS_SHARE_LOCK);
        res
    }
}
pub fn sift_r3_rel_create_plan_memo_try() -> Result<*mut HostMemCtx, SiftError> {
    host_out(ptr::null_mut(), |o, eb| {
        // SAFETY: `sift_cm_memo_context` allocates a fresh PG memory context.
        unsafe { access::sift_cm_memo_context(false, o, eb) }
    })
    .map(|p| p.cast())
}
pub fn sift_r3_rel_create_cache_memo_try() -> Result<*mut HostMemCtx, SiftError> {
    host_out(ptr::null_mut(), |o, eb| {
        // SAFETY: `sift_cm_memo_context` allocates a fresh PG memory context.
        unsafe { access::sift_cm_memo_context(true, o, eb) }
    })
    .map(|p| p.cast())
}
pub unsafe fn sift_r3_rel_cache_snap_state(
    inval_out: &mut u64,
    cid_out: &mut u32,
    xmin_out: *mut u32,
    xmax_out: *mut u32,
    xcnt_out: *mut u32,
) {
    unsafe {
        let snap = access::sift_cm_snapshot(ptr::null_mut());
        *inval_out = snap.invalidation;
        *cid_out = snap.command as u32;
        *xmin_out = snap.xmin as u32;
        *xmax_out = snap.xmax as u32;
        *xcnt_out = snap.count as u32;
    }
}
pub unsafe fn sift_r3_rel_private_try(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let rel = host_out(ptr::null_mut(), |o, eb| {
            crate::host::table::sift_rs_col_build_rel(index, mcxt, o, eb)
        })?;
        #[cfg(feature = "testing")]
        crate::pg_prim::sift_col_test_inval(index);
        Ok(rel)
    }
}
