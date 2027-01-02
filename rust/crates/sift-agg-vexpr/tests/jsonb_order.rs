use std::convert::Infallible;

use sift_agg_vexpr::ast::{EK_VAR, OID_INT4, OpOrFuncInfo, PgAstHost, PgPtr, RteInfo, VarInfo};
use sift_agg_vexpr::jsonb_order::{AggSpecReads, JsonOrderHost, JsonOrderPlanMeta, json_cast_order_ok};

const EK_CONST: u32 = 2;
const EK_OP: u32 = 3;

const OP: PgPtr = 1;
const VAR: PgPtr = 2;
const CONST_TRUE: PgPtr = 3;
const OP_ARGS: PgPtr = 10;
const QUALS: PgPtr = 11;
const FILTERS: PgPtr = 12;

struct PrefixHost {
    op_args: Vec<PgPtr>,
    read_leaf: i32,
}

impl PgAstHost for PrefixHost {
    type Err = Infallible;

    fn expr_kind(&mut self, n: PgPtr) -> Result<u32, Infallible> {
        Ok(match n {
            OP => EK_OP,
            VAR => EK_VAR,
            CONST_TRUE => EK_CONST,
            _ => 0,
        })
    }
    fn strip_relabel(&mut self, n: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(n)
    }
    fn equal_nodes(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Infallible> {
        Ok(a == b)
    }
    fn expr_type(&mut self, _: PgPtr) -> Result<u32, Infallible> {
        Ok(OID_INT4)
    }
    fn base_type(&mut self, oid: u32) -> Result<u32, Infallible> {
        Ok(oid)
    }
    fn coll_det(&mut self, _: u32) -> Result<bool, Infallible> {
        Ok(true)
    }
    fn list_len(&mut self, l: PgPtr) -> Result<usize, Infallible> {
        Ok(match l {
            OP_ARGS => self.op_args.len(),
            QUALS | FILTERS => 1,
            _ => 0,
        })
    }
    fn list_nth(&mut self, l: PgPtr, i: usize) -> Result<PgPtr, Infallible> {
        Ok(match (l, i) {
            (OP_ARGS, idx) => self.op_args[idx],
            (QUALS, 0) => OP,
            (FILTERS, 0) => QUALS,
            _ => 0,
        })
    }
    fn list_nth_int(&mut self, _: PgPtr, _: usize) -> Result<i32, Infallible> {
        Ok(0)
    }
    fn list_nth_oid(&mut self, _: PgPtr, _: usize) -> Result<u32, Infallible> {
        Ok(0)
    }
    fn list_append(&mut self, l: PgPtr, _: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(l)
    }
    fn list_concat(&mut self, a: PgPtr, _: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(a)
    }
    fn list_copy(&mut self, l: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(l)
    }
    fn list_copy_tail(&mut self, l: PgPtr, _: usize) -> Result<PgPtr, Infallible> {
        Ok(l)
    }
    fn list_cons(&mut self, _: PgPtr, l: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(l)
    }
    fn list_free(&mut self, _: PgPtr) -> Result<(), Infallible> {
        Ok(())
    }
    fn var_info(&mut self, _: PgPtr) -> Result<VarInfo, Infallible> {
        Ok(VarInfo { varattno: 1, vartype: OID_INT4, vartypmod: -1, ..VarInfo::default() })
    }
    fn op_or_func_info(&mut self, _: PgPtr) -> Result<OpOrFuncInfo, Infallible> {
        Ok(OpOrFuncInfo { args: OP_ARGS, nargs: self.op_args.len(), ..OpOrFuncInfo::default() })
    }
    fn not_arg(&mut self, _: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(0)
    }
    fn bool_args(&mut self, _: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(0)
    }
    fn nulltest_info(&mut self, _: PgPtr) -> Result<(bool, bool, PgPtr), Infallible> {
        Ok((false, false, 0))
    }
    fn const_text_eq(&mut self, _: PgPtr, _: &str) -> Result<bool, Infallible> {
        Ok(false)
    }
    fn const_is_empty_jsonb(&mut self, _: PgPtr) -> Result<bool, Infallible> {
        Ok(false)
    }
    fn cstr_eq(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Infallible> {
        Ok(a == b)
    }
    fn doc_chain(&mut self, expr: PgPtr) -> Result<(PgPtr, PgPtr), Infallible> {
        Ok((expr, 0))
    }
    fn query_rtable(&mut self, _: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(0)
    }
    fn query_tlist(&mut self, _: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(0)
    }
    fn query_ctelist(&mut self, _: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(0)
    }
    fn query_has_setops(&mut self, _: PgPtr) -> Result<bool, Infallible> {
        Ok(false)
    }
    fn query_has_sublinks(&mut self, _: PgPtr) -> Result<bool, Infallible> {
        Ok(false)
    }
    fn rte_info(&mut self, _: PgPtr) -> Result<RteInfo, Infallible> {
        Ok(RteInfo::default())
    }
    fn rtf_single_funcexpr(&mut self, _: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(0)
    }
    fn cte_info(&mut self, _: PgPtr) -> Result<(PgPtr, bool, PgPtr), Infallible> {
        Ok((0, false, 0))
    }
    fn tle_by_resno(&mut self, _: PgPtr, _: i16) -> Result<(bool, PgPtr), Infallible> {
        Ok((false, 0))
    }
    fn rte_clear_functions(&mut self, _: PgPtr) -> Result<(), Infallible> {
        Ok(())
    }
}

impl JsonOrderHost for PrefixHost {
    fn plan_meta(&mut self, _: PgPtr) -> Result<JsonOrderPlanMeta, Infallible> {
        Ok(JsonOrderPlanMeta { naggs: 1, nfilters: 1, filter_list: FILTERS, ..JsonOrderPlanMeta::default() })
    }
    fn key_read_info(&mut self, _: PgPtr, _: usize) -> Result<(i32, u32), Infallible> {
        Ok((-1, 0))
    }
    fn agg_read_info(&mut self, _: PgPtr, _: usize) -> Result<AggSpecReads, Infallible> {
        Ok(AggSpecReads { fclause: 1, arg_read: self.read_leaf, arg_typid: OID_INT4, ..AggSpecReads::default() })
    }
    fn derive_src_read(&mut self, _: PgPtr, _: usize) -> Result<(i32, u32), Infallible> {
        Ok((-1, 0))
    }
    fn derive_reads(&mut self, _: PgPtr, _: i32) -> Result<Vec<i32>, Infallible> {
        Ok(Vec::new())
    }
    fn rcol_read_info(&mut self, _: PgPtr, _: usize) -> Result<(i32, bool, bool), Infallible> {
        Ok((-1, false, false))
    }
    fn ext_on_list(&mut self, _: PgPtr, _: usize) -> Result<PgPtr, Infallible> {
        Ok(0)
    }
    fn xseed_dim_mode(&mut self, _: PgPtr, _: usize) -> Result<i32, Infallible> {
        Ok(0)
    }
    fn vatt_read(&mut self, _: PgPtr, _: i32) -> Result<i32, Infallible> {
        Ok(-1)
    }
    fn vatt_presence_leaf(&mut self, attno: i32) -> Result<i32, Infallible> {
        Ok(if attno == 1 { self.read_leaf } else { -1 })
    }
    fn elem_col_read(&mut self, _: PgPtr, _: u32, _: i32) -> Result<i32, Infallible> {
        Ok(-1)
    }
    fn member_conv_id(&mut self, _: PgPtr, _: i32) -> Result<i32, Infallible> {
        Ok(-1)
    }
    fn const_is_true_bool(&mut self, n: PgPtr) -> Result<bool, Infallible> {
        Ok(n == CONST_TRUE)
    }
    fn expr_short_circuits(&mut self, _: PgPtr) -> Result<bool, Infallible> {
        Ok(false)
    }
    fn expr_raising_vars(&mut self, _: PgPtr, _: PgPtr) -> Result<Vec<PgPtr>, Infallible> {
        Ok(Vec::new())
    }
    fn expr_var_attnos_all(&mut self, _: PgPtr) -> Result<Vec<(i32, u32)>, Infallible> {
        Ok(vec![(1, OID_INT4)])
    }
    fn case_info(&mut self, _: PgPtr) -> Result<(PgPtr, PgPtr, PgPtr), Infallible> {
        Ok((0, 0, 0))
    }
    fn casewhen_info(&mut self, _: PgPtr) -> Result<(PgPtr, PgPtr), Infallible> {
        Ok((0, 0))
    }
    fn coalesce_first(&mut self, _: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(0)
    }
    fn rowcompare_firsts(&mut self, _: PgPtr) -> Result<(PgPtr, PgPtr), Infallible> {
        Ok((0, 0))
    }
    fn jsonexpr_formatted(&mut self, _: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(0)
    }
    fn expr_direct_children(&mut self, n: PgPtr) -> Result<sift_host::StackVec<PgPtr, 16>, Infallible> {
        let mut out = sift_host::StackVec::new();
        if n == OP {
            for &a in &self.op_args {
                out.push(a);
            }
        }
        Ok(out)
    }
    fn contain_leaked_vars(&mut self, _: PgPtr) -> Result<bool, Infallible> {
        Ok(false)
    }
    fn contain_subplans(&mut self, _: PgPtr) -> Result<bool, Infallible> {
        Ok(false)
    }
    fn clause_cost(&mut self, _: PgPtr, _: PgPtr) -> Result<f64, Infallible> {
        Ok(0.0)
    }
    fn ri_info(&mut self, _: PgPtr, _: PgPtr) -> Result<(bool, PgPtr, PgPtr, bool, bool), Infallible> {
        Ok((false, 0, 0, false, false))
    }
    fn plan_json_vars(&mut self, _: PgPtr, c: PgPtr) -> Result<PgPtr, Infallible> {
        Ok(c)
    }
    fn rows_extra_safe(&mut self, _: PgPtr, _: bool) -> Result<bool, Infallible> {
        Ok(true)
    }
}

#[test]
fn prefix_operator_filter_is_not_presence_and_does_not_overread() {
    let mut prefix = PrefixHost { op_args: vec![VAR], read_leaf: 0 };
    assert!(!json_cast_order_ok(&mut prefix, 99).unwrap());

    let mut binary_presence = PrefixHost { op_args: vec![VAR, CONST_TRUE], read_leaf: 0 };
    assert!(json_cast_order_ok(&mut binary_presence, 99).unwrap());
}
