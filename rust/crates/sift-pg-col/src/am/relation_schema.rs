use crate::am::index_options::{
    CSiftColIndexMeta, CSiftColIndexStats, CSiftColRel, SIFT_COL_MAX_LANES, SIFT_COL_PRESENT_ALL,
    SIFT_COL_PRESENT_NULLABLE, sift_col_building,
};
use crate::am::predicate_values::{alloc_arr, build_rel_with_rs, sift_r3_rel_desc_attname};
use crate::am::relation_access::attribute_info;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, cm_col_ops, cm_opt_str_raw, cm_pstrdup, cm_rel_info, sift_cpg_mcxt_create,
    sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_pfree, sift_cpg_rel_close,
    sift_cpg_rel_oid, sift_r3_raise_err_try,
};
use crate::host::agg::{
    sift_rs_col_att_arr_mode, sift_rs_col_eval_att_leaves, sift_rs_col_paths_unresolved,
    sift_rs_col_rekey_matches_any, sift_rs_col_track_ctid,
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
use sift_pg_core::abi::SiftColDef;
unsafe fn raise_jsonb_needs_paths(att_name: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let nm = core::ffi::CStr::from_ptr(att_name).to_string_lossy();
        let msg = std::ffi::CString::new(std::format!(
            "the jsonb column \"{nm}\" of a sift_col index needs paths"
        ))
        .unwrap();
        let hint = std::ffi::CString::new(std::format!(
        "Declare them with the paths option: WITH (paths = '{nm}.* float4'), or REINDEX to read them from the documents."
    ))
    .unwrap();
        sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), hint.as_ptr(), err)
    }
}
pub(super) unsafe fn build_rel_with_inner(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    present: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftColRel, SiftStatus> {
    unsafe {
        let r_ptr: *mut CSiftColRel = alloc_arr(mcxt.cast(), 1, true, err)?;
        let r = &mut *r_ptr;
        let info = cm_rel_info(index);
        let (desc, natts) = (info.desc, info.natts as c_int);
        let ops = crate::common::col_ops_for_index(index, err)?;
        let format_flags = access::sift_cm_format_flags(ops as *mut c_void);
        let (infer_paths, mut mlc_res) = (format_flags.infer_paths, 0i64);
        let st = access::sift_cm_max_leaves(ops as *mut c_void, &mut mlc_res, err);
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let max_leaves = mlc_res as c_int;
        let defs: *mut SiftColDef = (alloc_arr(mcxt.cast(), max_leaves as usize, true, err))?;
        r.hdr_ops = ops;
        r.natts = natts;
        r.nkeyatts = info.nkeys as c_int;
        let slots = (natts + 1) as usize;
        r.attlen = alloc_arr(mcxt.cast(), slots, false, err)?;
        r.attbyval = alloc_arr(mcxt.cast(), slots, false, err)?;
        r.first = alloc_arr(mcxt.cast(), slots, false, err)?;
        r.nleaves = alloc_arr(mcxt.cast(), slots, false, err)?;
        r.json = alloc_arr(mcxt.cast(), slots, true, err)?;
        r.name = alloc_arr(mcxt.cast(), slots, true, err)?;
        r.ret = alloc_arr(mcxt.cast(), slots, true, err)?;
        let (paths_raw_p, _) = cm_opt_str_raw(index, 0);
        let paths_raw = if paths_raw_p.is_null() {
            c"".as_ptr()
        } else {
            paths_raw_p
        };
        let paths_unresolved = sift_rs_col_paths_unresolved(paths_raw);
        let mut shred_out = ptr::null_mut();
        let st = crate::shred::host::col_shred_create_try(
            mcxt,
            index.cast(),
            present,
            &mut shred_out,
            err,
        );
        if st != SiftStatus::Ok {
            return Err(st);
        }
        r.shred = shred_out.cast();
        let (_, arrlen_mode) = cm_opt_str_raw(index, 27);
        let mut n = 0i32;
        for a in 1..=natts {
            let aq = attribute_info(desc, a as i16);
            let att_ptr = aq.raw;
            let att_name: *const c_char = aq.name;
            let atttypid = aq.type_oid;
            let isjson = atttypid == JSONBOID;
            let kshred = if !r.shred.is_null() {
                sift_col_shred_nleaves(r.shred.cast(), a)
            } else {
                0
            };
            let mut lanes =
                [core::mem::MaybeUninit::<SiftColDef>::zeroed().assume_init(); SIFT_COL_MAX_LANES];
            let mut k0 = 0i32;
            if !isjson {
                let keeps_img = !r.shred.is_null() && sift_col_shred_keeps_image(r.shred.cast(), a);
                let arr_mode = sift_rs_col_att_arr_mode(arrlen_mode as c_int, kshred, keeps_img);
                k0 = sift_col_att_leaves(att_ptr, lanes.as_mut_ptr(), arr_mode);
                if kshred > 0 {
                    sift_col_shred_set_base(r.shred.cast(), a, k0);
                }
            }
            let mut k = k0 + kshred;
            let drop_pres = n + k > max_leaves
                && !r.shred.is_null()
                && sift_col_shred_drop_present(r.shred.cast(), a);
            let (mut pending, mut dropped) = (false, false);
            let eval_rc = sift_rs_col_eval_att_leaves(
                isjson,
                k,
                infer_paths,
                paths_unresolved,
                n,
                max_leaves,
                drop_pres,
                &mut k,
                &mut pending,
                &mut dropped,
            );
            if eval_rc == 1 {
                return Err(raise_jsonb_needs_paths(att_name, err));
            }
            if eval_rc == 2 {
                let nm = core::ffi::CStr::from_ptr(att_name).to_string_lossy();
                let msg = std::ffi::CString::new(std::format!(
                    "a sift_col index holds at most {max_leaves} columns"
                ))
                .unwrap();
                let det = std::ffi::CString::new(std::format!(
                    "Column \"{nm}\" brings the index to {k} columns and paths."
                ))
                .unwrap();
                let hint = c"Leave out the columns the queries do not read, or create several indexes: the planner picks among them.";
                return Err(sift_r3_raise_err_try(
                    3,
                    msg.as_ptr(),
                    det.as_ptr(),
                    hint.as_ptr(),
                    err,
                ));
            }
            let mut bc_res = 0u64;
            let st = access::sift_cm_base_type(atttypid as u64, &mut bc_res, err);
            if st != SiftStatus::Ok {
                return Err(st);
            }
            r.paths_pending |= pending;
            *r.first.add(a as usize) = n;
            *r.attlen.add(a as usize) = aq.len;
            *r.attbyval.add(a as usize) = aq.by_value;
            *r.json.add(a as usize) = isjson;
            *r.name.add(a as usize) = bc_res as u32 == NAMEOID;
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
        let mut dlc_res: i64 = max_leaves as i64;
        let st = access::sift_cm_derived_leaves(
            ops as *mut c_void,
            index.cast(),
            r_ptr.cast(),
            defs.cast(),
            n as i64,
            &mut dlc_res,
            err,
        );
        if st != SiftStatus::Ok {
            return Err(st);
        }
        n = dlc_res as c_int;
        r.scope_first = n;
        let mut n_after_scope = n;
        let st = sift_rs_scope_leaves(
            index,
            defs.cast(),
            n,
            max_leaves,
            r.scope_leaf.as_mut_ptr(),
            &mut r.nscope,
            r.scope_cols.as_mut_ptr().cast(),
            &mut n_after_scope,
            err,
        );
        if st != SiftStatus::Ok {
            return Err(st);
        }
        n = n_after_scope;
        let (ret_opt_p, _) = cm_opt_str_raw(index, 17);
        let ret_opt = if ret_opt_p.is_null() {
            c"".as_ptr()
        } else {
            ret_opt_p
        };
        let mut rerr = ptr::null();
        let st = sift_rs_col_am_return_walk(ret_opt, r_ptr.cast(), desc, &mut rerr, err);
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if !rerr.is_null() {
            return Err(sift_rs_col_option_error(
                c"return_columns".as_ptr(),
                ret_opt,
                rerr,
                err,
            ));
        }
        let indkeys = info.keys;
        for a in 1..=natts {
            if *r.ret.add(a as usize) && *indkeys.add((a - 1) as usize) == 0 {
                let nm =
                    core::ffi::CStr::from_ptr(sift_r3_rel_desc_attname(desc, a)).to_string_lossy();
                let why =
                    std::ffi::CString::new(std::format!("\"{nm}\" is an expression, not a column"))
                        .unwrap();
                return Err(sift_rs_col_option_error(
                    c"return_columns".as_ptr(),
                    ret_opt,
                    why.as_ptr(),
                    err,
                ));
            }
        }
        if n == 0 {
            return Err(raise_jsonb_needs_paths(
                sift_r3_rel_desc_attname(desc, 1),
                err,
            ));
        }
        let schema = sift_rs_cschema_create(mcxt, defs, n, err);
        if schema.is_null() {
            return Err(SiftStatus::from_u32((*err).status));
        }
        r.schema = schema;
        let names: *mut *mut c_char = (alloc_arr(mcxt.cast(), n as usize, false, err))?;
        for (i, d) in (sift_pg_base::guard::opt_slice(defs, n as usize))
            .iter()
            .enumerate()
        {
            let src = if !d.path.is_null() && *d.path != 0 {
                d.path
            } else {
                sift_r3_rel_desc_attname(desc, c_int::from(d.attno))
            };
            *names.add(i) = cm_pstrdup(src, err)?;
        }
        let st = access::sift_cm_init_relation(
            ops as *mut c_void,
            index.cast(),
            r_ptr.cast(),
            defs.cast(),
            names.cast(),
            err,
        );
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if sift_col_row_key_on(index) {
            let (rk_p, _) = cm_opt_str_raw(index, 21);
            let rk = if rk_p.is_null() {
                c"auto".as_ptr()
            } else {
                rk_p
            };
            let mut id = -1i32;
            for i in 0..n {
                if core::ffi::CStr::from_ptr(*names.add(i as usize)).to_bytes()
                    == core::ffi::CStr::from_ptr(rk).to_bytes()
                {
                    id = i;
                    break;
                }
            }
            if id < 0 {
                let rks = core::ffi::CStr::from_ptr(rk).to_string_lossy();
                let why =
                    std::ffi::CString::new(std::format!("\"{rks}\" is not a column of the index"))
                        .unwrap();
                return Err(sift_rs_col_option_error(
                    c"track_changes".as_ptr(),
                    rk,
                    why.as_ptr(),
                    err,
                ));
            }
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
        let tctid = sift_rs_col_track_ctid(format_flags.tracks_addresses, rk);
        r.track = r.rowkey || tctid;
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
                sift_cpg_pfree(p as *mut c_void);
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
    out_rel: *mut *mut c_void,
    out_hash: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        match build_rel_with_rs(index, mcxt, present, err) {
            Ok(r) => {
                *out_rel = r.cast();
                *out_hash = (*(*r).schema).hash;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub unsafe fn sift_r3_rel_stored_layout_try(
    index: *mut HostRel,
    rel: *mut CSiftColRel,
    out_stored: *mut bool,
    out_hash: *mut u32,
    out_flags: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if sift_cpg_rel_oid(index) == sift_col_building {
            *out_stored = false;
            return SiftStatus::Ok;
        }
        let ops = (*rel).hdr_ops;
        access::sift_cm_stored_layout(
            ops as *mut c_void,
            index.cast(),
            out_stored,
            out_hash,
            out_flags,
            err,
        )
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
    out_rekeyed: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut cx = ptr::null_mut();
        let st = sift_cpg_mcxt_create(
            sift_cpg_mcxt_current(),
            c"sift col rekey".as_ptr(),
            true,
            &mut cx,
            err,
        );
        sift_pg_base::try_status!(st);
        let ops = match cm_col_ops(index, err) {
            Ok(o) => o,
            Err(st) => {
                {
                    let mut deb = SiftErrBuf::default();
                    let _ = crate::pg_prim::sift_host_pg_mcxt_delete(cx, &mut deb);
                }
                return st;
            }
        };
        let mut slc_b0: bool = false;
        let (mut slc_u0, mut slc_u1) = (0u32, 0u32);
        let st = access::sift_cm_stored_layout(
            ops as *mut c_void,
            index.cast(),
            &mut slc_b0,
            &mut slc_u0,
            &mut slc_u1,
            err,
        );
        if st != SiftStatus::Ok {
            {
                let mut deb = SiftErrBuf::default();
                let _ = crate::pg_prim::sift_host_pg_mcxt_delete(cx, &mut deb);
            }
            return st;
        }
        let mut rekeyed = true;
        let mut run_st = SiftStatus::Ok;
        if slc_b0 {
            let hash = slc_u0;
            let layouts = [
                sift_col_present_attrs(index.cast(), SIFT_COL_PRESENT_NULLABLE),
                0u32,
                sift_col_present_attrs(index.cast(), SIFT_COL_PRESENT_ALL),
            ];
            let mut sc = [ptr::null_mut::<SiftColSchema>(); 3];
            for i in 0..3 {
                match build_rel_with_rs(index, cx, layouts[i], err) {
                    Ok(r) => sc[i] = (*r).schema,
                    Err(s) => {
                        run_st = s;
                        break;
                    }
                }
            }
            if run_st == SiftStatus::Ok
                && !sift_rs_col_rekey_matches_any((*sc[0]).hash, (*sc[1]).hash, (*sc[2]).hash, hash)
            {
                let old = sift_cpg_mcxt_switch(cx);
                rekeyed = false;
                for s_ptr in sc {
                    let mut rc_res: bool = false;
                    let st = access::sift_cm_rekey_layout(
                        ops as *mut c_void,
                        index.cast(),
                        s_ptr.cast(),
                        hash as u64,
                        attno as i64,
                        from as *mut c_void,
                        to as *mut c_void,
                        &mut rc_res,
                        err,
                    );
                    if st != SiftStatus::Ok {
                        run_st = st;
                        break;
                    }
                    if rc_res {
                        rekeyed = true;
                        break;
                    }
                }
                sift_cpg_mcxt_switch(old);
            }
        }
        {
            let mut deb = SiftErrBuf::default();
            let _ = crate::pg_prim::sift_host_pg_mcxt_delete(cx, &mut deb);
        }
        if run_st != SiftStatus::Ok {
            return run_st;
        }
        let st = access::sift_cm_invalidate(index.cast(), err);
        if st == SiftStatus::Ok {
            *out_rekeyed = rekeyed;
        }
        st
    }
}
pub unsafe fn sift_r3_rel_oid_format_try(
    indexoid: u32,
    serving: bool,
    out_major: &mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut amc_b0: bool = false;
        let mut amc_u1 = 0u64;
        crate::try_status!(access::sift_cm_derived_am(
            indexoid as u64,
            &mut amc_u1,
            &mut amc_b0,
            err
        ));
        let col_am = crate::am::tramps::sift_col_am_oid();
        let mut maj = 0u16;
        if amc_u1 as u32 != col_am {
            crate::try_status!(access::sift_cm_foreign_probe(err));
        } else {
            let mut oc_res = ptr::null_mut();
            crate::try_status!(access::sift_cm_try_open(
                indexoid as u64,
                ACCESS_SHARE_LOCK as i64,
                &mut oc_res,
                err
            ));
            if !oc_res.is_null() {
                let idx = oc_res;
                let info = cm_rel_info(idx.cast());
                let status = if !serving {
                    access::sift_cm_diagnostic_major(idx, &mut maj, err)
                } else if info.partitioned || !info.valid || {
                    crate::host::agg::sift_index_quarantined(idx.cast())
                } {
                    SiftStatus::Ok
                } else {
                    match cm_col_ops(idx.cast(), err) {
                        Ok(ops) => {
                            maj = (access::sift_cm_format_flags(ops as *mut c_void)).major as u16;
                            SiftStatus::Ok
                        }
                        Err(s) => s,
                    }
                };
                sift_cpg_rel_close(idx.cast(), ACCESS_SHARE_LOCK);
                crate::try_status!(status);
            }
        }
        *out_major = maj;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_r3_rel_create_plan_memo_try(
    out_cx: &mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c_res = ptr::null_mut();
    let st = unsafe { access::sift_cm_memo_context(false, &mut c_res, err) };
    if st == SiftStatus::Ok {
        *out_cx = c_res.cast();
    }
    st
}
pub unsafe fn sift_r3_rel_create_cache_memo_try(
    out_cx: &mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c_res = ptr::null_mut();
    let st = unsafe { access::sift_cm_memo_context(true, &mut c_res, err) };
    if st == SiftStatus::Ok {
        *out_cx = c_res.cast();
    }
    st
}
pub unsafe fn sift_r3_rel_cache_snap_state(
    inval_out: *mut u64,
    cid_out: *mut u32,
    xmin_out: *mut u32,
    xmax_out: *mut u32,
    xcnt_out: *mut u32,
) {
    unsafe {
        let c_p0: *mut c_void = ptr::null_mut();
        let c_snapshot = access::sift_cm_snapshot(c_p0);
        *inval_out = c_snapshot.invalidation;
        *cid_out = c_snapshot.command as u32;
        *xmin_out = c_snapshot.xmin as u32;
        *xmax_out = c_snapshot.xmax as u32;
        *xcnt_out = c_snapshot.count as u32;
    }
}
pub unsafe fn sift_r3_rel_private_try(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    out_rel: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::host::table::sift_rs_col_build_rel(index, mcxt, out_rel, err);
        #[cfg(feature = "testing")]
        if st == SiftStatus::Ok {
            crate::pg_prim::sift_col_test_inval(index);
        }
        st
    }
}
