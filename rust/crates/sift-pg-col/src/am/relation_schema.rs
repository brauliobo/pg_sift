use crate::am::index_options::{
    CSiftColIndexMeta, CSiftColIndexStats, CSiftColRel, SIFT_COL_MAX_LANES, sift_col_building,
};
use crate::am::predicate_values::{sift_r3_rel_desc_attname, sift_r3_rel_present_layouts_try};
use crate::am::relation_access::{
    attribute_info, cm_col_ops, cm_opt_str_raw, cm_pstrdup, option_text, sift_r3_raise_err_try,
};
use crate::host::agg::{sift_rs_col_rekey_matches_any, sift_rs_col_track_ctid};
use crate::host::f1::sift_col_row_key_on;
use crate::host::sys::{
    sift_col_att_leaves, sift_col_shred_drop_present, sift_col_shred_keeps_image, sift_col_shred_leaf,
    sift_col_shred_nleaves, sift_col_shred_set_base,
};
use crate::host::table::{sift_rs_col_am_return_walk, sift_rs_col_option_error, sift_rs_cschema_create};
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
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
use sift_pg_base::pg::{McxtOps, McxtRef, RelFields};
use sift_pg_core::abi::SiftColDef;
use sift_pg_sys::pg::pfree;
fn raise_jsonb_needs_paths(att_name: &core::ffi::CStr) -> Result<(), SiftError> {
    let nm = att_name.to_string_lossy();
    crate::common::raise_err_with_hint(
        1,
        &format!("the jsonb column \"{nm}\" of a sift_col index needs paths"),
        &format!(
            "Declare them with the paths option: WITH (paths = '{nm}.* float4'), or REINDEX to read them from the documents."
        ),
    )
}
/// An unpublished layout in the caller's memory context.
#[derive(Debug)]
pub struct BuiltRelation<'a>(&'a mut CSiftColRel);

fn build_rel_with_rs<'a>(index: &HostRel, mcxt: McxtRef<'a>, present: u32) -> Result<BuiltRelation<'a>, SiftError> {
    mcxt.switch(|| unsafe {
        let r = &mut *crate::common::palloc_array::<CSiftColRel>(1, true)?;
        let info = crate::am::relation_access::rel_info(index);
        let (desc, natts) = (info.desc, info.natts as c_int);
        let ops = crate::common::col_ops_for_index(index)?;
        let format_flags = access::sift_cm_format_flags(ops.cast_mut());
        let infer_paths = format_flags.infer_paths;
        let max_leaves = host_out(0i64, |o, eb| access::sift_cm_max_leaves(ops.cast_mut(), o, eb))? as c_int;
        let defs: *mut SiftColDef = crate::common::palloc_array(max_leaves as usize, true)?;
        r.hdr_ops = ops;
        r.natts = natts;
        r.nkeyatts = info.nkeys as c_int;
        let slots = (natts + 1) as usize;
        r.attlen = crate::common::palloc_array(slots, true)?;
        r.attbyval = crate::common::palloc_array(slots, true)?;
        r.first = crate::common::palloc_array(slots, true)?;
        r.nleaves = crate::common::palloc_array(slots, true)?;
        r.json = crate::common::palloc_array(slots, true)?;
        r.name = crate::common::palloc_array(slots, true)?;
        r.ret = crate::common::palloc_array(slots, true)?;
        let attlen_s = sift_pg_base::view::counted_mut(r.attlen, slots);
        let attbyval_s = sift_pg_base::view::counted_mut(r.attbyval, slots);
        let first_s = sift_pg_base::view::counted_mut(r.first, slots);
        let nleaves_s = sift_pg_base::view::counted_mut(r.nleaves, slots);
        let json_s = sift_pg_base::view::counted_mut(r.json, slots);
        let name_s = sift_pg_base::view::counted_mut(r.name, slots);
        let defs_s = sift_pg_base::view::counted_mut(defs, max_leaves);
        let paths_unresolved = crate::am::tramps::sift_col_paths_unresolved(index);
        let shred_out = crate::shred::host::col_shred_create_try(mcxt, index, present)?;
        r.shred = shred_out.map_or(ptr::null_mut(), |a| ptr::from_mut(a).cast());
        let (_, arrlen_mode) = cm_opt_str_raw(index, 27);
        let mut n = 0i32;
        for a in 1..=natts {
            let aq = attribute_info(desc, a as i16);
            let (att_ptr, att_name, atttypid) = (aq.raw, aq.name, aq.type_oid);
            let isjson = atttypid == JSONBOID;
            let kshred = if !r.shred.is_null() { sift_col_shred_nleaves(&*r.shred.cast(), a) } else { 0 };
            let mut lanes = [SiftColDef::default(); SIFT_COL_MAX_LANES];
            let mut k0 = 0i32;
            if !isjson {
                let keeps_img = !r.shred.is_null() && sift_col_shred_keeps_image(&*r.shred.cast(), a);
                let arr_mode = sift_col_am::am_orch::att_array_lane_mode(arrlen_mode as c_int, kshred, keeps_img);
                k0 = sift_col_att_leaves(&*att_ptr.cast(), &mut lanes, arr_mode);
                if kshred > 0 {
                    sift_col_shred_set_base(&mut *r.shred.cast(), a, k0);
                }
            }
            let k = k0 + kshred;
            let drop_pres =
                n + k > max_leaves && !r.shred.is_null() && sift_col_shred_drop_present(&mut *r.shred.cast(), a);
            let (k, pending) = match sift_col_am::am_orch::evaluate_rel_att_leaves(
                isjson,
                k,
                infer_paths,
                paths_unresolved,
                n,
                max_leaves,
                drop_pres,
            ) {
                sift_col_am::am_orch::RelAttLeafOutcome::Ok { final_k, paths_pending, .. } => (final_k, paths_pending),
                sift_col_am::am_orch::RelAttLeafOutcome::NeedJsonbPaths => {
                    return raise_jsonb_needs_paths(core::ffi::CStr::from_ptr(att_name)).map(|()| None);
                }
                sift_col_am::am_orch::RelAttLeafOutcome::TooManyCols { total } => {
                    let nm = sift_pg_base::cstr::cstr_lossy(att_name);
                    let msg = sift_pg_base::cstr::cstring_lossy(format!(
                        "a sift_col index holds at most {max_leaves} columns"
                    ));
                    let det = sift_pg_base::cstr::cstring_lossy(format!(
                        "Column \"{nm}\" brings the index to {total} columns and paths."
                    ));
                    let hint = c"Leave out the columns the queries do not read, or create several indexes: the planner picks among them.";
                    return host_result!(sift_r3_raise_err_try(3, msg.as_ptr(), det.as_ptr(), hint.as_ptr()))
                        .map(|()| None);
                }
            };
            let bc = host_out(0u64, |o, eb| access::sift_cm_base_type(u64::from(atttypid), o, eb))?;
            r.paths_pending |= pending;
            first_s[a as usize] = n;
            attlen_s[a as usize] = aq.len;
            attbyval_s[a as usize] = aq.by_value;
            json_s[a as usize] = isjson;
            name_s[a as usize] = bc as u32 == NAMEOID;
            nleaves_s[a as usize] = k;
            for i in 0..k {
                let d = &mut defs_s[(n + i) as usize];
                if i >= k0 {
                    sift_col_shred_leaf(&*r.shred.cast(), a, i - k0, d);
                } else {
                    *d = lanes[i as usize];
                }
                d.id = (n + i) as i16;
                d.attno = a as i16;
                d.set_name(core::ptr::NonNull::new(att_name.cast_mut()));
                d.parent = if d.parent < 0 { -1 } else { (n + i32::from(d.parent)) as i16 };
            }
            n += k;
        }
        r.derived_first = n;
        let mut dlc_res = i64::from(max_leaves);
        host_result!(access::sift_cm_derived_leaves(
            ops.cast_mut(),
            index.as_ptr().cast(),
            ptr::from_mut(r).cast(),
            defs.cast(),
            i64::from(n),
            &mut dlc_res,
        ))?;
        n = dlc_res as c_int;
        r.scope_first = n;
        let (nsp, n_after_scope) = sift_rs_scope_leaves(
            index,
            crate::guard::opt_slice_mut(defs, max_leaves as usize), n, &mut r.scope_leaf, &mut r.scope_cols,
        )?;
        r.nscope = nsp;
        n = n_after_scope;
        let ret_opt = option_text(index, 17).0.unwrap_or(c"").as_ptr();
        let rerr =
            host_out(ptr::null(), |o, eb| sift_rs_col_am_return_walk(ret_opt, ptr::from_mut(r).cast(), desc.cast(), o, eb))?;
        if !rerr.is_null() {
            host_result!(sift_rs_col_option_error(c"return_columns".as_ptr(), ret_opt, rerr))?;
        }
        let ret_s = sift_pg_base::view::slice_i32(r.ret, natts + 1);
        let keys_s = sift_pg_base::view::slice_i32(info.keys, natts);
        for a in 1..=natts {
            if ret_s[a as usize] && keys_s[(a - 1) as usize] == 0 {
                let nm = sift_r3_rel_desc_attname(&*desc,a).to_string_lossy();
                let why = sift_pg_base::cstr::cstring_lossy(format!("\"{nm}\" is an expression, not a column"));
                host_result!(sift_rs_col_option_error(c"return_columns".as_ptr(), ret_opt, why.as_ptr()))?;
            }
        }
        if n == 0 {
            raise_jsonb_needs_paths(sift_r3_rel_desc_attname(&*desc, 1))?;
        }
        let mut eb = SiftErrBuf::default();
        let schema = sift_rs_cschema_create(mcxt.as_ptr(), defs, n, &mut eb);
        if schema.is_null() {
            return Err(sift_pg_base::guard::err_from_buf(SiftStatus::from_u32(eb.status), &eb));
        }
        r.schema = schema;
        let names: *mut *mut c_char = crate::common::palloc_array(n as usize, true)?;
        let names_s = sift_pg_base::view::counted_mut(names, n);
        for (i, d) in sift_pg_base::view::slice_i32(defs, n).iter().enumerate() {
            let src = if let Some(path) = d.path().filter(|p| !p.is_empty()) {
                path
            } else {
                sift_r3_rel_desc_attname(&*desc, c_int::from(d.attno))
            };
            names_s[i] = cm_pstrdup(src)?;
        }
        host_result!(access::sift_cm_init_relation(
            ops.cast_mut(),
            index.as_ptr().cast(),
            ptr::from_mut(r).cast(),
            defs.cast(),
            names.cast(),
        ))?;
        let rk = option_text(index, 21).0.unwrap_or(c"auto");
        if sift_col_row_key_on(index.as_ptr()) {
            let rk_b = rk.to_bytes();
            let Some(id) = (0..n).find(|&i| sift_pg_base::cstr::cstr_bytes(names_s[i as usize]) == rk_b) else {
                let rks = rk.to_string_lossy();
                let why = sift_pg_base::cstr::cstring_lossy(format!("\"{rks}\" is not a column of the index"));
                return host_result!(sift_rs_col_option_error(c"track_changes".as_ptr(), rk.as_ptr(), why.as_ptr()))
                    .map(|()| None);
            };
            for a in 1..=natts {
                if first_s[a as usize] == id {
                    r.rowkey_attno = a;
                }
            }
            r.rowkey = true;
        }
        r.track = r.rowkey || sift_rs_col_track_ctid(format_flags.tracks_addresses, rk);
        r.meta = CSiftColIndexMeta {
            indexoid: index.oid(),
            heapoid: info.heap_oid,
            valid: false,
            partial: false,
            natts,
            ncols: n,
            cols: (*schema).cols_ptr().cast_mut(),
            stats: CSiftColIndexStats::default(),
        };
        for &nm in names_s.iter() {
            pfree(nm.cast());
        }
        for d in &mut sift_pg_base::view::counted_mut(defs, n)[r.derived_first as usize..] {
            if let Some(p) = d.take_path() {
                pfree(p.as_ptr().cast());
            }
        }
        pfree(names.cast());
        pfree(defs.cast());
        Ok(Some(BuiltRelation(r)))
    })?.ok_or_else(|| SiftError::invariant("missing column layout"))
}
/// # Safety
/// The open index must use the column access method.
pub fn sift_r3_rel_build_with_try<'a>(
    index: &HostRel,
    mcxt: McxtRef<'a>,
    present: u32,
) -> Result<(BuiltRelation<'a>, u32), SiftError> {
    let r = build_rel_with_rs(index, mcxt, present)?;
    // SAFETY: a completed layout owns its schema in the same context.
    let hash = unsafe { (*r.0.schema).hash };
    Ok((r, hash))
}
pub fn sift_r3_rel_stored_layout_try(index: &HostRel, rel: &BuiltRelation<'_>) -> Result<(bool, u32, u32), SiftError> {
    unsafe {
        if index.oid() == sift_col_building {
            return Ok((false, 0, 0));
        }
        let (mut stored, mut hash, mut flags) = (false, 0u32, 0u32);
        host_result!(access::sift_cm_stored_layout(
            rel.0.hdr_ops.cast_mut(),
            index.as_ptr().cast(),
            &mut stored,
            &mut hash,
            &mut flags,
        ))?;
        Ok((stored, hash, flags))
    }
}
pub fn sift_r3_rel_set_status_flags(rel: BuiltRelation<'_>, stale: bool, out_flag: bool) -> *mut c_void {
    rel.0.stale = stale;
    rel.0.out = out_flag;
    ptr::from_mut(rel.0).cast()
}
pub fn sift_r3_rel_rekey_run_try(
    index: &HostRel,
    attno: c_int,
    from: &core::ffi::CStr,
    to: &core::ffi::CStr,
) -> Result<bool, SiftError> {
    unsafe {
        let cx = crate::am::relation_access::create_cur_mcxt(c"sift col rekey")?;
        let run = (|| -> Result<bool, SiftError> {
            let ops = cm_col_ops(index)?;
            let (mut stored, mut hash, mut flags) = (false, 0u32, 0u32);
            host_result!(access::sift_cm_stored_layout(
                ops.cast_mut(),
                index.as_ptr().cast(),
                &mut stored,
                &mut hash,
                &mut flags,
            ))?;
            if !stored {
                return Ok(true);
            }
            let layouts = sift_r3_rel_present_layouts_try(index);
            let mut sc = [ptr::null_mut::<SiftColSchema>(); 3];
            for i in 0..3 {
                let r = build_rel_with_rs(index, McxtRef::from_raw(cx), layouts[i])?;
                sc[i] = r.0.schema;
            }
            let [h0, h1, h2] = sc.map(|schema| schema.as_ref().map_or(0, |s| s.hash));
            if sift_rs_col_rekey_matches_any(h0, h1, h2, hash) {
                return Ok(true);
            }
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            for s_ptr in sc {
                if host_out(false, |o, eb| {
                    access::sift_cm_rekey_layout(
                        ops.cast_mut(),
                        index.as_ptr().cast(),
                        s_ptr.cast(),
                        u64::from(hash),
                        i64::from(attno),
                        from.as_ptr().cast_mut().cast(),
                        to.as_ptr().cast_mut().cast(),
                        o,
                        eb,
                    )
                })? {
                    return Ok(true);
                }
            }
            Ok(false)
        })();
        pg_mcxt_delete(cx);
        let rekeyed = run?;
        host_result!(access::sift_cm_invalidate(index.as_ptr().cast()))?;
        Ok(rekeyed)
    }
}
pub fn sift_r3_rel_oid_format_try(indexoid: u32, serving: bool) -> Result<u16, SiftError> {
    unsafe {
        let (mut b0, mut am) = (false, 0u64);
        host_result!(access::sift_cm_derived_am(u64::from(indexoid), &mut am, &mut b0))?;
        if am as u32 != crate::am::tramps::sift_col_am_oid() {
            host_result!(access::sift_cm_foreign_probe())?;
            return Ok(0);
        }
        let Some(idx) = sift_pg_base::pg::OpenRel::<sift_abi::HostRel>::existing(
            indexoid,
            sift_pg_base::pg::LockMode::ACCESS_SHARE,
        )?
        else {
            return Ok(0);
        };
        let info = crate::am::relation_access::cm_rel_info(idx.as_ptr().cast());
        if !serving {
            host_out(0u16, |o, eb| access::sift_cm_diagnostic_major(idx.as_ptr().cast(), o, eb))
        } else if info.partitioned || !info.valid || crate::host::agg::sift_index_quarantined(idx.as_ptr().cast()) {
            Ok(0)
        } else {
            let ops = cm_col_ops(&idx)?;
            Ok(access::sift_cm_format_flags(ops.cast_mut()).major as u16)
        }
    }
}
fn memo_context_try(cache: bool) -> Result<*mut HostMemCtx, SiftError> {
    // SAFETY: `sift_cm_memo_context` allocates a fresh PG memory context.
    host_out(ptr::null_mut(), |o, eb| unsafe { access::sift_cm_memo_context(cache, o, eb) }).map(|p| p.cast())
}
pub fn sift_r3_rel_create_plan_memo_try() -> Result<*mut HostMemCtx, SiftError> {
    memo_context_try(false)
}
pub fn sift_r3_rel_create_cache_memo_try() -> Result<*mut HostMemCtx, SiftError> {
    memo_context_try(true)
}
pub fn sift_r3_rel_cache_snap_state() -> access::CmSnapshot {
    crate::leaves::safe::snapshot(None)
}
/// # Safety
/// The open index must use the column access method.
pub fn sift_r3_rel_private_try(index: &HostRel, mcxt: McxtRef<'_>) -> Result<*mut c_void, SiftError> {
    unsafe {
        let rel = host_out(ptr::null_mut(), |o, eb| crate::host::table::sift_rs_col_build_rel(index, mcxt, o, eb))?;
        #[cfg(feature = "testing")]
        crate::pg_prim::sift_col_test_inval(index);
        Ok(rel)
    }
}
