use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::host::f1::sift_col_row_key_on;
use crate::host::sys::sift_col_att_leaves;
use crate::pg_prim::CpgCall;
use crate::scope::decl::sift_rs_scope_leaves;
use crate::{
    am::index_options::CSiftColIndexMeta, am::index_options::CSiftColIndexStats,
    am::index_options::CSiftColRel, am::index_options::SIFT_COL_MAX_LANES,
    am::index_options::SIFT_COL_PRESENT_ALL, am::index_options::SIFT_COL_PRESENT_NULLABLE,
    am::index_options::sift_col_building,
};
use crate::{
    am::predicate_values::alloc_arr, am::predicate_values::build_rel_with_rs,
    am::predicate_values::sift_r3_rel_desc_attname,
};
use crate::{
    am::relation_access::ACCESS_SHARE_LOCK, am::relation_access::cm_col_ops,
    am::relation_access::cm_op, am::relation_access::cm_opt_str_raw,
    am::relation_access::cm_pstrdup, am::relation_access::cm_q, am::relation_access::cm_rel_info,
    am::relation_access::sift_cpg_mcxt_create, am::relation_access::sift_cpg_mcxt_current,
    am::relation_access::sift_cpg_mcxt_switch, am::relation_access::sift_cpg_pfree,
    am::relation_access::sift_cpg_rel_close, am::relation_access::sift_cpg_rel_oid,
    am::relation_access::sift_r3_raise_err_try,
};
use crate::{
    host::agg::sift_rs_col_att_arr_mode, host::agg::sift_rs_col_eval_att_leaves,
    host::agg::sift_rs_col_paths_unresolved, host::agg::sift_rs_col_rekey_matches_any,
    host::agg::sift_rs_col_track_ctid,
};
use crate::{
    host::sys::sift_col_present_attrs, host::sys::sift_col_shred_drop_present,
    host::sys::sift_col_shred_keeps_image, host::sys::sift_col_shred_leaf,
    host::sys::sift_col_shred_nleaves, host::sys::sift_col_shred_set_base,
};
use crate::{host::table::sift_rs_col_am_return_walk, host::table::sift_rs_col_option_error};
use crate::{host::table::sift_rs_cschema_create, host::types::SiftColSchema};
use sift_abi::pg::{JSONBOID, NAMEOID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::abi::SiftColDef as ApiColDef;

unsafe fn raise_jsonb_needs_paths(att_name: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    let nm = unsafe { core::ffi::CStr::from_ptr(att_name) }.to_string_lossy();
    let msg = std::ffi::CString::new(std::format!(
        "the jsonb column \"{nm}\" of a sift_col index needs paths"
    ))
    .unwrap();
    let hint = std::ffi::CString::new(std::format!(
        "Declare them with the paths option: WITH (paths = '{nm}.* float4'), or REINDEX to read them from the documents."
    ))
    .unwrap();
    unsafe { sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), hint.as_ptr(), err) }
}

pub(super) unsafe fn build_rel_with_inner(
    index: *mut c_void,
    mcxt: *mut c_void,
    present: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftColRel, SiftStatus> {
    let r_ptr: *mut CSiftColRel = unsafe { alloc_arr(mcxt, 1, true, err) }?;
    let r = unsafe { &mut *r_ptr };
    let info = unsafe { cm_rel_info(index) };
    let desc = info.p[1];
    let natts = info.i[0] as c_int;
    let ops = unsafe { crate::common::col_ops_for_index(index, err) }?;
    let mut oq = CpgCall::default();
    oq.p[0] = ops as *mut c_void;
    unsafe { cm_q(4, &mut oq) };
    let infer_paths = oq.b[2];

    let mut mlc = CpgCall::default().i(0, 16).p(0, ops as *mut c_void);
    let st = unsafe { cm_op(11, &mut mlc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let max_leaves = mlc.i[1] as c_int;
    let defs: *mut SiftColDef = unsafe { alloc_arr(mcxt, max_leaves as usize, true, err) }?;

    r.hdr_ops = ops;
    r.natts = natts;
    r.nkeyatts = info.i[1] as c_int;
    let slots = (natts + 1) as usize;
    r.attlen = unsafe { alloc_arr(mcxt, slots, false, err) }?;
    r.attbyval = unsafe { alloc_arr(mcxt, slots, false, err) }?;
    r.first = unsafe { alloc_arr(mcxt, slots, false, err) }?;
    r.nleaves = unsafe { alloc_arr(mcxt, slots, false, err) }?;
    r.json = unsafe { alloc_arr(mcxt, slots, true, err) }?;
    r.name = unsafe { alloc_arr(mcxt, slots, true, err) }?;
    r.ret = unsafe { alloc_arr(mcxt, slots, true, err) }?;

    let (paths_raw_p, _) = unsafe { cm_opt_str_raw(index, 0) };
    let paths_raw = if paths_raw_p.is_null() {
        c"".as_ptr()
    } else {
        paths_raw_p
    };
    let paths_unresolved = unsafe { sift_rs_col_paths_unresolved(paths_raw) };
    let mut shred_out = ptr::null_mut();
    let st = unsafe {
        crate::shred::host::col_shred_create_try(mcxt.cast(), index, present, &mut shred_out, err)
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    r.shred = shred_out.cast();

    let (_, arrlen_mode) = unsafe { cm_opt_str_raw(index, 27) };
    let mut n = 0i32;
    for a in 1..=natts {
        let mut aq = CpgCall::default().p(0, desc).i(0, a as i64);
        unsafe { cm_q(20, &mut aq) };
        let att_ptr = aq.p[1];
        let att_name: *const c_char = aq.p[2].cast();
        let atttypid = aq.u[0] as u32;
        let isjson = atttypid == JSONBOID;
        let kshred = if !r.shred.is_null() {
            unsafe { sift_col_shred_nleaves(r.shred.cast(), a) }
        } else {
            0
        };
        let mut lanes = [unsafe { core::mem::MaybeUninit::<SiftColDef>::zeroed().assume_init() };
            SIFT_COL_MAX_LANES];
        let mut k0 = 0i32;
        if !isjson {
            let keeps_img =
                !r.shred.is_null() && unsafe { sift_col_shred_keeps_image(r.shred.cast(), a) };
            let arr_mode = sift_rs_col_att_arr_mode(arrlen_mode as c_int, kshred, keeps_img);
            k0 = unsafe { sift_col_att_leaves(att_ptr, lanes.as_mut_ptr(), arr_mode) };
            if kshred > 0 {
                unsafe { sift_col_shred_set_base(r.shred.cast(), a, k0) };
            }
        }
        let mut k = k0 + kshred;
        let drop_pres = n + k > max_leaves
            && !r.shred.is_null()
            && unsafe { sift_col_shred_drop_present(r.shred.cast(), a) };
        let mut pending = false;
        let mut dropped = false;
        let eval_rc = unsafe {
            sift_rs_col_eval_att_leaves(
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
            )
        };
        if eval_rc == 1 {
            return Err(unsafe { raise_jsonb_needs_paths(att_name, err) });
        }
        if eval_rc == 2 {
            let nm = unsafe { core::ffi::CStr::from_ptr(att_name) }.to_string_lossy();
            let msg = std::ffi::CString::new(std::format!(
                "a sift_col index holds at most {max_leaves} columns"
            ))
            .unwrap();
            let det = std::ffi::CString::new(std::format!(
                "Column \"{nm}\" brings the index to {k} columns and paths."
            ))
            .unwrap();
            let hint = c"Leave out the columns the queries do not read, or create several indexes: the planner picks among them.";
            return Err(unsafe {
                sift_r3_raise_err_try(3, msg.as_ptr(), det.as_ptr(), hint.as_ptr(), err)
            });
        }
        let mut bc = CpgCall::default().i(0, 11).u(0, atttypid as u64);
        let st = unsafe { cm_op(14, &mut bc, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        r.paths_pending |= pending;
        unsafe {
            *r.first.add(a as usize) = n;
            *r.attlen.add(a as usize) = aq.i[1] as i16;
            *r.attbyval.add(a as usize) = aq.b[0];
            *r.json.add(a as usize) = isjson;
            *r.name.add(a as usize) = bc.u[1] as u32 == NAMEOID;
            *r.nleaves.add(a as usize) = k;
        }
        for i in 0..k {
            let d = unsafe { &mut *defs.add((n + i) as usize) };
            if i >= k0 {
                unsafe { sift_col_shred_leaf(r.shred.cast(), a, i - k0, d) };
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
    let mut dlc = CpgCall::default()
        .i(0, 17)
        .p(0, ops as *mut c_void)
        .p(1, index)
        .p(2, r_ptr.cast())
        .p(3, defs.cast())
        .i(1, n as i64)
        .i(2, max_leaves as i64);
    let st = unsafe { cm_op(11, &mut dlc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    n = dlc.i[2] as c_int;

    r.scope_first = n;
    let mut n_after_scope = n;
    let st = unsafe {
        sift_rs_scope_leaves(
            index,
            defs.cast(),
            n,
            max_leaves,
            r.scope_leaf.as_mut_ptr(),
            &mut r.nscope,
            r.scope_cols.as_mut_ptr().cast(),
            &mut n_after_scope,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    n = n_after_scope;

    let (ret_opt_p, _) = unsafe { cm_opt_str_raw(index, 17) };
    let ret_opt = if ret_opt_p.is_null() {
        c"".as_ptr()
    } else {
        ret_opt_p
    };
    let mut rerr: *const c_char = ptr::null();
    let st = unsafe { sift_rs_col_am_return_walk(ret_opt, r_ptr.cast(), desc, &mut rerr, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if !rerr.is_null() {
        return Err(unsafe {
            sift_rs_col_option_error(c"return_columns".as_ptr(), ret_opt, rerr, err)
        });
    }
    let indkeys = info.p[2].cast::<i16>();
    for a in 1..=natts {
        if unsafe { *r.ret.add(a as usize) && *indkeys.add((a - 1) as usize) == 0 } {
            let nm = unsafe { core::ffi::CStr::from_ptr(sift_r3_rel_desc_attname(desc, a)) }
                .to_string_lossy();
            let why =
                std::ffi::CString::new(std::format!("\"{nm}\" is an expression, not a column"))
                    .unwrap();
            return Err(unsafe {
                sift_rs_col_option_error(c"return_columns".as_ptr(), ret_opt, why.as_ptr(), err)
            });
        }
    }
    if n == 0 {
        return Err(unsafe { raise_jsonb_needs_paths(sift_r3_rel_desc_attname(desc, 1), err) });
    }

    let schema = unsafe { sift_rs_cschema_create(mcxt.cast(), defs.cast::<ApiColDef>(), n, err) };
    if schema.is_null() {
        return Err(SiftStatus::from_u32(unsafe { (*err).status }));
    }
    r.schema = schema;

    let names: *mut *mut c_char = unsafe { alloc_arr(mcxt, n as usize, false, err) }?;
    for i in 0..n as usize {
        let d = unsafe { &*defs.add(i) };
        let src = if !d.path.is_null() && unsafe { *d.path } != 0 {
            d.path
        } else {
            unsafe { sift_r3_rel_desc_attname(desc, c_int::from(d.attno)) }
        };
        unsafe { *names.add(i) = cm_pstrdup(src, err)? };
    }

    let mut irc = CpgCall::default()
        .i(0, 18)
        .p(0, ops as *mut c_void)
        .p(1, index)
        .p(2, r_ptr.cast())
        .p(3, defs.cast())
        .p(4, names.cast());
    let st = unsafe { cm_op(11, &mut irc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }

    if unsafe { sift_col_row_key_on(index) } {
        let (rk_p, _) = unsafe { cm_opt_str_raw(index, 21) };
        let rk = if rk_p.is_null() {
            c"auto".as_ptr()
        } else {
            rk_p
        };
        let mut id = -1i32;
        for i in 0..n {
            if unsafe {
                core::ffi::CStr::from_ptr(*names.add(i as usize)).to_bytes()
                    == core::ffi::CStr::from_ptr(rk).to_bytes()
            } {
                id = i;
                break;
            }
        }
        if id < 0 {
            let rks = unsafe { core::ffi::CStr::from_ptr(rk) }.to_string_lossy();
            let why =
                std::ffi::CString::new(std::format!("\"{rks}\" is not a column of the index"))
                    .unwrap();
            return Err(unsafe {
                sift_rs_col_option_error(c"track_changes".as_ptr(), rk, why.as_ptr(), err)
            });
        }
        for a in 1..=natts {
            if unsafe { *r.first.add(a as usize) } == id {
                r.rowkey_attno = a;
            }
        }
        r.rowkey = true;
    }

    let (rk_p, _) = unsafe { cm_opt_str_raw(index, 21) };
    let rk = if rk_p.is_null() {
        c"auto".as_ptr()
    } else {
        rk_p
    };
    let tctid = unsafe { sift_rs_col_track_ctid(oq.b[1], rk) };
    r.track = r.rowkey || tctid;
    r.meta = CSiftColIndexMeta {
        indexoid: unsafe { sift_cpg_rel_oid(index) },
        heapoid: info.u[1] as u32,
        valid: false,
        partial: false,
        natts,
        ncols: n,
        cols: unsafe { (*schema).cols }.cast(),
        stats: CSiftColIndexStats::default(),
    };
    for i in 0..n as usize {
        unsafe { sift_cpg_pfree((*names.add(i)).cast()) };
    }
    for i in r.derived_first as usize..n as usize {
        let p = unsafe { (*defs.add(i)).path };
        if !p.is_null() {
            unsafe { sift_cpg_pfree(p as *mut c_void) };
        }
    }
    unsafe {
        sift_cpg_pfree(names.cast());
        sift_cpg_pfree(defs.cast());
    }
    Ok(r_ptr)
}

pub unsafe fn sift_r3_rel_build_with_try(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    present: u32,
    out_rel: *mut *mut c_void,
    out_hash: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { build_rel_with_rs(index, mcxt.cast(), present, err) } {
        Ok(r) => {
            unsafe {
                *out_rel = r.cast();
                *out_hash = (*(*r).schema).hash;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub unsafe fn sift_r3_rel_stored_layout_try(
    index: *mut c_void,
    rel: *mut c_void,
    out_stored: *mut bool,
    out_hash: *mut u32,
    out_flags: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsafe { sift_cpg_rel_oid(index) == sift_col_building } {
        unsafe { *out_stored = false };
        return SiftStatus::Ok;
    }
    let ops = unsafe { (*(rel.cast::<CSiftColRel>())).hdr_ops };
    let mut c = CpgCall::default()
        .i(0, 19)
        .p(0, ops as *mut c_void)
        .p(1, index);
    let st = unsafe { cm_op(11, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_stored = c.b[0];
            *out_hash = c.u[0] as u32;
            *out_flags = c.u[1] as u32;
        }
    }
    st
}

pub unsafe fn sift_r3_rel_set_status_flags(rel: *mut c_void, stale: bool, out_flag: bool) {
    let r = unsafe { &mut *(rel.cast::<CSiftColRel>()) };
    r.stale = stale;
    r.out = out_flag;
}

pub unsafe fn sift_r3_rel_rekey_run_try(
    index: *mut c_void,
    attno: c_int,
    from: *const c_char,
    to: *const c_char,
    out_rekeyed: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cx = ptr::null_mut();
    let st = unsafe {
        sift_cpg_mcxt_create(
            sift_cpg_mcxt_current(),
            c"sift col rekey".as_ptr(),
            true,
            &mut cx,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let ops = match unsafe { cm_col_ops(index, err) } {
        Ok(o) => o,
        Err(st) => {
            unsafe {
                let mut deb = SiftErrBuf::default();
                let _ = crate::pg_prim::sift_host_pg_mcxt_delete(cx.cast(), &mut deb);
            }
            return st;
        }
    };
    let mut slc = CpgCall::default()
        .i(0, 19)
        .p(0, ops as *mut c_void)
        .p(1, index);
    let st = unsafe { cm_op(11, &mut slc, err) };
    if st != SiftStatus::Ok {
        unsafe {
            let mut deb = SiftErrBuf::default();
            let _ = crate::pg_prim::sift_host_pg_mcxt_delete(cx.cast(), &mut deb);
        }
        return st;
    }
    let mut rekeyed = true;
    let mut run_st = SiftStatus::Ok;
    if slc.b[0] {
        let hash = slc.u[0] as u32;
        let layouts = [
            unsafe { sift_col_present_attrs(index, SIFT_COL_PRESENT_NULLABLE) },
            0u32,
            unsafe { sift_col_present_attrs(index, SIFT_COL_PRESENT_ALL) },
        ];
        let mut sc = [ptr::null_mut::<SiftColSchema>(); 3];
        for i in 0..3 {
            match unsafe { build_rel_with_rs(index, cx, layouts[i], err) } {
                Ok(r) => sc[i] = unsafe { (*r).schema },
                Err(s) => {
                    run_st = s;
                    break;
                }
            }
        }
        if run_st == SiftStatus::Ok
            && !sift_rs_col_rekey_matches_any(
                unsafe { (*sc[0]).hash },
                unsafe { (*sc[1]).hash },
                unsafe { (*sc[2]).hash },
                hash,
            )
        {
            let old = unsafe { sift_cpg_mcxt_switch(cx) };
            rekeyed = false;
            for s_ptr in sc {
                let mut rc = CpgCall::default()
                    .i(0, 20)
                    .p(0, ops as *mut c_void)
                    .p(1, index)
                    .p(2, s_ptr.cast())
                    .u(0, hash as u64)
                    .i(1, attno as i64)
                    .p(3, from as *mut c_void)
                    .p(4, to as *mut c_void);
                let st = unsafe { cm_op(11, &mut rc, err) };
                if st != SiftStatus::Ok {
                    run_st = st;
                    break;
                }
                if rc.b[0] {
                    rekeyed = true;
                    break;
                }
            }
            unsafe { sift_cpg_mcxt_switch(old) };
        }
    }
    unsafe {
        let mut deb = SiftErrBuf::default();
        let _ = crate::pg_prim::sift_host_pg_mcxt_delete(cx.cast(), &mut deb);
    }
    if run_st != SiftStatus::Ok {
        return run_st;
    }
    let mut inv = CpgCall::default().i(0, 9).p(0, index);
    let st = unsafe { cm_op(15, &mut inv, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_rekeyed = rekeyed };
    }
    st
}

pub unsafe fn sift_r3_rel_oid_format_try(
    indexoid: u32,
    serving: bool,
    out_major: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut amc = CpgCall::default().i(0, 11).u(0, indexoid as u64);
    crate::try_status!(unsafe { cm_op(17, &mut amc, err) });
    let col_am = unsafe { crate::am::tramps::sift_col_am_oid() };
    let mut maj = 0u16;
    if amc.u[1] as u32 != col_am {
        let mut fc = CpgCall::default();
        fc.i[0] = 13;
        crate::try_status!(unsafe { cm_op(15, &mut fc, err) });
    } else {
        let mut oc = CpgCall::default()
            .i(0, 15)
            .u(0, indexoid as u64)
            .i(1, ACCESS_SHARE_LOCK as i64);
        crate::try_status!(unsafe { cm_op(12, &mut oc, err) });
        if !oc.p[1].is_null() {
            let idx = oc.p[1];
            let info = unsafe { cm_rel_info(idx) };
            let skip = serving
                && (info.b[3]
                    || !info.b[1]
                    || unsafe { crate::host::agg::sift_index_quarantined(idx) });
            if !skip {
                match unsafe { cm_col_ops(idx, err) } {
                    Ok(ops) => {
                        let mut oq = CpgCall::default();
                        oq.p[0] = ops as *mut c_void;
                        unsafe { cm_q(4, &mut oq) };
                        maj = oq.u[0] as u16;
                    }
                    Err(s) => {
                        unsafe { sift_cpg_rel_close(idx, ACCESS_SHARE_LOCK) };
                        return s;
                    }
                }
            }
            unsafe { sift_cpg_rel_close(idx, ACCESS_SHARE_LOCK) };
        }
    }
    unsafe { *out_major = maj };
    SiftStatus::Ok
}

pub unsafe fn sift_r3_rel_create_plan_memo_try(
    out_cx: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 10).b(0, false);
    let st = unsafe { cm_op(15, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_cx = c.p[0].cast() };
    }
    st
}

pub unsafe fn sift_r3_rel_create_cache_memo_try(
    out_cx: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 10).b(0, true);
    let st = unsafe { cm_op(15, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_cx = c.p[0].cast() };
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
    let mut c = CpgCall::default();
    unsafe { cm_q(9, &mut c) };
    unsafe {
        *inval_out = c.u[0];
        *cid_out = c.u[1] as u32;
        *xmin_out = c.u[2] as u32;
        *xmax_out = c.u[3] as u32;
        *xcnt_out = c.u[4] as u32;
    }
}

pub unsafe fn sift_r3_rel_private_try(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    out_rel: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { crate::host::table::sift_rs_col_build_rel(index, mcxt, out_rel, err) };
    #[cfg(feature = "testing")]
    if st == SiftStatus::Ok {
        unsafe { crate::pg_prim::sift_col_test_inval(index) };
    }
    st
}
