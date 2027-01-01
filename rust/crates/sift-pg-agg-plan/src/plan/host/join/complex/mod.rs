use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
#[cfg(feature = "host-pg")]
pub mod tail;
use crate::pg::{NodeOpt, opt_abi, planner_node};
use crate::plan::fields::{Child, child, set_fields};

use super::{ext, join_cb, u2p};
use crate::plan::host::client::{list_length, list_node, node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::inlines;
use crate::plan::host::{operations, pg};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_sys::pg as pg_type;
const JPG_PATH_CODE: [u8; 37] = {
    let mut t = [0u8; 37];
    t[11] = 2;
    t[13] = 3;
    t[12] = 4;
    t[14] = 5;
    t[15] = 6;
    t[18] = 7;
    t[36] = 8;
    t[34] = 9;
    t[35] = 10;
    t[32] = 11;
    t[33] = 12;
    t[10] = 13;
    t[8] = 14;
    t[24] = 15;
    t[28] = 16;
    t[19] = 17;
    t[22] = 18;
    t[21] = 19;
    t[2] = 20;
    t[3] = 21;
    t[4] = 22;
    t[5] = 23;
    t[20] = 24;
    t[17] = 25;
    t[26] = 26;
    t[29] = 27;
    t[31] = 28;
    t[25] = 29;
    t[23] = 30;
    t
};

#[inline]
pub fn jpg_path_tag_and_sub(p: Option<PgRef<'_, pg_type::Path>>) -> (u64, u64, bool) {
    let pt = node_tags(p.as_ptr().cast::<PgNode>().cast_const(), false).3;
    let scan = jpg_scan_path_tag(p, pt);
    let p = p.as_ptr().cast::<PgNode>();
    let sub = match pt {
        18 => child!(&p, MemoizePath, subpath).as_ptr() as u64,
        36 => child!(&p, LimitPath, subpath).as_ptr() as u64,
        34 => child!(&p, LockRowsPath, subpath).as_ptr() as u64,
        35 => child!(&p, ModifyTablePath, subpath).as_ptr() as u64,
        3 => child!(&p, BitmapHeapPath, bitmapqual).as_ptr() as u64,
        4 => child!(&p, BitmapAndPath, bitmapquals).as_ptr() as u64,
        5 => child!(&p, BitmapOrPath, bitmapquals).as_ptr() as u64,
        _ => 0,
    };
    let mapped = JPG_PATH_CODE.get(pt as usize).copied().unwrap_or(0);
    let code = if mapped != 0 { u64::from(mapped) } else { u64::from(scan) };
    (code, sub, scan)
}
pub fn make_list<'pg>(inp: &[u64]) -> Result<Option<PgRef<'pg, PgList>>, SiftError> {
    let input = inp.as_ptr() as *mut PgNode;
    let count = inp.len() as u64;
    Ok(unsafe { PgRef::from_raw((pg::make_list(input, count)?).cast()) })
}
pub fn make_ints<'pg>(inp: &[u64]) -> Result<Option<PgRef<'pg, PgList>>, SiftError> {
    let input = inp.as_ptr() as *mut PgNode;
    let count = inp.len() as u64;
    Ok(unsafe { PgRef::from_raw((pg::make_ints(input, count)?).cast()) })
}
pub fn make_bitmap<'pg>(inp: &[u64]) -> Result<Option<PgRef<'pg, sift_abi::PgBitmapset>>, SiftError> {
    let input = inp.as_ptr() as *mut PgNode;
    let count = inp.len() as u64;
    Ok(unsafe { PgRef::from_raw((pg::make_bitmap(input, count)?).cast()) })
}
pub fn make_var(a: u64, b: u64, value0: u64, value1: u64, value2: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let v = { pg::make_var(a, b as i64, value0, i64::from(value1 as i32), value2, 0)? };
    out[0] = (v) as usize as u64;
    Ok(out)
}
pub fn aggregate_properties(a: Option<PgRef<'_, pg_type::Aggref>>) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    let a_aggref = a;
    let kd = a_aggref.map(|v| v.aggkind()).unwrap_or_default() as u8 as u64;
    let ord = a_aggref.and_then(|v| Child::node_opt(v.aggorder())).as_ptr();
    let da = a_aggref.and_then(|v| Child::node_opt(v.aggdirectargs())).as_ptr();
    let va = u64::from(a_aggref.map(|v| v.aggvariadic()).unwrap_or_default());
    let flt = a_aggref.and_then(|v| Child::node_opt(v.aggfilter())).as_ptr() as u64;
    let ds = a_aggref.and_then(|v| Child::node_opt(v.aggdistinct())).as_ptr();
    let lvl = a_aggref.map(|v| v.agglevelsup()).unwrap_or_default() as u64;
    let args = a_aggref.and_then(|v| Child::node_opt(v.args())).as_ptr();
    let ty = a_aggref.map(|v| v.aggtype()).unwrap_or_default() as u64;
    let ic = a_aggref.map(|v| v.inputcollid()).unwrap_or_default() as u64;
    ap.action = 6;
    ap.kind = 0;
    ap.object = a.as_ptr().cast();
    ap.flags = 1; // strip filter -> sift_agg_agg_kind
    operations::scope_catalog(&mut ap)?;
    let (pk_ok, pkind) = (ap.action != 0, ap.lookup);
    let alen = list_length(args.cast());
    let a0_ex = if alen == 1 {
        let tle = list_node(args.cast(), 0);
        read::tle_expr(planner_node(&tle)).cast::<c_void>()
    } else {
        ptr::null_mut()
    };
    Ok((
        u64::from(kd == u64::from(b'n'))
            | (u64::from(!ord.is_null()) << 1)
            | (u64::from(!da.is_null()) << 2)
            | (u64::from(va != 0) << 3)
            | (u64::from(flt != 0) << 4)
            | (u64::from(pk_ok) << 5)
            | (u64::from(!ds.is_null()) << 6)
            | (pkind << 8)
            | (lvl << 16)
            | (alen << 32),
        (a0_ex) as usize as u64,
        flt,
        ty | (ic << 32),
    ))
}
pub fn copy<'pg>(
    a: Option<PgRef<'pg, pg_type::Aggref>>,
    b: u64,
    value0: u64,
) -> Result<Option<PgRef<'pg, pg_type::Aggref>>, SiftError> {
    let gr = crate::plan::pb::pg_copy_ref(a)?;
    set_fields!(gr.as_ptr().cast(), Aggref, aggfilter = core::ptr::null_mut());
    let v = pg::make_var(1, b as i64, value0, -1, 0, 0)?;
    let tle = pg::target_entry(v, 1, ptr::null_mut(), 0, 0)?;
    let l1 = pg::list1(tle)?;
    set_fields!(gr.as_ptr().cast(), Aggref, args = l1.cast());
    Ok(gr)
}
pub fn copy_var_with_varno<'pg>(
    a: NodeOpt<'pg>,
    b: u64,
    value0: u64,
    value1: u64,
) -> Result<Option<PgRef<'pg, pg_type::Var>>, SiftError> {
    let v = crate::plan::pb::pg_copy_ref(a)?;
    set_fields!(v.as_ptr().cast(), Var, varno = b as _, varnosyn = value0 as _);
    if value1 != 0 {
        set_fields!(v.as_ptr().cast(), Var, varattnosyn = 0, varnullingrels = core::ptr::null_mut());
    }
    Ok(crate::plan::fields::typed(v))
}
pub fn copy_param_with_id<'pg>(a: NodeOpt<'pg>, b: u64) -> Result<Option<PgRef<'pg, pg_type::Param>>, SiftError> {
    let p = crate::plan::pb::pg_copy_ref(a)?;
    set_fields!(p.as_ptr().cast(), Param, paramid = b as _);
    Ok(crate::plan::fields::typed(p))
}
pub fn ast_copy<'pg>(a: Option<PgRef<'pg, pg_type::Var>>) -> Result<Option<PgRef<'pg, pg_type::Var>>, SiftError> {
    let v = crate::plan::pb::pg_copy_ref(a)?;
    set_fields!(v.as_ptr().cast(), Var, varnullingrels = core::ptr::null_mut());
    Ok(v)
}
pub fn ast_make_var<'pg>(
    b: u64,
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<Option<PgRef<'pg, pg_type::Var>>, SiftError> {
    let v = { pg::make_var(1, b as i64, value0, i64::from(value1 as i32), value2, 0)? };
    set_fields!(v, Var, varnosyn = 1, varattnosyn = b as _);
    Ok(unsafe { PgRef::from_raw(v.cast()) })
}
pub fn copy_null_test<'p>(a: NodeOpt<'p>, b: NodeOpt<'p>) -> Result<NodeOpt<'p>, SiftError> {
    let copy = crate::plan::pb::pg_copy_ref(a)?;
    set_fields!(copy.as_ptr(), NullTest, arg = b.as_ptr().cast());
    Ok(copy)
}
pub fn set_param_paramkind_fields<'pg>(
    b: u64,
    value0: u64,
    value1: u64,
) -> Result<Option<PgRef<'pg, pg_type::Param>>, SiftError> {
    Ok(crate::plan::fields::typed(inlines::extern_param(1, b, value0, value1)?))
}
pub fn text_coercion(a: u64) -> Result<u64, SiftError> {
    let co = pg::make_or_copy(34, ptr::null_mut())?;
    set_fields!(
        co,
        CoerceViaIO,
        arg = u2p(a).cast(),
        resulttype = 25,
        resultcollid = 950,
        coerceformat = pg_type::CoercionForm(2)
    );
    Ok(co as u64)
}
pub fn make_or_copy<'pg>(
    a: u64,
    b: NodeOpt<'_>,
    value0: NodeOpt<'_>,
) -> Result<Option<PgRef<'pg, pg_type::ScalarArrayOpExpr>>, SiftError> {
    inlines::scalar_array(
        planner_node(&b.as_ptr().cast()),
        planner_node(&value0.as_ptr().cast()),
        a,
        pg::operator_info(a)?.function,
        0,
    )
}
pub fn make_op<'pg>(
    a: u64,
    b: Option<PgRef<'_, pg_type::Expr>>,
    value1: Option<PgRef<'_, pg_type::Expr>>,
    value2: u64,
    value3: u64,
) -> Result<Option<PgRef<'pg, pg_type::OpExpr>>, SiftError> {
    operator(a, b, value1, value2, value3, 0)
}
fn operator<'pg>(
    op: u64,
    left: Option<PgRef<'_, pg_type::Expr>>,
    right: Option<PgRef<'_, pg_type::Expr>>,
    coll: u64,
    kind: u64,
    result: u64,
) -> Result<Option<PgRef<'pg, pg_type::OpExpr>>, SiftError> {
    let e = pg::make_op(op, 16, 0, left.as_ptr().cast(), right.as_ptr().cast(), 0, coll, 1)?;
    let op = unsafe { sift_pg_base::pg::planner::live(e)? };
    finish_operator(op, kind, result);
    Ok(Some(op))
}
fn finish_operator(e: PgRef<'_, pg_type::OpExpr>, kind: u64, result: u64) {
    match kind {
        1 => crate::plan::fields::write_fields!(
            e,
            opresulttype = result as _,
            xpr = pg_type::Expr { type_: pg_type::NodeTag::T_NullIfExpr }
        ),
        2 => crate::plan::host::rewrite::throwing::set_distinct_tag(e),
        _ => {}
    }
}
pub fn build_expr_copy<'pg>(a: NodeOpt<'pg>, b: u64) -> Result<Option<PgRef<'pg, pg_type::CaseExpr>>, SiftError> {
    let cx = crate::plan::pb::pg_copy_ref(a)?;
    set_fields!(cx.as_ptr().cast(), CaseExpr, casetype = 16, casecollid = 0, defresult = u2p(b).cast());

    Ok(crate::plan::fields::typed(cx))
}
pub fn boolean_operator<'pg>(
    a: u64,
    b: Option<PgRef<'_, pg_type::Expr>>,
    value1: Option<PgRef<'_, pg_type::Expr>>,
) -> Result<Option<PgRef<'pg, pg_type::OpExpr>>, SiftError> {
    make_op(a, b, value1, 0, 0)
}
pub fn null_if_expression<'pg>(
    a: u64,
    b: Option<PgRef<'_, pg_type::Expr>>,
    value1: Option<PgRef<'_, pg_type::Expr>>,
    value4: u64,
) -> Result<Option<PgRef<'pg, pg_type::OpExpr>>, SiftError> {
    operator(a, b, value1, 0, 1, value4)
}
pub fn build_expr(a: u64, b: NodeOpt<'_>, c: u64, inp: &[*mut PgNode]) -> Result<[*mut PgNode; 4], SiftError> {
    let input = |i: usize| inp.get(i).copied().unwrap_or_default();
    let g = |i| input(i) as u64;
    let mut out = [ptr::null_mut::<PgNode>(); 4];
    match c {
        0 => {
            let e = pg::make_op(a, g(0), 0, b.as_ptr(), input(1), 0, g(2), 1)?;
            finish_operator(crate::pg::required_node(&e)?, g(3), g(4));
            out[0] = e;
        }
        1 | 4 => {
            let cx = if c == 1 { pg::make_or_copy(11, ptr::null_mut())? } else { pg::ast_copy(u2p(a))? };
            set_fields!(
                cx,
                CaseExpr,
                casetype = (if c == 1 { a } else { 16 }) as _,
                casecollid = (if c == 1 { (b.as_ptr()) as usize as u64 } else { 0 }) as _,
                defresult = if c == 1 { input(0) } else { b.as_ptr() }.cast()
            );
            if c == 1 {
                set_fields!(cx, CaseExpr, location = -1);
                let mut args = ptr::null_mut();
                for pair in inp.get(1..).unwrap_or_default().chunks_exact(2) {
                    let w = pg::make_or_copy(12, ptr::null_mut())?;
                    set_fields!(w, CaseWhen, expr = pair[0].cast(), result = pair[1].cast(), location = -1);
                    args = pg::append(args, w)?;
                }
                set_fields!(cx, CaseExpr, args = args.cast());
            }
            out[0] = cx.cast();
        }
        2 => out[0] = u2p(text_coercion(a)?),
        _ => {
            out[0] = inlines::scalar_array(
                planner_node(&b.as_ptr().cast()),
                planner_node(&(input(0)).cast()),
                a,
                pg::operator_info(a)?.function,
                0,
            )?
            .as_ptr()
            .cast::<PgNode>()
        }
    };
    Ok(out)
}
pub fn type_layout(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let ap = pg::type_layout(a as u32)?;
    Ok((ap.len as u64, ap.byval, ap.align, ap.collation))
}
pub fn type_cache(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let ap = pg::type_cache(a, 0x800 | 0x200 | 2)?;
    Ok((ap.btree_family, ap.lt, if !ap.element.is_null() { (ap.cache) as usize as u64 } else { 0 }))
}
pub fn transaction_info(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let ap = pg::transaction_info(a)?;
    Ok((ap.subclass, ap.user_id, ap.finite, ap.timestamp))
}
pub fn array_or_attribute_type(a: u64, b: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    if b == 0 {
        out[0] = pg::type_array(a as u32)?
    } else {
        let ap = pg::attribute_layout(a, b as i64)?;
        let (t1, tm, co) = (ap.ty, ap.typmod as u64, ap.collation);
        let ap = pg::attribute_type(a, b as i64)?;
        out = [t1, tm, co, ap];
    }
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn range_bounds(a: u64, b: u64) -> Result<(u64, u64, u64), SiftError> {
    let ap = pg::range_bounds(a, b)?;
    Ok((ap.flags, ap.lo, ap.hi))
}
pub fn join_support(a: u64, b: u64) -> Result<(u64, u64, u64), SiftError> {
    let ap = pg::join_support(a, b)?;
    Ok((ap.flags, ap.lhs, ap.rhs))
}
pub fn jpg_scan_path_tag(p: Option<PgRef<'_, pg_type::Path>>, pt: u8) -> bool {
    matches!(pt, 1 | 2 | 3 | 6 | 7 | 8 | 9 | 16 | 30)
        || (pt == 10 && child!(opt_abi(p), CustomPath, custom_paths).is_none())
}
pub fn window(a: NodeOpt<'_>, b: u64) -> Result<[u64; 4], SiftError> {
    Ok(crate::plan::host::client::bitmap(a.as_ptr().cast()).window(b as i32))
}
