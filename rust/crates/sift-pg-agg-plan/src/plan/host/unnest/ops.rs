use super::{p2u, u2p};
use crate::abi::consts::ARRAY_SUBLINK;
use crate::plan::host::client::{SiftApArgs, fd_get, fd_set, fd_set_batch, list_ptr};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{host_op, new_node};
use crate::plan::host::inspect;
use crate::plan::host::pg_leaf;
use crate::plan::unnest::host::requests;
use sift_host::SiftError;

fn ast_make_or_set(op: u32, r: &mut requests::EditNode) -> Result<(), SiftError> {
    let k = r.i32s[0];
    if op == 35 {
        match k {
            1 => {
                let sl = pg_leaf::make_or_copy(19, core::ptr::null_mut())?;
                fd_set_batch(
                    sl,
                    [
                        (FD_SUBLINK_SUBLINKTYPE, u64::from(ARRAY_SUBLINK)),
                        (FD_SUBLINK_SUBSELECT, p2u(r.arg1)),
                        (FD_SUBLINK_LOCATION, i64::from(r.i32s[1]) as u64),
                    ],
                );
                let sa = pg_leaf::make_or_copy(18, core::ptr::null_mut())?;
                let oc = pg_leaf::operator_info(u64::from(r.u32s[0]))?;
                let opfunc = oc.function;
                let lhs = pg_leaf::ast_copy(r.arg0)?;
                let args = pg_leaf::list2(lhs, sl)?;
                fd_set_batch(
                    sa,
                    [
                        (FD_SCALARARRAYOPEXPR_OPNO, u64::from(r.u32s[0])),
                        (FD_SCALARARRAYOPEXPR_OPFUNCID, opfunc),
                        (FD_SCALARARRAYOPEXPR_USEOR, 1),
                        (FD_SCALARARRAYOPEXPR_INPUTCOLLID, u64::from(r.u32s[1])),
                    ],
                );
                fd_set_batch(
                    sa,
                    [
                        (FD_SCALARARRAYOPEXPR_ARGS, p2u(args)),
                        (FD_SCALARARRAYOPEXPR_LOCATION, i64::from(r.i32s[1]) as u64),
                    ],
                );
                r.arg0 = sa;
            }
            2 => {
                let nt = new_node(
                    9,
                    [
                        (FD_NULLTEST_ARG, p2u(r.arg0)),
                        (FD_NULLTEST_NULLTESTTYPE, i64::from(r.i32s[1]) as u64),
                        (FD_NULLTEST_LOCATION, (-1i64) as u64),
                    ],
                )?;
                r.arg0 = nt;
            }
            3 => {
                let w = new_node(
                    12,
                    [
                        (FD_CASEWHEN_EXPR, p2u(r.arg0)),
                        (FD_CASEWHEN_RESULT, p2u(r.arg1)),
                    ],
                )?;
                let c = pg_leaf::make_or_copy(11, core::ptr::null_mut())?;
                let wl = pg_leaf::list1(w)?;
                fd_set_batch(
                    c,
                    [
                        (FD_CASEEXPR_CASETYPE, u64::from(r.u32s[0])),
                        (FD_CASEEXPR_ARGS, p2u(wl)),
                        (FD_CASEEXPR_DEFRESULT, p2u(r.arg2)),
                    ],
                );
                r.arg0 = c;
            }
            4 => {
                let rtr = pg_leaf::make_or_copy(3, core::ptr::null_mut())?;
                fd_set(rtr, FD_RANGETBLREF_RTINDEX, u64::from(r.u32s[0]));
                r.arg0 = rtr;
            }
            5 => {
                let rte = pg_leaf::make_or_copy(2, core::ptr::null_mut())?;
                fd_set_batch(
                    rte,
                    [
                        (FD_RANGETBLENTRY_RTEKIND, 1), // RTE_SUBQUERY
                        (FD_RANGETBLENTRY_ALIAS, p2u(r.arg0)),
                        (FD_RANGETBLENTRY_EREF, p2u(r.arg1)),
                        (FD_RANGETBLENTRY_LATERAL, 1),
                    ],
                );
                fd_set_batch(
                    rte,
                    [
                        (FD_RANGETBLENTRY_INFROMCL, 1),
                        (FD_RANGETBLENTRY_SUBQUERY, p2u(r.arg2)),
                    ],
                );
                r.arg0 = rte;
            }
            _ => {}
        }
        return Ok(());
    }
    match k {
        1 => {
            if (r.u32s[1] & 1) != 0 {
                fd_set(r.arg0, FD_VAR_VARNO, r.i32s[1] as u32 as u64);
            }
            if (r.u32s[1] & 2) != 0 {
                fd_set(r.arg0, FD_VAR_VARNOSYN, r.i32s[2] as u32 as u64);
            }
            if r.i32s[3] != 0 {
                let cur = fd_get(r.arg0, FD_VAR_VARLEVELSUP) as u32;
                fd_set(
                    r.arg0,
                    FD_VAR_VARLEVELSUP,
                    u64::from(cur.wrapping_add(r.i32s[3] as u32)),
                );
            }
            if r.i32s[4] == 1 {
                fd_set(r.arg0, FD_VAR_VARNULLINGRELS, 0);
            } else if r.i32s[4] == 2 {
                let cur = u2p(fd_get(r.arg0, FD_VAR_VARNULLINGRELS));
                let nw = pg_leaf::bms_del_member(cur, i64::from(r.u32s[0] as i32))?;
                fd_set(r.arg0, FD_VAR_VARNULLINGRELS, p2u(nw));
            }
        }
        2 => {
            if r.u32s[0] > 0 {
                let cur = u2p(fd_get(r.arg0, FD_PLACEHOLDERVAR_PHNULLINGRELS));
                let nw = pg_leaf::bms_del_member(cur, i64::from(r.u32s[0] as i32))?;
                fd_set(r.arg0, FD_PLACEHOLDERVAR_PHNULLINGRELS, p2u(nw));
            }
            if !r.arg1.is_null() {
                fd_set(r.arg0, FD_PLACEHOLDERVAR_PHEXPR, p2u(r.arg1));
            }
        }
        3 => {
            if r.u32s[0] != 0 {
                fd_set(r.arg0, FD_OPEXPR_OPNO, u64::from(r.u32s[0]));
            }
            if r.u32s[1] != 0 {
                fd_set(r.arg0, FD_OPEXPR_OPFUNCID, u64::from(r.u32s[1]));
            }
            if !r.arg1.is_null() {
                fd_set(r.arg0, FD_OPEXPR_ARGS, p2u(r.arg1));
            }
        }
        4 => {
            let args = u2p(fd_get(r.arg0, FD_SCALARARRAYOPEXPR_ARGS));
            crate::plan::host::client::list_replace(args.cast(), 0, r.arg1);
        }
        5 => fd_set(r.arg0, FD_BOOLEXPR_ARGS, p2u(r.arg1)),
        6 => fd_set(r.arg0, FD_NULLTEST_ARG, p2u(r.arg1)),
        7 => {
            fd_set(r.arg0, FD_AGGREF_AGGFILTER, p2u(r.arg1));
            if !r.arg2.is_null() {
                let args = u2p(fd_get(r.arg0, FD_AGGREF_ARGS));
                let tle = u2p(list_ptr(args.cast(), 0));
                fd_set(tle, FD_TARGETENTRY_EXPR, p2u(r.arg2));
            }
        }
        8 => {
            for (flag, field, value) in [
                (1, FD_QUERY_JOINTREE, p2u(r.arg1)),
                (2, FD_QUERY_HASSUBLINKS, u64::from(r.i32s[2] != 0)),
                (4, FD_QUERY_TARGETLIST, p2u(r.arg2)),
                (8, FD_QUERY_LIMITCOUNT, p2u(r.arg3)),
            ] {
                if r.i32s[1] & flag != 0 {
                    fd_set(r.arg0, field, value);
                }
            }
            if (r.i32s[1] & 16) != 0 {
                let jt = u2p(fd_get(r.arg0, FD_QUERY_JOINTREE));
                fd_set(jt, FD_FROMEXPR_QUALS, p2u(r.arg4));
            }
        }
        9 => {
            if (r.i32s[1] & 1) != 0 {
                fd_set(r.arg0, FD_RANGETBLENTRY_INFROMCL, u64::from(r.i32s[2] != 0));
            }
            if (r.i32s[1] & 2) != 0 {
                fd_set(
                    r.arg0,
                    FD_RANGETBLENTRY_PERMINFOINDEX,
                    r.i32s[3] as u32 as u64,
                );
            }
            if (r.i32s[1] & 4) != 0 {
                fd_set(r.arg0, FD_RANGETBLENTRY_JOINTYPE, r.i32s[4] as u32 as u64);
            }
        }
        10 => fd_set(r.arg0, FD_JOINEXPR_QUALS, p2u(r.arg1)),
        11 => {
            let args = u2p(fd_get(r.arg0, FD_OPEXPR_ARGS));
            crate::plan::host::client::list_replace(args.cast(), 0, r.arg1);
        }
        _ => {}
    }
    Ok(())
}

impl requests::Equal {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::ast_equal(r.arg0, r.arg1)?;
        Ok(r)
    }
}

impl requests::CopyNode {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::ast_copy(r.arg0)?;
        Ok(r)
    }
}

impl requests::ExpressionInfo {
    pub(crate) fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::expression_info(r.arg0)?;
        r.u64s[0] = match op {
            3 => a.ty,
            4 => a.typmod as u64,
            5 => a.collation,
            _ => a.input_collation,
        };

        Ok(r)
    }
}

impl requests::StripRelabel {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::ast_strip_relabel(r.arg0);
        Ok(r)
    }
}

impl requests::FunctionArgs {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::ast_func_args(r.arg0)?;
        Ok(r)
    }
}

impl requests::MakeValue {
    pub(crate) fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        let [first, second, ..] = r.u32s;
        let [index, modifier, ..] = r.i32s;
        r.arg0 = if op == 10 {
            pg_leaf::make_var(
                first.into(),
                index.into(),
                second.into(),
                modifier.into(),
                r.u32s[2].into(),
                r.u32s[3].into(),
            )?
        } else {
            pg_leaf::make_const(
                first.into(),
                index.into(),
                second.into(),
                modifier.into(),
                r.u64s[0],
                u64::from(r.i32s[2] != 0),
                u64::from(r.i32s[3] != 0),
            )?
        };

        Ok(r)
    }
}

impl requests::BooleanConstant {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::bool_const(u64::from(r.i32s[0] != 0), u64::from(r.i32s[1] != 0))?;

        Ok(r)
    }
}

impl requests::NullConstant {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::null_const(
            u64::from(r.u32s[0]),
            i64::from(r.i32s[0]),
            u64::from(r.u32s[1]),
        )?;

        Ok(r)
    }
}

impl requests::BooleanExpression {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::bool_expr(i64::from(r.i32s[0]), r.arg0, i64::from(r.i32s[1]))?;

        Ok(r)
    }
}

impl requests::MakeOperator {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::make_op(
            u64::from(r.u32s[0]),
            u64::from(r.u32s[1]),
            u64::from(r.i32s[0] != 0),
            r.arg0,
            r.arg1,
            u64::from(r.u32s[2]),
            u64::from(r.u32s[3]),
            i64::from(r.i32s[1]),
        )?;

        Ok(r)
    }
}

impl requests::ImplicitAnd {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::ast_ands_implicit(r.arg0)?;
        Ok(r)
    }
}

impl requests::ExplicitAnd {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::ast_ands_explicit(r.arg0)?;
        Ok(r)
    }
}

impl requests::FromExpression {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::from_expr(r.arg0, r.arg1)?;

        Ok(r)
    }
}

impl requests::TargetEntry {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::target_entry(
            r.arg0,
            i64::from(r.i32s[0]),
            r.arg1,
            0,
            i64::from(r.i32s[1]),
        )?;

        Ok(r)
    }
}

impl requests::MakeString {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::make_string(r.arg0, 1)?;

        Ok(r)
    }
}

impl requests::VarClause {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::ast_var_clause(r.arg0, i64::from(r.i32s[0]))?;
        Ok(r)
    }
}

impl requests::VarNumbers {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::ast_varnos(r.arg1, r.arg0)?;
        Ok(r)
    }
}

impl requests::LevelVars {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::ast_varnos_at_level(r.arg1, r.arg0, i64::from(r.i32s[0]))?;
        Ok(r)
    }
}

impl requests::EntryByNumber {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::ast_tle_by_resno(r.arg0, i64::from(r.i32s[0]));
        Ok(r)
    }
}

impl requests::ChangeVars {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let r = self;
        pg_leaf::ast_change_vars(
            r.arg0,
            u64::from(r.u32s[0]),
            u64::from(r.u32s[1]),
            i64::from(r.i32s[0]),
        )?;

        Ok(r)
    }
}

impl requests::FixOperators {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let r = self;
        pg_leaf::ast_fix_ops(r.arg0)?;

        Ok(r)
    }
}

impl requests::Volatile {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::ast_volatile(r.arg0)?;
        Ok(r)
    }
}

impl requests::Subplans {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::ast_subplans(r.arg0)?;
        Ok(r)
    }
}

impl requests::Aggregates {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::ast_agg(r.arg0)?;
        Ok(r)
    }
}

impl requests::Windows {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::ast_window(r.arg0)?;
        Ok(r)
    }
}

impl requests::Sublinks {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::ast_sublink(r.arg0)?;
        Ok(r)
    }
}

impl requests::Children {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::walk_expr_children(r.arg0)?;
        Ok(r)
    }
}

impl requests::Mutate {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = match r.i32s[0] {
            0 => pg_leaf::mutate_expr(r.arg0, r.arg1, r.arg2)?,
            1 => pg_leaf::mutate_query(r.arg0, r.arg1, r.arg2, r.i32s[1])?,
            _ => pg_leaf::short_mutate(r.arg0, r.arg1, r.arg2, r.arg3.cast(), r.arg4)?,
        };

        Ok(r)
    }
}

impl requests::Walk {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = if r.i32s[0] == 0 {
            pg_leaf::walk_expr(r.arg0, r.arg1, r.arg2)?
        } else {
            pg_leaf::walk_query(r.arg0, r.arg1, r.arg2, r.i32s[1])?
        };

        Ok(r)
    }
}

impl requests::EditNode {
    pub(crate) fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        ast_make_or_set(op, &mut r)?;
        Ok(r)
    }
}

impl requests::CheckStack {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let r = self;
        pg_leaf::ast_check_stack()?;

        Ok(r)
    }
}

impl requests::ExpandRte {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let out = pg_leaf::ast_expand_rte(r.arg0, i64::from(r.i32s[0]))?;
        r.arg0 = out.names;
        r.arg1 = out.columns;

        Ok(r)
    }
}

impl requests::Permissions {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::ast_permissions(r.arg0, r.arg1)?;
        Ok(r)
    }
}

impl requests::BaseType {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::type_base(r.u32s[0])?;
        Ok(r)
    }
}

impl requests::ElementType {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::type_element(r.u32s[0])?;
        Ok(r)
    }
}

impl requests::ArrayType {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::type_array(r.u32s[0])?;
        Ok(r)
    }
}

impl requests::OperatorInfo {
    pub(crate) fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::operator_info(u64::from(r.u32s[0]))?;
        match op {
            4 => r.u64s[0] = a.function,
            5 => r.u64s[0] = a.commutator,
            6 => r.u64s[0] = a.negator,
            8 => r.arg0 = a.name,
            _ => r.u64s[0] = a.strict,
        }

        Ok(r)
    }
}

impl requests::FunctionInfo {
    pub(crate) fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::function_info(u64::from(r.u32s[0]))?;
        r.u64s[0] = match op {
            7 => a.result_type,
            12 => a.strict,
            _ => a.volatility as u8 as i8 as i64 as u64,
        };

        Ok(r)
    }
}

impl requests::Deterministic {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::deterministic(r.u32s[0])?;
        Ok(r)
    }
}

impl requests::JoinSupport {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::join_support(u64::from(r.u32s[0]), u64::from(r.u32s[1]))?;
        r.u64s[0] = (a.flags >> 1) & 1;

        Ok(r)
    }
}

impl requests::TypeLayout {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::type_layout(r.u32s[0])?;
        r = Self::default();
        r.i32s[0] = a.len as i32;
        r.i32s[1] = a.byval as i32;
        r.i32s[2] = a.align as i32;

        Ok(r)
    }
}

impl requests::TypeCache {
    pub(crate) fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::type_cache(u64::from(r.u32s[0]), if op == 15 { 1 } else { 0x200 })?;
        r.u64s[0] = if op == 15 { a.eq } else { a.btree_family };

        Ok(r)
    }
}

impl requests::BtreeClass {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::btree_class(r.u32s[0])?;
        let opc = a;
        let a = pg_leaf::opclass_family(opc as u32)?;
        r.u64s[0] = a;

        Ok(r)
    }
}

impl requests::BtreeFamily {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::btree_family(r.u32s[0])?;
        Ok(r)
    }
}

impl requests::OperatorStrategy {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::operator_strategy(u64::from(r.u32s[0]), u64::from(r.u32s[1]))?;
        Ok(r)
    }
}

impl requests::FamilyMember {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::family_member(
            u64::from(r.u32s[0]),
            u64::from(r.u32s[1]),
            u64::from(r.u32s[2]),
            i64::from(r.i32s[0]),
        )?;
        r.u64s[0] = a;

        Ok(r)
    }
}

impl requests::AttributeLayout {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::attribute_layout(u64::from(r.u32s[0]), i64::from(r.i32s[0]))?;
        r.u32s[0] = a.ty as u32;
        r.i32s[0] = a.typmod as i32;
        r.u32s[1] = a.collation as u32;

        Ok(r)
    }
}

impl requests::AttributeName {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::lookup_operator(u64::from(r.u32s[0]), u64::from(r.u32s[1]), 1, r.arg0)?;
        r.u64s[0] = a;

        Ok(r)
    }
}

impl requests::PageCost {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.f64s[0] = pg_leaf::page_costs(u64::from(r.u32s[0]))?.random;
        Ok(r)
    }
}

impl requests::HasSubclass {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = pg_leaf::has_subclass(u64::from(r.u32s[0]))?;
        Ok(r)
    }
}

impl requests::RelationInfo {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let relation_info = inspect::relation_info(r.arg0);
        r.u64s[0] = relation_info.oid;

        Ok(r)
    }
}

impl requests::IndexPredicate {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::index_predicate(r.arg0)?;
        r.arg0 = a;

        Ok(r)
    }
}

impl requests::Strategies {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = crate::plan::host::inlines::sift_op_strategies(u64::from(r.u32s[0]))?;
        Ok(r)
    }
}

impl requests::WorkLimit {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let settings = crate::plan::host::snapshot::plan_limits();
        r.u64s[0] = settings.in_elems;

        Ok(r)
    }
}

impl requests::PlannerSettings {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let settings = crate::plan::host::snapshot::planner_settings();
        let mut r = Self::default();
        r.f64s[..2].copy_from_slice(&[settings.operator_cost, settings.tuple_cost]);
        r.i64s[0] = settings.work_mem;
        r.u32s[0] =
            (u32::from((settings.flags & 8) != 0)) | (u32::from((settings.flags & 128) != 0) << 1);

        Ok(r)
    }
}

impl requests::ClampRows {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::clamp_rows(r.f64s[0])?;
        r.f64s[0] = a;

        Ok(r)
    }
}

impl requests::QualCost {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::qual_cost(r.arg0, r.arg1.cast(), 0)?;
        r = Self::default();
        r.f64s[..2].copy_from_slice(&[a.startup, a.per_tuple]);

        Ok(r)
    }
}

impl requests::Selectivity {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::clauselist_selectivity(
            r.arg0.cast(),
            r.arg1,
            i64::from(r.i32s[0]),
            i64::from(r.i32s[1]),
            core::ptr::null_mut(),
        )?;
        r.f64s[0] = a;

        Ok(r)
    }
}

impl requests::VariableStats {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let a = pg_leaf::variable_stats(r.arg0, r.arg1, 1, r.f64s[0])?;
        r.f64s[0] = a.value;

        Ok(r)
    }
}

impl requests::CatalogCheck {
    pub(crate) fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = SiftApArgs::default();
        a.u[0] = 12;
        a.u[1] = match op {
            34 => 58,
            35 => 59,
            _ => 60,
        };
        host_op!(
            a,
            unnest_plan,
            u[2] = [u64::from(r.u32s[0])],
            p = [r.arg0, r.arg1]
        )?;
        r.u64s[0] = a.u[0];

        Ok(r)
    }
}
