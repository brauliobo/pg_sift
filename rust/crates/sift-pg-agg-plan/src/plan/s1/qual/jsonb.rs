#![cfg(feature = "host-pg")]
use super::*;
use crate::pg::{NodeOpt, planner_node};
use crate::plan::abi::rewrite::CSiftAggRel;
use crate::plan::fields::{child, field, set_fields};
use crate::plan::host::client::list_length;
use crate::plan::host::inlines::pack;
use crate::plan::host::{inspect, operations, pg, snapshot};
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg as pg_type;
pub fn set_op(a0: NodeOpt<'_>, a1: u64) -> Result<(), SiftError> {
    set_fields!(a0.as_ptr(), OpExpr, opno = (a1) as _, opfuncid = 0);
    let _ = pg::ast_set_op(a0.as_ptr())?;
    Ok(())
}
pub fn set_opexpr_args(a0: u64, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    set_fields!(u2p(a0), OpExpr, args = a1.as_ptr().cast());
    Ok(a0)
}
pub fn features(rel: Option<&CSiftAggRel>) -> Result<(u64, u64, u64, u64), SiftError> {
    let native = (snapshot::path_settings().flags >> 6) & 1;
    let Some(rel) = rel else { return Ok((native << 33, 0, 0, 0)) };
    let ops = rel.ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>();
    let (table, jsonb, schema) = unsafe {
        let table = rel.table.as_ref();
        let jsonb = ops.as_ref().is_some_and(|ops| !ops.jsonb.is_null());
        let schema = match table {
            Some(table) => table.leaves as u64,
            None => rel
                .colrel
                .cast::<sift_pg_col::am::index_options::CSiftColRel>()
                .as_ref()
                .map_or(0, |col| col.schema as u64),
        };
        (table, jsonb, schema)
    };
    let flags = inspect::features(crate::plan::host::invoke::live!(ops)).json;
    let id = u64::from(rel.relid);
    Ok((
        id | (u64::from(table.is_some()) << 32) | (native << 33),
        u64::from(jsonb),
        u64::from(flags & (1 << 15) != 0 || (jsonb && flags & 2 != 0)),
        schema,
    ))
}
pub fn json_literal(value: &mut [u64; 8]) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut lit = ApLit { kind: 0, b: false, num: ptr::null_mut(), s: ptr::null(), len: 0 };
    if pg::json_literal(value.as_mut_ptr().cast(), (&raw mut lit).cast())? == 0 {
        return Ok((u64::MAX, 0, 0, 0));
    }
    Ok(match lit.kind {
        b'z' => (0, 0, 0, 0),
        b's' => (1, 0, crate::pg::p2u(lit.s), lit.len as u32 as u64),
        b'b' => (2, 0, u64::from(lit.b), 0),
        b'n' => {
            let na = pg::exact_integer(lit.num.cast())?;
            (3, na.exact, na.integer as u64, 0)
        }
        _ => (u64::MAX, 0, 0, 0),
    })
}
pub fn json_path_leaf(rel: Option<&CSiftAggRel>, a1: u64, a2: u64, i1: i64) -> Result<(u64, u64, u64), SiftError> {
    let mut ap = operations::ApStarPlan::default();
    pack!(
        ap,
        p = [rel.map_or(ptr::null_mut(), |r| core::ptr::from_ref(r).cast_mut().cast()), u2p(a1)],
        u[1] = [a2],
        i = [i1]
    );
    let r = op_d(8, ap)?;
    Ok((r.action, r.value, r.flags))
}
#[derive(Debug)]
pub struct JsonMembers<'pg> {
    iterator: NodeOpt<'pg>,
}
impl<'pg> JsonMembers<'pg> {
    pub fn open(object: NodeOpt<'pg>) -> Result<Option<Self>, SiftError> {
        let it = pg::json_iter(object.as_ptr())?;
        let start = pg::json_next(it, ptr::null_mut(), 1)?;
        let count = unsafe { object.as_ptr().cast::<u32>().read_unaligned() } & 0x0fff_ffff;
        if count == 0 || start.token != 6 {
            return Ok(None);
        }
        Ok(Some(Self { iterator: unsafe { PgRef::from_raw(start.iterator) } }))
    }
    pub fn next(&mut self, value: &mut [u64; 8]) -> Result<Option<(&'pg [u8], u64)>, SiftError> {
        let key = pg::json_next(self.iterator.as_ptr(), ptr::null_mut(), 1)?;
        if key.token != 1 {
            return Ok(None);
        }
        let val = pg::json_next(key.iterator, value.as_mut_ptr().cast(), 1)?;
        let bytes = unsafe {
            self.iterator = PgRef::from_raw(val.iterator);
            sift_pg_base::guard::opt_slice(key.data.cast(), key.len as u32 as usize)
        };
        let nested = if val.kind != 18 {
            0
        } else if val.flags & 1 != 0 {
            crate::pg::p2u(val.data)
        } else {
            1
        };
        Ok(Some((bytes, nested)))
    }
}
pub fn json_root(node: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let ap = pg::json_root(read::const_value(planner_node(&node.as_ptr())), None)?;
    Ok((crate::pg::p2u(ap.root), u64::from(ap.flags & 2 != 0), ap.count as u64))
}
pub fn jsonb_json_root(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    let ap = pg::json_root(read::const_value(planner_node(&a0.as_ptr().cast())), a1)?;
    Ok(u64::from((ap.flags & 8) != 0))
}
pub fn path_vars<'pg>(
    node: NodeOpt<'pg>,
    item: &mut [u64; 12],
    arg: NodeOpt<'pg>,
) -> Result<Option<NodeOpt<'pg>>, SiftError> {
    let vars = if let Some(arg) = arg {
        let va = pg::path_vars(arg.as_ptr())?;
        if va.ok == 0 {
            return Ok(None);
        }
        unsafe { PgRef::from_raw(va.vars) }
    } else {
        None
    };
    let jp = pg::json_path(read::const_value(planner_node(&node.as_ptr())))?;
    if jp.header & 0x8000_0000 != 0 {
        return Ok(None);
    }
    pg::path_init(jp.path, item.as_mut_ptr().cast())?;
    Ok(Some(vars))
}
pub fn path_next(item: &mut [u64; 12], next: &mut [u64; 12]) -> Result<(u64, u64, u64), SiftError> {
    let step = pg::path_next(item.as_mut_ptr().cast(), next.as_mut_ptr().cast())?;
    if step.found == 0 {
        return Ok((0, 0, 0));
    }
    if step.kind == 2 {
        let key = pg::path_string(next.as_mut_ptr().cast())?;
        *item = *next;
        return Ok((1, crate::pg::p2u(key.data), key.len as u32 as u64));
    }
    let last = pg::path_has_next(next.as_mut_ptr().cast())? == 0;
    Ok((if step.current != 1 && step.kind == 4 && last { 2 } else { 0 }, 0, 0))
}
pub fn path_arg(item: &mut [u64; 12], a1: NodeOpt<'_>, o: &mut [u64; 8]) -> Result<u64, SiftError> {
    let mut cmp = [0u64; 16];
    let mut lhs = [0u64; 16];
    let mut rhs = [0u64; 16];
    let ga = pg::path_arg(item.as_mut_ptr().cast(), cmp.as_mut_ptr().cast())?;
    let is_eq = ga == 9;
    let is_ne = ga == 10;
    if !is_eq && !is_ne {
        return Ok(0);
    }
    let lr = pg::path_args(cmp.as_mut_ptr().cast(), lhs.as_mut_ptr().cast(), rhs.as_mut_ptr().cast())?;
    let mut lit = ApLit { kind: 0, b: false, num: ptr::null_mut(), s: ptr::null(), len: 0 };
    let try_side = |cur: *mut PgNode, cur_code: i64, val: *mut PgNode, lit: &mut ApLit| -> Result<bool, SiftError> {
        if cur_code != 8 {
            return Ok(false);
        }
        let hn = pg::path_has_next(cur)?;
        if hn != 0 {
            return Ok(false);
        }
        let la = pg::path_literal(val, a1.as_ptr(), core::ptr::from_mut(lit).cast())?;
        Ok(la != 0)
    };
    if !try_side(lhs.as_mut_ptr().cast(), lr.lhs, rhs.as_mut_ptr().cast(), &mut lit)?
        && !try_side(rhs.as_mut_ptr().cast(), lr.rhs, lhs.as_mut_ptr().cast(), &mut lit)?
    {
        return Ok(0);
    }
    o[1] = u64::from(is_ne);
    o[2] = u64::from(lit.kind);
    if lit.kind == b'n' {
        let na = pg::exact_integer(lit.num.cast())?;
        o[3] = na.exact;
        o[4] = na.integer as u64;
    } else {
        o[3] = 0;
        o[4] = 0;
    }
    o[5] = if lit.kind == b's' { crate::pg::p2u(lit.s) } else { 0 };
    o[6] = if lit.kind == b's' { lit.len as u32 as u64 } else { 0 };
    o[7] = u64::from(lit.b);
    Ok(1)
}
pub fn is_not(a0: NodeOpt<'_>) -> Result<NodeOpt<'_>, SiftError> {
    if pg::ast_is_not(a0.as_ptr()) != 0 {
        Ok(unsafe { PgRef::from_raw(pg::ast_not_arg(a0.as_ptr())) })
    } else {
        Ok(None)
    }
}
pub fn lookup_operator<'pg>(
    memory: McxtRef<'pg>,
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let oa = pg::lookup_operator(3802, 25, 1, c"->".as_ptr() as *mut PgNode)?;
        let result: *mut PgNode = pg::make_op(oa, 3802, 0, a0.as_ptr(), a1.as_ptr(), 0, 0, 0)?;
        unsafe { sift_pg_base::pg::planner::live(result) }
    })
}
pub fn jsonb_list_ptr(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let tag = node_tags(a0.as_ptr(), false).1;
    if tag == 33 {
        Ok(child!(a0, CoerceViaIO, arg).as_ptr() as u64)
    } else if tag == 10 {
        let ff = field!(a0, FuncExpr, funcformat.0) as u64;
        let args = child!(a0, FuncExpr, args).as_ptr();
        if ff != 0 && list_length(args.cast()) == 1 { Ok((list_ptr(args.cast(), 0)) as usize as u64) } else { Ok(0) }
    } else {
        Ok(0)
    }
}
pub fn placeholdervar_phnullingrels_fields(a0: NodeOpt<'_>) -> Result<NodeOpt<'_>, SiftError> {
    if node_tags(a0.as_ptr(), false).1 == 21 && child!(a0, PlaceHolderVar, phnullingrels).is_none() {
        Ok(child!(a0, PlaceHolderVar, phexpr))
    } else {
        Ok(None)
    }
}
pub fn string_value<'pg>(
    payload: &'pg [u8],
    key: PgRef<'_, sift_pg_sys::pg::Node>,
) -> Result<Option<&'pg [u8]>, SiftError> {
    let ks = inspect::string_value(planner_node(&key.as_ptr().cast())).as_ptr().cast::<PgNode>();
    let ap = pg::json_find(payload.as_ptr().cast_mut().cast(), ks)?;
    Ok((!ap.value.is_null()).then(|| unsafe { sift_pg_base::guard::opt_slice(ap.value.cast(), ap.size as usize) }))
}
pub fn jsonb_string_value(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    unsafe {
        let mut out = [0u64; 4];

        out[0] = {
            let s = inspect::string_value(planner_node(&a0.as_ptr().cast())).as_ptr().cast::<PgNode>();
            let len = if s.is_null() { 0 } else { CStr::from_ptr(s.cast()).to_bytes().len() };
            out[1] = len as u64;
            (s) as usize as u64
        };
        Ok(out[0])
    }
}
pub fn append_json_scan_key(
    a0: NodeOpt<'_>,
    a1: u64,
    a2: u64,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
) -> Result<(), SiftError> {
    let mut ap = operations::ApStarPlan::default();
    pack!(ap, p = [a0.as_ptr(), a3.as_ptr(), a4.as_ptr()].map(|p| p.cast::<c_void>()), u[1] = [a1, a2]);
    let _ = op_d(9, ap)?;
    Ok(())
}
pub fn aggrel_relid_fields(rel: &CSiftAggRel) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<*mut PgNode, SiftError> = {
        let idx = rel.index.cast_mut().cast::<PgNode>();
        if let Some(table) = unsafe { rel.table.as_ref() } {
            out[1] = (table.natts as i64 + 1) as u64;
            Ok(table.att_nleaves.cast_mut().cast())
        } else {
            let (cr, idx_node) = unsafe {
                (&*rel.colrel.cast::<sift_pg_col::am::index_options::CSiftColRel>(), PgRef::from_raw(idx))
            };
            let index = crate::plan::fields::required::<pg_type::IndexOptInfo>(idx_node)?;
            let nc = index.ncolumns() as u64;
            let ik = index.indexkeys().cast();
            out[1..4].copy_from_slice(&[nc, cr.json as u64, (nc as i64 + 1) as u64]);
            Ok(ik)
        }
    };
    out[0] = value? as usize as u64;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn duplicate_n<'pg>(memory: McxtRef<'pg>, bytes: &[u8]) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let s = pg::duplicate_n(bytes.as_ptr().cast(), bytes.len() as u64)?;
        let result: *mut PgNode = pg::make_string(s, 0)?;
        unsafe { sift_pg_base::pg::planner::live(result) }
    })
}
pub fn text_cstring(a0: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    unsafe {
        let mut out = [0u64; 4];

        let value: Result<u64, SiftError> = {
            let ct = field!(a0, Const, consttype) as u64;
            let cv = field!(a0, Const, constvalue) as u64;
            if ct == 25 {
                let raw = crate::pg::u64_const::<u8>(cv);
                if !raw.is_null() {
                    let b0 = *raw;
                    if (b0 & 0x01) != 0 && b0 != 0x01 {
                        let total = usize::from(b0 >> 1);
                        if total >= 1 {
                            out[1] = (total - 1) as u64;
                            return Ok((crate::plan::join::pg::u64_p(raw.add(1)), out[1], out[2]));
                        }
                    } else if (b0 & 0x03) == 0 {
                        let hdr = raw.cast::<u32>().read_unaligned();
                        let total = (hdr >> 2) as usize;
                        if total >= 4 {
                            out[1] = (total - 4) as u64;
                            return Ok((crate::plan::join::pg::u64_p(raw.add(4)), out[1], out[2]));
                        }
                    }
                }
                let ap = pg::text_to_cstring(cv)?;
                let len = if ap.is_null() { 0 } else { CStr::from_ptr(ap.cast()).to_bytes().len() };
                out[1] = len as u64;
                Ok((ap) as usize as u64)
            } else if ct == 1009 {
                let ap = pg::array_info(cv)?;
                let nd = ap.dimensions as i32;
                out[1] = if nd > 0 { ap.count as u64 } else { 0 };
                Ok(nd as u32 as u64)
            } else {
                let ap = pg::json_root(cv, None)?;
                if (ap.flags & 4) != 0 && !ap.numeric.is_null() {
                    let na = pg::exact_integer(ap.numeric)?;
                    out[1..3].copy_from_slice(&[na.exact, na.integer as u64]);
                    Ok(1)
                } else {
                    Ok(0)
                }
            }
        };
        out[0] = value?;
        Ok((out[0], out[1], out[2]))
    }
}
pub fn operator_info(a0: u64) -> Result<u64, SiftError> {
    let ap = pg::operator_info(a0)?;
    Ok(ap.function)
}
pub fn subscriptingref_refexpr_fields(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        let tag = node_tags(a0.as_ptr(), false).1;
        if tag == 37 {
            let re = child!(a0, SubscriptingRef, refexpr).as_ptr() as u64;
            let ui = child!(a0, SubscriptingRef, refupperindexpr).as_ptr() as u64;
            let ae = child!(a0, SubscriptingRef, refassgnexpr).as_ptr();
            let li = child!(a0, SubscriptingRef, reflowerindexpr).as_ptr();
            let ct = field!(a0, SubscriptingRef, refcontainertype) as u64;
            out[1..4].copy_from_slice(&[re, ui, u64::from(!ae.is_null() || !li.is_null())]);
            Ok(ct | (1u64 << 32))
        } else if tag == 46 {
            out[2] = child!(a0, ArrayExpr, elements).as_ptr() as u64;
            Ok(2u64 << 32)
        } else {
            Ok(0)
        }
    };
    out[0] = value?;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn const_value(a0: NodeOpt<'_>, i1: i64) -> Result<(u64, u64, u64), SiftError> {
    unsafe {
        let mut out = [0u64; 4];

        out[0] = {
            let cv = read::const_value(planner_node(&a0.as_ptr()));
            let da = sift_pg_base::pg::planner::array_values(cv as usize)?;
            let n = i64::from(da.count);
            if i1 < 0 || i1 >= n {
                return {
                    out[0] = 0;
                    Ok((out[0], out[1], out[2]))
                };
            }
            let isnull = *da.nulls.cast::<bool>().add(i1 as usize);
            if isnull {
                return {
                    out[0] = 0;
                    Ok((out[0], out[1], out[2]))
                };
            }
            let d = core::ptr::read_unaligned(da.values.cast::<u64>().add(i1 as usize));
            let ta = pg::text_to_cstring(d)?;
            let len = if ta.is_null() { 0 } else { CStr::from_ptr(ta.cast()).to_bytes().len() };
            out[1..3].copy_from_slice(&[(ta) as usize as u64, len as u64]);
            1
        };
        Ok((out[0], out[1], out[2]))
    }
}
pub fn family_member() -> Result<u64, SiftError> {
    pg::family_member(1976, 20, 20, 3)
}
pub fn member(rel: Option<&CSiftAggRel>, i1: i64) -> Result<u64, SiftError> {
    Ok(u64::from(rel.is_some_and(|r| crate::plan::host::client::bitmap(r.notnull.cast_mut().cast()).member(i1 as i32))))
}
pub fn subscriptingref_refcontainertype(a0: u64) -> Result<u64, SiftError> {
    Ok(u64::from(
        node_tags(u2p(a0), false).1 == 37
            && crate::plan::fields::typed::<pg_type::SubscriptingRef>(super::super::ast::node_u64(a0))
                .map_or(0, |v| v.refcontainertype() as u64)
                == 3802,
    ))
}
pub(crate) use pg::make_integer;
pub fn coll_det(a0: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::agg_coll_det(a0)?))
}
pub(crate) use pg::json_datum;
pub fn text_with_len<'pg>(memory: McxtRef<'pg>, bytes: &[u8]) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let result: *mut PgNode = pg::text_with_len(bytes.as_ptr().cast_mut().cast(), bytes.len() as i64)?;
        unsafe { sift_pg_base::pg::planner::live(result) }
    })
}
