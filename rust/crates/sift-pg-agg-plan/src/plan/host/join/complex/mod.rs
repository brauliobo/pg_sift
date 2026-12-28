#[cfg(feature = "host-pg")]
pub mod tail;
use super::{ext, join_cb, u2p};
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{fd_get, fd_set, list_length, node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::new_node;
use crate::plan::host::snapshot;
use crate::plan::host::{operations, pg};
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
pub fn jpg_scan_path_tag(p: *const sift_abi::PgNode, pt: u8) -> bool {
    matches!(pt, 1 | 2 | 3 | 6 | 7 | 8 | 9 | 16 | 30)
        || (pt == 10 && fd_get(p, FD_CUSTOMPATH_CUSTOM_PATHS) == 0)
}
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
pub fn jpg_path_tag_and_sub(p: *const sift_abi::PgNode) -> (u64, u64, bool) {
    let pt = node_tags(p, false).3;
    let scan = jpg_scan_path_tag(p, pt);
    let sub = match pt {
        18 => fd_get(p, FD_MEMOIZEPATH_SUBPATH),
        36 => fd_get(p, FD_LIMITPATH_SUBPATH),
        34 => fd_get(p, FD_LOCKROWSPATH_SUBPATH),
        35 => fd_get(p, FD_MODIFYTABLEPATH_SUBPATH),
        3 => fd_get(p, FD_BITMAPHEAPPATH_BITMAPQUAL),
        4 => fd_get(p, FD_BITMAPANDPATH_BITMAPQUALS),
        5 => fd_get(p, FD_BITMAPORPATH_BITMAPQUALS),
        _ => 0,
    };
    let mapped = JPG_PATH_CODE.get(pt as usize).copied().unwrap_or(0);
    let code = if mapped != 0 {
        u64::from(mapped)
    } else {
        u64::from(scan)
    };
    (code, sub, scan)
}
pub fn make_list(inp: &[u64]) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let input = inp.as_ptr().cast_mut().cast();
    let count = inp.len() as u64;
    out[0] = pg::make_list(input, count)?.cast();
    Ok(out)
}
pub fn make_ints(inp: &[u64]) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let input = inp.as_ptr().cast_mut().cast();
    let count = inp.len() as u64;
    out[0] = pg::make_ints(input, count)?.cast();
    Ok(out)
}
pub fn window(a: *mut sift_abi::PgNode, b: u64) -> Result<[u64; 4], SiftError> {
    Ok(crate::plan::host::client::bitmap(a.cast()).window(b as i32))
}
pub fn make_bitmap(inp: &[u64]) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let input = inp.as_ptr().cast_mut().cast();
    let count = inp.len() as u64;
    out[0] = pg::make_bitmap(input, count)?.cast();
    Ok(out)
}
pub fn make_var(
    a: u64,
    b: u64,
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let v = { pg::make_var(a, b as i64, value0, i64::from(value1 as i32), value2, 0)? };
    out[0] = (v) as usize as u64;
    Ok(out)
}
pub fn aggregate_properties(a: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    let kd = fd_get(a, FD_AGGREF_AGGKIND);
    let ord = fd_ptr(a, FD_AGGREF_AGGORDER);
    let da = fd_ptr(a, FD_AGGREF_AGGDIRECTARGS);
    let va = fd_get(a, FD_AGGREF_AGGVARIADIC);
    let flt = fd_get(a, FD_AGGREF_AGGFILTER);
    let ds = fd_ptr(a, FD_AGGREF_AGGDISTINCT);
    let lvl = fd_get(a, FD_AGGREF_AGGLEVELSUP);
    let args = fd_ptr(a, FD_AGGREF_ARGS);
    let ty = fd_get(a, FD_AGGREF_AGGTYPE);
    let ic = fd_get(a, FD_AGGREF_INPUTCOLLID);
    ap.action = 6;
    ap.kind = 0;
    ap.object = a.cast();
    ap.flags = 1; // strip filter -> sift_agg_agg_kind
    operations::scope_catalog(&mut ap)?;
    let (pk_ok, pkind) = (ap.action != 0, ap.lookup);
    let alen = list_length(args.cast());
    let a0_ex = if alen == 1 {
        let tle = list_node(args.cast(), 0);
        read::tle_expr(tle).cast::<c_void>()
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
pub fn copy(
    a: *mut sift_abi::PgNode,
    b: u64,
    value0: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let gr = pg::ast_copy(a)?;
    fd_set(gr, FD_AGGREF_AGGFILTER, 0);
    let v = pg::make_var(1, b as i64, value0, -1, 0, 0)?;
    let tle = pg::target_entry(v, 1, ptr::null_mut(), 0, 0)?;
    let l1 = pg::list1(tle)?;
    fd_set_ptr(gr, FD_AGGREF_ARGS, l1);
    Ok(gr)
}
pub fn varattnos(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_varattnos(a, 1)?)
}
pub fn copy_var_with_varno(
    a: *mut sift_abi::PgNode,
    b: u64,
    value0: u64,
    value1: u64,
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let v = { pg::ast_copy(a)? };
    fd_set(v, FD_VAR_VARNO, b);
    fd_set(v, FD_VAR_VARNOSYN, value0);
    if value1 != 0 {
        fd_set(v, FD_VAR_VARATTNOSYN, 0);
        fd_set_ptr(
            v,
            FD_VAR_VARNULLINGRELS,
            ptr::null_mut::<sift_abi::PgNode>(),
        );
    }
    out[0] = v.cast();
    Ok(out)
}
pub fn copy_param_with_id(
    a: *mut sift_abi::PgNode,
    b: u64,
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let pa = {
        let p = pg::ast_copy(a)?;
        fd_set(p, FD_PARAM_PARAMID, b);
        p
    };
    out[0] = pa.cast();
    Ok(out)
}
pub fn ast_copy(a: *mut sift_abi::PgNode) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let v = { pg::ast_copy(a)? };
    fd_set_ptr(
        v,
        FD_VAR_VARNULLINGRELS,
        ptr::null_mut::<sift_abi::PgNode>(),
    );
    out[0] = v.cast();
    Ok(out)
}
pub fn ast_make_var(
    b: u64,
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let v = { pg::make_var(1, b as i64, value0, i64::from(value1 as i32), value2, 0)? };
    fd_set(v, FD_VAR_VARNOSYN, 1);
    fd_set(v, FD_VAR_VARATTNOSYN, b);
    out[0] = v.cast();
    Ok(out)
}
pub fn ast_copy_8(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cp = pg::ast_copy(a)?;
    fd_set_ptr(cp, FD_NULLTEST_ARG, b);
    Ok(cp)
}
pub fn ast_copy_3(
    a: *mut sift_abi::PgNode,
    b: u64,
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let v = { pg::ast_copy(a)? };
    fd_set(v, FD_VAR_VARNO, b);
    fd_set(v, FD_VAR_VARNOSYN, value0);
    fd_set(v, FD_VAR_VARATTNO, value1);
    fd_set(v, FD_VAR_VARATTNOSYN, value2);
    out[0] = v.cast();
    Ok(out)
}
pub fn set_param_paramkind_fields(
    b: u64,
    value0: u64,
    value1: u64,
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let pa = {
        let p = new_node(
            8,
            [
                (FD_PARAM_PARAMKIND, 0),
                (FD_PARAM_PARAMID, 1),
                (FD_PARAM_PARAMTYPE, b),
                (FD_PARAM_PARAMTYPMOD, value0),
            ],
        )?;
        fd_set(p, FD_PARAM_PARAMCOLLID, value1);
        fd_set(p, FD_PARAM_LOCATION, (-1i64) as u64);
        p
    };
    out[0] = pa.cast();
    Ok(out)
}
pub fn walk_expr_children(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::walk_expr_children(a)?)
}
pub fn text_coercion(a: u64) -> Result<u64, SiftError> {
    let co = new_node(
        34,
        [
            (FD_COERCEVIAIO_ARG, a),
            (FD_COERCEVIAIO_RESULTTYPE, 25),
            (FD_COERCEVIAIO_RESULTCOLLID, 950),
            (FD_COERCEVIAIO_COERCEFORMAT, 2),
        ],
    )?;
    Ok((co) as usize as u64)
}
pub fn make_or_copy(
    a: u64,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let q = pg::make_or_copy(18, ptr::null_mut())?;
    let oc = pg::operator_info(a)?;
    let l2 = pg::list2(b, value0)?;
    fd_set(q, FD_SCALARARRAYOPEXPR_OPNO, a);
    fd_set(q, FD_SCALARARRAYOPEXPR_OPFUNCID, oc.function);
    fd_set(q, FD_SCALARARRAYOPEXPR_USEOR, 1);
    fd_set_ptr(q, FD_SCALARARRAYOPEXPR_ARGS, l2);
    fd_set(q, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
    Ok(q)
}
pub fn make_op(
    a: u64,
    b: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: u64,
    value3: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let e = pg::make_op(a, 16, 0, b, value1, 0, value2, 1)?;
    if value3 == 1 || value3 == 2 {
        let g6 = snapshot::immutable_tags();
        let tag = if value3 == 1 {
            g6.null_if as u32
        } else {
            g6.distinct_expr as u32
        };
        unsafe { *e.cast::<u32>() = tag };
        if value3 == 1 {
            fd_set(e, FD_OPEXPR_OPRESULTTYPE, 0);
        }
    }
    Ok(e)
}
pub fn build_expr_copy(
    a: *mut sift_abi::PgNode,
    b: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cx = { pg::ast_copy(a)? };
    fd_set(cx, FD_CASEEXPR_CASETYPE, 16);
    fd_set(cx, FD_CASEEXPR_CASECOLLID, 0);
    fd_set(cx, FD_CASEEXPR_DEFRESULT, b);

    Ok(cx)
}
pub fn boolean_operator(
    a: u64,
    b: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let mut out = [ptr::null_mut(); 4];
    let e = pg::make_op(a, 16, 0, b, value1, 0, 0, 1)?;

    out[0] = e.cast();
    Ok(out)
}
pub fn null_if_expression(
    a: u64,
    b: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value4: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let e = pg::make_op(a, 16, 0, b, value1, 0, 0, 1)?;
    let g6 = snapshot::immutable_tags();
    let tag = { g6.null_if as u32 };
    unsafe { *e.cast::<u32>() = tag };
    fd_set(e, FD_OPEXPR_OPRESULTTYPE, value4);
    Ok(e)
}
pub fn build_expr(
    a: u64,
    b: *mut sift_abi::PgNode,
    c: u64,
    inp: &[*mut sift_abi::PgNode],
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let g = |i: usize| {
        (inp.get(i)
            .copied()
            .unwrap_or(ptr::null_mut::<sift_abi::PgNode>().cast())) as usize as u64
    };
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];
    match c {
        0 => {
            let e = pg::make_op(a, g(0), 0, b, u2p(g(1)), 0, g(2), 1)?;
            if g(3) == 1 || g(3) == 2 {
                let g6 = snapshot::immutable_tags();
                let tag = if g(3) == 1 {
                    g6.null_if as u32
                } else {
                    g6.distinct_expr as u32
                };
                unsafe { *e.cast::<u32>() = tag };
                if g(3) == 1 {
                    fd_set(e, FD_OPEXPR_OPRESULTTYPE, g(4));
                }
            }
            out[0] = e.cast();
        }
        1 | 4 => {
            let cx = if c == 1 {
                pg::make_or_copy(11, ptr::null_mut())?
            } else {
                pg::ast_copy(u2p(a))?
            };
            fd_set(cx, FD_CASEEXPR_CASETYPE, if c == 1 { a } else { 16 });
            fd_set(
                cx,
                FD_CASEEXPR_CASECOLLID,
                if c == 1 { (b) as usize as u64 } else { 0 },
            );
            fd_set(
                cx,
                FD_CASEEXPR_DEFRESULT,
                if c == 1 { g(0) } else { (b) as usize as u64 },
            );
            if c == 1 {
                fd_set(cx, FD_CASEEXPR_LOCATION, (-1i64) as u64);
                let mut args = ptr::null_mut();
                let mut i = 1usize;
                while i + 1 < inp.len() {
                    let w = new_node(
                        12,
                        [
                            (FD_CASEWHEN_EXPR, g(i)),
                            (FD_CASEWHEN_RESULT, g(i + 1)),
                            (FD_CASEWHEN_LOCATION, (-1i64) as u64),
                        ],
                    )?;
                    args = pg::append(args, w)?;
                    i += 2;
                }
                fd_set_ptr(cx, FD_CASEEXPR_ARGS, args);
            }
            out[0] = cx.cast();
        }
        2 => {
            let co = new_node(
                34,
                [
                    (FD_COERCEVIAIO_ARG, a),
                    (FD_COERCEVIAIO_RESULTTYPE, 25),
                    (FD_COERCEVIAIO_RESULTCOLLID, 950),
                    (FD_COERCEVIAIO_COERCEFORMAT, 2),
                ],
            )?;
            out[0] = co.cast();
        }
        _ => {
            let q = pg::make_or_copy(18, ptr::null_mut())?;
            let oc = pg::operator_info(a)?;
            let l2 = pg::list2(b, u2p(g(0)))?;
            fd_set(q, FD_SCALARARRAYOPEXPR_OPNO, a);
            fd_set(q, FD_SCALARARRAYOPEXPR_OPFUNCID, oc.function);
            fd_set(q, FD_SCALARARRAYOPEXPR_USEOR, 1);
            fd_set_ptr(q, FD_SCALARARRAYOPEXPR_ARGS, l2);
            fd_set(q, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
            out[0] = q.cast();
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
    Ok((
        ap.btree_family,
        ap.lt,
        if !ap.element.is_null() {
            (ap.cache) as usize as u64
        } else {
            0
        },
    ))
}
pub fn transaction_info(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let ap = pg::transaction_info(a)?;
    Ok((ap.subclass, ap.user_id, ap.finite, ap.timestamp))
}
pub fn equality_operator(a: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let ap = pg::equality_operator(a as usize as u64)?;
    Ok((u64::from(ap.eq != 0), ap.reverse))
}
pub fn array_type(a: u64) -> Result<u64, SiftError> {
    Ok(pg::type_array(a as u32)?)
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
pub fn range_compare(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<u64, SiftError> {
    Ok(if value1 == 0 {
        pg::range_compare(a, b, value0)? as u64
    } else {
        pg::range_overlap(a, b, value0)?
    })
}
pub fn equal_image(a: u64) -> Result<u64, SiftError> {
    Ok(pg::equal_image(a as u32)?)
}
