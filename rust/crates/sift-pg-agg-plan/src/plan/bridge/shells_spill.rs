use crate::c::sift_host_free;
use crate::hooks::{
    SiftRsUnResolveLengthLeafArgs, sift_rs_un_resolve_length_leaf, sift_rs_un_select_elems_type,
};
use crate::hooks::{pg_alloc_in, pg_mcxt_delete, pg_mcxt_reset};
use crate::hooks::{sift_agg_elems_leaf, sift_agg_leaf_holds, sift_agg_unnest_group_of};
use crate::plan::abi::star::CSiftStarRow;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::shells::*;
use crate::plan::bridge::support::{
    agg_plan_seed_fields, column_has_array_length, const_fields, err_limit, func_expr_fields,
    list_first, list_len, list_nth, node_kind, sift_bytes_free, sift_rs_owned_drop, var_fields,
};
use crate::plan::join::grace::{
    sift_rs_gjoin_create, sift_rs_gjoin_drop, sift_rs_gjoin_set_has_filter,
};
use crate::plan::star::exec::{sift_rs_star_dim_finish, sift_star_dim_add, sift_star_dim_init};
use crate::plan::star::radix::{CSiftStarRadix, sift_rs_star_radix_get};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
/* ---- Grace Hash Join shells ---- */
pub unsafe fn sift_gjoin_create(
    cx: *mut sift_abi::PgNode,
    jtype: u32,
    hash_mem_bytes: u64,
    est_build_bytes: u64,
) -> Result<*mut CSiftGraceJoin, SiftError> {
    let j = pg_alloc_in(cx.cast(), size_of::<CSiftGraceJoin>(), true)?.cast::<CSiftGraceJoin>();
    let rs = sift_rs_gjoin_create(cx.cast(), jtype, hash_mem_bytes, est_build_bytes);
    let mut owned = 0;
    let drop_fn = sift_rs_gjoin_drop as *mut sift_abi::PgNode;
    planner::call_host(|e| unsafe {
        planner::sift_pg_plan_rs_own(cx, rs.cast(), drop_fn, &raw mut owned, e)
    })?;
    unsafe {
        let j = &mut *j;
        j.rs = rs;
        j.owned = crate::pg::node_ptr(owned).cast();
    }
    Ok(j)
}
pub unsafe fn sift_gjoin_set_filter(
    j: *mut CSiftGraceJoin,
    fn_cb: *const sift_abi::PgNode,
    ctx: *mut sift_abi::PgNode,
) {
    unsafe {
        let j = &mut *j;
        j.match_fn = fn_cb.cast();
        j.match_ctx = ctx.cast();
        sift_rs_gjoin_set_has_filter(&mut *j.rs, !fn_cb.is_null());
    }
}
pub unsafe fn sift_gjoin_free(j: *mut CSiftGraceJoin) {
    if j.is_null() {
        return;
    }
    unsafe {
        let owned = (&*j).owned;
        sift_rs_owned_drop(owned.cast());
        let join = &mut *j;
        join.rs = ptr::null_mut();
        join.owned = ptr::null_mut();
        sift_host_free(j);
    }
}
/* ---- Star Radix Store shells ---- */
pub unsafe fn sift_star_radix_new(
    cx: *mut sift_abi::PgNode,
) -> Result<*mut CSiftStarRadix, SiftError> {
    let rx = pg_alloc_in(cx.cast(), size_of::<CSiftStarRadix>(), true)?.cast::<CSiftStarRadix>();
    unsafe {
        let radix = &mut *rx;
        radix.cx = cx.cast();
        radix.nparts = 1;
    }
    Ok(rx)
}
pub unsafe fn sift_star_radix_free(rx: *mut CSiftStarRadix) {
    if rx.is_null() {
        return;
    }
    unsafe {
        let radix = &mut *rx;
        for spill in [radix.parts, radix.nulls] {
            if !spill.is_null() {
                spill_free(spill.cast());
            }
        }
        sift_pg_base::guard::free_opt(radix.scan_buf);
        if !radix.pend_cx.is_null() {
            pg_mcxt_delete(radix.pend_cx);
        }
        sift_bytes_free((&raw mut radix.rec).cast());
        sift_host_free(rx);
    }
}

pub unsafe fn sift_star_radix_stream_nulls(
    rx: *mut CSiftStarRadix,
    sh: *const CSiftStarShape,
    d: c_int,
    emit: *const sift_abi::PgNode,
    ctx: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    unsafe {
        let radix = &*rx;
        let cx =
            planner::mem_allocset_create(radix.cx.cast(), c"sift agg star NULL keys".as_ptr())?;
        let outer = sift_pg_base::pg::mcxt_current();
        let nulls = radix.nulls;
        let res = (|| -> Result<(), SiftError> {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
            spill_rewind(nulls.cast(), 0)?;
            let mut batch: CSiftStarDim = FromZeros::new_zeroed();
            let mut row: CSiftStarRow = FromZeros::new_zeroed();
            sift_star_dim_init(&mut batch, sh);
            loop {
                let more = sift_rs_star_radix_get(rx, nulls.cast(), 0, sh, &mut row)?;
                if more && sift_star_dim_add(&mut batch, &row) {
                    continue;
                }
                host_result!(sift_rs_star_dim_finish(&mut batch))?;
                {
                    let _outer = sift_pg_base::pg::PgMcxtGuard::switch(outer);
                    crate::guard::call_host(|e| {
                        planner::sift_pg_plan_sift_star_unmatched_fn(
                            emit.cast_mut(),
                            ctx,
                            (&raw mut batch).cast(),
                            i64::from(d),
                            e,
                        )
                    })?;
                }
                pg_mcxt_reset(cx.cast());
                sift_star_dim_init(&mut batch, sh);
                if more && !sift_star_dim_add(&mut batch, &row) {
                    return Err(err_limit(
                        "a row of a dimension of the star join does not fit one allocation",
                        "Run the statement with sift.enable_agg = off.",
                    ));
                }
                if !more {
                    break;
                }
            }
            Ok(())
        })();
        pg_mcxt_delete(cx.cast());
        res
    }
}
/* ---- jsonb_array_elements_text & array length AST helpers ---- */
pub unsafe fn sift_agg_elems_rte(
    rtf: *const c_void,
    v: *const c_void,
    out: *mut CSiftAggElemRte,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_global::call(|eb| {
            let (mut n1, mut v0) = (0, 0);
            let st = planner::sift_pg_plan_agg_unnest_array_rte(
                v as *mut sift_abi::PgNode,
                out.cast(),
                rtf as *mut sift_abi::PgNode,
                &raw mut n1,
                &raw mut v0,
                eb,
            );
            if st.is_ok() {
                (&mut *out).r#fn = SAGG_E_ELEMS_TEXT;
                ok = v0 as u32 == JSONBOID && n1 == 1;
            }
            st
        });
    }
    ok
}
pub unsafe fn sift_agg_elems_seed(
    r: *const CSiftAggLeaves,
    e: *mut CSiftAggXElem,
    key: *const c_char,
    att: c_int,
    names: *mut *mut c_void,
) -> bool {
    unsafe {
        let mut ok = false;
        crate::plan::bridge::support::pg_call(|| {
            let leaves = &*r;
            let index = att as usize;
            if !crate::guard::opt_slice(leaves.json, index + 1)[index] {
                return Ok(());
            }
            let gl = sift_agg_unnest_group_of(r, att, key);
            let elem = &mut *e;
            elem.group_leaf = gl;
            if gl < 0 {
                return Ok(());
            }
            let cl = sift_agg_elems_leaf(r, att, gl);
            elem.col_leaf[0] = cl;
            if cl < 0 {
                return Ok(());
            }
            let schema = &*leaves.schema;
            let col_ptr = schema
                .cols
                .cast::<sift_pg_base::abi::SiftColDef>()
                .add(cl as usize);
            let typ = sift_rs_un_select_elems_type(
                elem.r#fn,
                sift_agg_leaf_holds(TEXTOID, -1, col_ptr.cast()),
                sift_agg_leaf_holds(INT2OID, -1, col_ptr.cast()),
                sift_agg_leaf_holds(INT4OID, -1, col_ptr.cast()),
                sift_agg_leaf_holds(INT8OID, -1, col_ptr.cast()),
            );
            elem.col_type[0] = typ;
            if typ == 0 {
                return Ok(());
            }
            let a = planner::lappend_str(ptr::null_mut(), c"value".as_ptr())?;
            elem.ncols = 1;
            *names = a.cast();
            ok = true;
            Ok(())
        });
        ok
    }
}
fn length_lane(funcid: u32, args: *const sift_abi::PgNode) -> c_int {
    if funcid == F_CARDINALITY {
        return 1;
    }
    if funcid == F_ARRAY_LENGTH && list_len(args) >= 2 {
        let dim = list_nth(args, 1);
        if node_kind(dim) == 2 {
            let mut c = [0u64; 4];
            let _ = const_fields(dim, c.as_mut_ptr().cast());
            if c[0] == 0 && (c[3] as i64) == 1 {
                return 2;
            }
        }
    }
    0
}
pub unsafe extern "C" fn sift_rs_plan_length_vars_node(
    n: *mut c_void,
    p: *mut c_void,
) -> *mut c_void {
    unsafe {
        let mut out = ptr::null_mut();
        crate::plan::bridge::support::pg_call(|| {
            if !n.is_null() && node_kind(n.cast_const().cast()) == 3 {
                let mut fi = [0u64; 5];
                let _ = func_expr_fields(n.cast_const().cast(), fi.as_mut_ptr().cast());
                let args = crate::pg::u64_const::<sift_abi::PgList>(fi[4]);
                let lane = length_lane(fi[0] as u32, args.cast());
                if lane != 0 && list_len(args.cast()) >= 1 {
                    let arg = list_first(args.cast());
                    let mut pi = [0u64; 11];
                    let _ = agg_plan_seed_fields(p.cast_const().cast(), pi.as_mut_ptr().cast());
                    let relid = pi[4] as u32;
                    if node_kind(arg) == 1 {
                        let mut vi = [0u64; 6];
                        let _ = var_fields(arg, vi.as_mut_ptr().cast());
                        let varno = vi[0] as u32;
                        let varattno = vi[1] as i64 as i16;
                        let levelsup = vi[2] as u32;
                        if varno == relid && levelsup == 0 && varattno > 0 {
                            let nc = (pi[5] as usize).min(INDEX_MAX_KEYS);
                            let ikeys = crate::pg::u64_const::<c_int>(pi[6]);
                            let first_p = crate::pg::u64_const::<c_int>(pi[8]);
                            let schema_p = crate::pg::u64_const::<sift_abi::PgNode>(pi[9]);
                            let mut first = [0; INDEX_MAX_KEYS];
                            let mut arrlen = [false; INDEX_MAX_KEYS];
                            for a_i in 0..nc {
                                let f = sift_pg_base::guard::opt_slice(first_p, nc + 1)[a_i + 1];
                                first[a_i] = f;
                                arrlen[a_i] = column_has_array_length(
                                    schema_p,
                                    crate::pg::u64_const::<sift_abi::PgNode>(f as u64),
                                ) != 0;
                            }
                            let leaf =
                                sift_rs_un_resolve_length_leaf(SiftRsUnResolveLengthLeafArgs {
                                    is_table: ikeys.is_null(),
                                    varattno,
                                    elem_attno: pi[3] as c_int,
                                    elem_group_leaf: pi[2] as c_int,
                                    lane,
                                    index_keys: ikeys,
                                    first_leaves: first.as_ptr(),
                                    is_arrlen_head: arrlen.as_ptr(),
                                    ncols: nc as c_int,
                                });
                            if (0..SIFT_AGG_JVIRT_SPAN).contains(&leaf) {
                                out = crate::plan::host::pg::make_var(
                                    u64::from(relid),
                                    i64::from(SIFT_AGG_JHELD_VATT + leaf),
                                    u64::from(INT4OID),
                                    -1,
                                    0,
                                    0,
                                )?;
                                return Ok(());
                            }
                        }
                    }
                }
            }
            let mut v = 0u64;
            crate::guard::call_host(|e| {
                planner::sift_pg_plan_expression_tree_mutator(n.cast(), p.cast(), &raw mut v, e)
            })?;
            out = crate::pg::node_ptr(v);
            Ok(())
        });
        out.cast()
    }
}
pub unsafe extern "C" fn sift_agg_unnest_length_vars(
    p: *mut c_void,
    qual: *mut c_void,
) -> *mut c_void {
    let mut pi = [0u64; 11];
    let _ = agg_plan_seed_fields(p.cast_const().cast(), pi.as_mut_ptr().cast());
    if pi[0] == 0 || (pi[1] as u32) != SAGG_E_UNNEST || (pi[2] as i64) < 0 {
        return qual;
    }
    unsafe { sift_rs_plan_length_vars_node(qual, p) }
}
