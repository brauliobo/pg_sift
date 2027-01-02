//! Fast-path AST inspection, store-feature, procedure, and ILE type/operator helpers (ported from `postgres/ast/fast.c`).
use crate::plan::abi::scope::CSiftScopeOpsPrefix;
use crate::plan::expr::jsonb_check::sift_agg_jsonb_srf_want_type;
use crate::plan::host::pg::{pg_direct, pg_plain};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_sys::pg::{
    self as sys, Aggref, BoolExpr, Const, FuncExpr, Node, NodeTag, OpExpr, Param, RelabelType, ScalarArrayOpExpr, Var,
    exprCollation, exprInputCollation, exprType, exprTypmod, get_base_element_type, get_compatible_hash_operators,
    get_mergejoin_opfamilies, get_multirange_range, get_op_hash_functions, get_opfamily_proc, get_range_subtype,
    get_typsubscript, get_typtype, getBaseType, op_input_types, type_is_multirange, type_is_range,
};
use sift_plan_ir::host_inspect_records::ApStoreFeatures;
use sift_plan_ir::pg_ext_types::{ApExpressionInfo, ApProcedure};

type Ptr = *mut PgNode;

unsafe extern "C" {
    fn sift_ap_lookup_proc_row(
        oid: u32,
        flags: &mut u64,
        namespace: &mut u64,
        is_gen_series: &mut u64,
        found: &mut bool,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
}

const fn is_polymorphic_type(oid: u32) -> bool {
    matches!(oid, 2277 | 2283 | 2776 | 3500 | 3831 | 4537 | 4538 | 5077 | 5078 | 5079 | 5080)
}

pg_direct!(pub(crate) expression_info(node: Ptr) -> ApExpressionInfo => {
    if !node.is_null() {
        match (*node.cast::<Node>()).type_ {
            NodeTag::T_Var => {
                let v = &*node.cast::<Var>();
                return ApExpressionInfo { ty: u64::from(v.vartype), collation: u64::from(v.varcollid), input_collation: 0, typmod: i64::from(v.vartypmod) };
            }
            NodeTag::T_Const => {
                let c = &*node.cast::<Const>();
                return ApExpressionInfo { ty: u64::from(c.consttype), collation: u64::from(c.constcollid), input_collation: 0, typmod: i64::from(c.consttypmod) };
            }
            NodeTag::T_Param => {
                let p = &*node.cast::<Param>();
                return ApExpressionInfo { ty: u64::from(p.paramtype), collation: u64::from(p.paramcollid), input_collation: 0, typmod: i64::from(p.paramtypmod) };
            }
            NodeTag::T_OpExpr | NodeTag::T_DistinctExpr | NodeTag::T_NullIfExpr => {
                let o = &*node.cast::<OpExpr>();
                if o.opresulttype != 0 {
                    return ApExpressionInfo { ty: u64::from(o.opresulttype), collation: u64::from(o.opcollid), input_collation: u64::from(o.inputcollid), typmod: -1 };
                }
            }
            NodeTag::T_FuncExpr => {
                let f = &*node.cast::<FuncExpr>();
                if f.funcformat == sys::CoercionForm::COERCE_EXPLICIT_CALL {
                    return ApExpressionInfo { ty: u64::from(f.funcresulttype), collation: u64::from(f.funccollid), input_collation: u64::from(f.inputcollid), typmod: -1 };
                }
            }
            NodeTag::T_RelabelType => {
                let r = &*node.cast::<RelabelType>();
                return ApExpressionInfo { ty: u64::from(r.resulttype), collation: u64::from(r.resultcollid), input_collation: 0, typmod: i64::from(r.resulttypmod) };
            }
            NodeTag::T_BoolExpr | NodeTag::T_NullTest | NodeTag::T_BooleanTest => {
                let _ = core::mem::size_of::<BoolExpr>();
                return ApExpressionInfo { ty: u64::from(sys::BOOLOID), collation: 0, input_collation: 0, typmod: -1 };
            }
            NodeTag::T_ScalarArrayOpExpr => {
                let s = &*node.cast::<ScalarArrayOpExpr>();
                return ApExpressionInfo { ty: u64::from(sys::BOOLOID), collation: 0, input_collation: u64::from(s.inputcollid), typmod: -1 };
            }
            NodeTag::T_Aggref => {
                let a = &*node.cast::<Aggref>();
                return ApExpressionInfo { ty: u64::from(a.aggtype), collation: u64::from(a.aggcollid), input_collation: u64::from(a.inputcollid), typmod: -1 };
            }
            _ => {}
        }
    }
    let n = node.cast::<Node>();
    ApExpressionInfo {
        ty: u64::from(exprType(n)),
        collation: u64::from(exprCollation(n)),
        input_collation: u64::from(exprInputCollation(n)),
        typmod: i64::from(exprTypmod(n)),
    }
});

pg_direct!(pub(crate) lookup_procedure(oid: u64) -> ApProcedure => {
    let fn_oid = oid as u32;
    let json_build = u64::from((*sift_pg_base::pg::externs::sift_catalog()).json_build_object_func);
    if fn_oid == 0 {
        return ApProcedure { found: 0, flags: 0, namespace: 0, json_builder: json_build, series: 0 };
    }
    let (mut flags, mut ns, mut is_gs, mut found) = (0u64, 0u64, 0u64, false);
    sift_pg_base::pg::frame::global::result(|| {
        sift_pg_base::host_result!(sift_ap_lookup_proc_row(fn_oid, &mut flags, &mut ns, &mut is_gs, &mut found))
    });
    if !found {
        return ApProcedure { found: 0, flags: 0, namespace: 0, json_builder: json_build, series: 0 };
    }
    if !sift_agg_jsonb_srf_want_type(fn_oid).is_null() {
        flags |= 32;
    }
    ApProcedure { found: 1, flags, namespace: ns, json_builder: json_build, series: is_gs }
});

pg_plain!(pub(crate) features(p: Option<&CSiftStoreOps>) -> ApStoreFeatures => {
    let Some(ops) = p else {
        return ApStoreFeatures { zone: 0, order: 0, json: 0, scope: 0 };
    };
    let zone = ops.zone.as_ref().map_or(0, |z| {
        u64::from(z.table_text)
            | (u64::from(z.table_star) << 1)
            | (u64::from(z.table_json) << 2)
            | (u64::from(z.batch_cols as u32) << 32)
    });
    let order = ops.order.as_ref().map_or(0, |o| {
        u64::from(o.rows_serves)
            | (u64::from(o.scan_rows.is_some()) << 8)
            | (u64::from(o.walk_rows.is_some()) << 9)
            | (u64::from(o.lead_att.is_some()) << 10)
    });
    let jsonb = ops.jsonb.as_ref().map_or(0, |j| {
        u64::from(j.exact_values)
            | (u64::from(j.doc_presence) << 1)
            | (u64::from(j.int_casts) << 2)
            | (u64::from(j.unnest_raise_rows) << 3)
            | (u64::from(!j.unnest_par.is_null()) << 4)
            | (u64::from(j.unnest_keys) << 5)
            | (u64::from(j.array_length) << 6)
            | (u64::from(!j.paths_exact.is_null()) << 7)
            | (u64::from(j.path_declared.is_some()) << 8)
            | (u64::from(j.table_elems) << 9)
            | (u64::from(j.row_quals) << 10)
            | (u64::from(j.streams) << 11)
            | (u64::from(j.where_flags) << 12)
            | (u64::from(!j.float8_paths_bounded.is_null()) << 13)
            | (u64::from(j.key_leaf.is_some()) << 14)
    });
    let sc = ops.scope.cast::<CSiftScopeOpsPrefix>().as_ref();
    let parallel = u64::from(!ops.par.is_null())
        | (u64::from(sc.is_some_and(|s| s.topk_paths.is_some())) << 1)
        | (u64::from(ops.cached_open.is_some()) << 2)
        | (u64::from(sc.is_some()) << 3);
    ApStoreFeatures { zone, order, json: jsonb, scope: parallel }
});

pg_direct!(pub(crate) ile_type_info(arg0: u64, arg1: u64) -> u64 => {
    let oid = arg1 as u32;
    let mut elem = 0u32;
    match arg0 {
        0 => u64::from(get_typtype(oid) as u8),
        1 => u64::from(get_range_subtype(oid)),
        2 => u64::from(get_multirange_range(oid)),
        3 => u64::from(type_is_range(oid)),
        4 => u64::from(type_is_multirange(oid)),
        5 => u64::from(get_base_element_type(oid) != 0),
        6 => u64::from(get_typsubscript(oid, &mut elem)),
        7 => u64::from(is_polymorphic_type(oid)),
        _ => u64::from(getBaseType(oid)),
    }
});

pg_direct!(pub(crate) ile_operators(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64) -> [u64; 4] => {
    let op = arg1 as u32;
    let (mut a, mut b) = (0u32, 0u32);
    match arg0 {
        0 => {
            let rv = u64::from(get_op_hash_functions(op, &mut a, &mut b));
            [rv, u64::from(a), u64::from(b), 0]
        }
        1 => {
            let rv = u64::from(get_compatible_hash_operators(op, ptr::null_mut(), &mut b));
            [rv, u64::from(b), 0, 0]
        }
        2 => {
            op_input_types(op, &mut a, &mut b);
            [u64::from(a), u64::from(b), 0, 0]
        }
        3 => [get_mergejoin_opfamilies(op).addr() as u64, 0, 0, 0],
        _ => [u64::from(get_opfamily_proc(op, arg2 as u32, arg3 as u32, arg4 as i16)), 0, 0, 0],
    }
});
