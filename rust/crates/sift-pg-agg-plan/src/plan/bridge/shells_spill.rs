use crate::c::sift_host_free;
use crate::hooks::{SiftRsUnResolveLengthLeafArgs, sift_rs_un_resolve_length_leaf, sift_rs_un_select_elems_type};
use crate::hooks::{pg_alloc_in, pg_mcxt_delete, pg_mcxt_reset};
use crate::hooks::{sift_agg_elems_leaf, sift_agg_leaf_holds, sift_agg_unnest_group_of};
use crate::pg::NodeOpt;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::shells::*;
use crate::plan::bridge::support::{
    SiftColSchemaRef, agg_plan_seed_fields, column_has_array_length, const_int_value, err_limit, sift_rs_owned_drop,
};
use crate::plan::join::grace::{sift_rs_gjoin_create, sift_rs_gjoin_drop};
use crate::plan::star::exec::{sift_rs_star_dim_finish, sift_star_dim_add, sift_star_dim_init};
use crate::plan::star::radix::decode_row;
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_agg_exec::spill::set::SpillPartitions;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as pg_sys;
/* ---- Grace Hash Join shells ---- */
pub unsafe fn sift_gjoin_create(
    cx: McxtRef<'_>,
    jtype: u32,
    hash_mem_bytes: u64,
    est_build_bytes: u64,
) -> Result<PgRef<'_, CSiftGraceJoin>, SiftError> {
    let j = pg_alloc_in(cx.as_ptr().cast(), size_of::<CSiftGraceJoin>(), true)?.cast::<CSiftGraceJoin>();
    let rs = Box::into_raw(sift_rs_gjoin_create(
        unsafe { PgRef::from_raw(cx.as_ptr()) },
        jtype,
        hash_mem_bytes,
        est_build_bytes,
    ));
    unsafe {
        let owned = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::server::sift_rs_own(cx.as_ptr().cast(), rs.cast(), sift_rs_gjoin_drop)
        })?;
        (*j).rs = rs;
        (*j).owned = owned;
    }
    unsafe { sift_pg_base::pg::planner::live(j) }
}
pub unsafe fn sift_gjoin_free(j: Option<PgRef<'_, CSiftGraceJoin>>) {
    let Some(j) = j else { return };
    let j = j.as_ptr();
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
pub unsafe fn sift_star_radix_stream_nulls(
    nulls: &mut SpillPartitions,
    cx: McxtRef<'_>,
    sh: &CSiftStarShape,
    d: c_int,
    ctx: NodeOpt<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let cx = planner::mem_allocset_create(cx, c"sift agg star NULL keys")?.as_ptr();
        let outer = sift_pg_base::pg::mcxt_current();
        let res = (|| -> Result<(), SiftError> {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
            nulls.read(0)?;
            let mut batch: CSiftStarDim = FromZeros::new_zeroed();
            let mut row = FromZeros::new_zeroed();
            sift_star_dim_init(&mut batch, sh);
            loop {
                let record = nulls.next()?;
                if let Some((_, record)) = record {
                    decode_row(record, sh, &mut row)?;
                }
                let more = record.is_some();
                if more && sift_star_dim_add(&mut batch, &row) {
                    continue;
                }
                sift_rs_star_dim_finish(&mut batch)?;
                {
                    let _outer = sift_pg_base::pg::PgMcxtGuard::switch(outer);
                    sift_pg_base::pg::pg_try_call(|| {
                        sift_pg_agg_exec::pipe::exec::sift_agg_pipe_unmatched(
                            ctx.as_ptr().cast(),
                            d,
                            (&raw const batch).cast(),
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
    rtf: PgRef<'_, pg_sys::RangeTblFunction>,
    v: PgRef<'_, pg_sys::Node>,
    out: &mut CSiftAggElemRte,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_global::call(|eb| {
            let (mut n1, mut v0) = (0, 0);
            let st = planner::sift_pg_plan_agg_unnest_array_rte(
                v.as_ptr().cast(),
                ptr::from_mut(out).cast(),
                rtf.as_ptr().cast(),
                &mut n1,
                &mut v0,
                eb,
            );
            if st.is_ok() {
                out.r#fn = SAGG_E_ELEMS_TEXT;
                ok = v0 as u32 == JSONBOID && n1 == 1;
            }
            st
        });
    }
    ok
}
pub unsafe fn sift_agg_elems_seed<'a>(
    leaves: &'a CSiftAggLeaves,
    elem: &mut CSiftAggXElem,
    key: Option<&CStr>,
    att: c_int,
) -> Result<Option<PgListRef<'a, pg_sys::Node>>, SiftError> {
    unsafe {
        let index = att as usize;
        if !crate::guard::opt_slice(leaves.json, index + 1)[index] {
            return Ok(None);
        }
        let gl = sift_agg_unnest_group_of(leaves, att, key.map_or(ptr::null(), CStr::as_ptr));
        elem.group_leaf = gl;
        if gl < 0 {
            return Ok(None);
        }
        let cl = sift_agg_elems_leaf(leaves, att, gl);
        elem.col_leaf[0] = cl;
        if cl < 0 {
            return Ok(None);
        }
        let schema = &*leaves.schema;
        let col = &schema.cols()[cl as usize];
        let typ = sift_rs_un_select_elems_type(
            elem.r#fn,
            sift_agg_leaf_holds(TEXTOID, -1, col),
            sift_agg_leaf_holds(INT2OID, -1, col),
            sift_agg_leaf_holds(INT4OID, -1, col),
            sift_agg_leaf_holds(INT8OID, -1, col),
        );
        elem.col_type[0] = typ;
        if typ == 0 {
            return Ok(None);
        }
        let a = planner::lappend_str(PgListRef::NIL, c"value")?;
        elem.ncols = 1;
        Ok(Some(a))
    }
}
fn length_lane(funcid: u32, args: PgListRef<'_, pg_sys::Node>) -> c_int {
    if funcid == F_CARDINALITY {
        return 1;
    }
    if funcid == F_ARRAY_LENGTH
        && let Some(dim) = args.get(1).and_then(PgRef::cast::<pg_sys::Const>)
        && !dim.constisnull()
        && const_int_value(dim) as i64 == 1
    {
        return 2;
    }
    0
}
pub unsafe extern "C" fn sift_rs_plan_length_vars_node(n: *mut c_void, p: *mut c_void) -> *mut c_void {
    unsafe {
        let mut out = ptr::null_mut();
        crate::plan::bridge::support::pg_call(|| {
            if let Some(fe) = PgRef::<pg_sys::Node>::from_raw(n.cast()).and_then(PgRef::cast::<pg_sys::FuncExpr>) {
                let args = fe.args();
                let lane = length_lane(fe.funcid(), args);
                if lane != 0
                    && let Some(var) = args.get(0).and_then(PgRef::cast::<pg_sys::Var>)
                {
                    let pi = agg_plan_seed_fields(&*p.cast::<CAggPlan>());
                    let relid = pi[4] as u32;
                    let (varno, varattno, levelsup) = (var.varno() as u32, var.varattno(), var.varlevelsup());
                    if varno == relid && levelsup == 0 && varattno > 0 {
                        let nc = (pi[5] as usize).min(INDEX_MAX_KEYS);
                        let ikeys = crate::pg::u64_const::<c_int>(pi[6]);
                        let first_p = crate::pg::u64_const::<c_int>(pi[8]);
                        let schema_ref = PgRef::<SiftColSchemaRef>::from_raw(crate::pg::u64_const(pi[9]));
                        let mut first = [0; INDEX_MAX_KEYS];
                        let mut arrlen = [false; INDEX_MAX_KEYS];
                        for a_i in 0..nc {
                            let f = sift_pg_base::guard::opt_slice(first_p, nc + 1)[a_i + 1];
                            first[a_i] = f;
                            arrlen[a_i] = schema_ref.is_some_and(|sc| column_has_array_length(sc, f as usize));
                        }
                        let ikeys_s = if ikeys.is_null() { &[] } else { sift_pg_base::guard::opt_slice(ikeys, nc) };
                        let leaf = sift_rs_un_resolve_length_leaf(SiftRsUnResolveLengthLeafArgs {
                            is_table: ikeys.is_null(),
                            varattno,
                            elem_attno: pi[3] as c_int,
                            elem_group_leaf: pi[2] as c_int,
                            lane,
                            index_keys: ikeys_s,
                            first_leaves: &first[..nc],
                            is_arrlen_head: &arrlen[..nc],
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
            let mut v = 0u64;
            crate::guard::call_host(|e| planner::sift_pg_plan_expression_tree_mutator(n.cast(), p.cast(), &mut v, e))?;
            out = crate::pg::node_ptr(v);
            Ok(())
        });
        out.cast()
    }
}
pub unsafe fn sift_agg_unnest_length_vars<'a>(p: &mut CAggPlan, qual: NodeOpt<'a>) -> NodeOpt<'a> {
    unsafe {
        let pi = agg_plan_seed_fields(p);
        if pi[0] == 0 || (pi[1] as u32) != SAGG_E_UNNEST || (pi[2] as i64) < 0 {
            return qual;
        }
        PgRef::from_raw(sift_rs_plan_length_vars_node(qual.as_ptr().cast(), ptr::from_mut(p).cast()).cast())
    }
}
