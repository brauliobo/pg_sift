use super::u2p;
use crate::plan::host::client::{fd_batch, fd_get, fd_set};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer};
use crate::plan::host::exec;
use crate::plan::host::fields::*;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, operations, pg};
use crate::plan::unnest::host::requests;
use core::ptr;
use sift_host::SiftError;
impl requests::AllocatePlan {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = crate::plan::host::operations::ApUnnestPlan {
            action: 1,
            ..Default::default()
        };
        a.set_p_slice(0, &[r.arg0, r.arg1, r.arg2, r.arg3]);
        operations::unnest_plan(&mut a)?;
        r.arg0 = a.root.cast();
        Ok(r)
    }
}
impl requests::PlannerInfo {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let parse = fd_ptr(r.arg0, FD_PLANNERINFO_PARSE);
        let glob = fd_ptr(r.arg0, FD_PLANNERINFO_GLOB);
        let br = fd_ptr(r.arg0, FD_PLANNERINFO_ALL_BASERELS);
        let oj = fd_ptr(r.arg0, FD_PLANNERINFO_OUTER_JOIN_RELS);
        let ji = fd_ptr(r.arg0, FD_PLANNERINFO_JOIN_INFO_LIST);
        let pr = fd_ptr(r.arg0, FD_PLANNERINFO_PARENT_ROOT);
        let pp = fd_ptr(r.arg0, FD_PLANNERINFO_PLAN_PARAMS);
        let sz = fd_get(r.arg0, FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE);
        let ip = fd_get(r.arg0, FD_PLANNERINFO_INIT_PLANS);
        let [sr, sp] = if !glob.is_null() {
            fd_batch(glob, [FD_PLANNERGLOBAL_SUBROOTS, FD_PLANNERGLOBAL_SUBPLANS])
        } else {
            [0, 0]
        };
        r = Self::default();
        [
            r.arg0, r.arg1, r.arg2, r.arg3, r.arg4, r.arg5, r.arg6, r.arg7,
        ] = [parse, u2p(sr), u2p(sp), br, oj, ji, pr, pp];
        r.i32s[0] = sz as i32;
        r.u64s[0] = (glob) as usize as u64;
        r.u64s[1] = ip;
        Ok(r)
    }
}
impl requests::PlannerRelation {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        match r.i32s[0] {
            0 => {
                r.arg0 = inspect::simple_rel(r.arg0, i64::from(r.i32s[1]));
            }
            1 => {
                let a = pg::planner_rte(r.arg0.cast(), u64::from(r.u32s[0]))?;
                r.arg0 = a.cast();
            }
            3 => fd_set_ptr(r.arg0, FD_PLANNERINFO_INIT_PLANS, r.arg1),
            _ => {
                let a = pg::base_rel(r.arg0, i64::from(r.i32s[1]))?;
                r.arg0 = a;
            }
        }
        Ok(r)
    }
}
impl requests::RelationPaths {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let rid = fd_get(r.arg0, FD_RELOPTINFO_RELID);
        let rok = fd_get(r.arg0, FD_RELOPTINFO_RELOPTKIND);
        let rk = fd_get(r.arg0, FD_RELOPTINFO_RTEKIND);
        let ts = fd_get(r.arg0, FD_RELOPTINFO_RELTABLESPACE);
        let rw = fd_get(r.arg0, FD_RELOPTINFO_ROWS);
        let tp = fd_get(r.arg0, FD_RELOPTINFO_TUPLES);
        let rids = fd_ptr(r.arg0, FD_RELOPTINFO_RELIDS);
        let lrel = fd_ptr(r.arg0, FD_RELOPTINFO_LATERAL_RELIDS);
        let ji = fd_ptr(r.arg0, FD_RELOPTINFO_JOININFO);
        let bri = fd_ptr(r.arg0, FD_RELOPTINFO_BASERESTRICTINFO);
        let rt = fd_ptr(r.arg0, FD_RELOPTINFO_RELTARGET);
        let ctp = fd_ptr(r.arg0, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH);
        let pl = fd_ptr(r.arg0, FD_RELOPTINFO_PATHLIST);
        let rtex = if !rt.is_null() {
            field_pointer(rt, FD_PATHTARGET_EXPRS)
        } else {
            ptr::null_mut()
        };
        r = Self::default();
        r.i32s[0..3].copy_from_slice(&[rid as i32, rok as i32, rk as i32]);
        r.u32s[0] = ts as u32;
        r.f64s[0] = f64::from_bits(rw);
        r.f64s[1] = f64::from_bits(tp);
        [
            r.arg0, r.arg1, r.arg2, r.arg3, r.arg4, r.arg5, r.arg6, r.arg7,
        ] = [rids, lrel, ji, bri, rt, rtex, ctp, pl];
        Ok(r)
    }
}
impl requests::SetRows {
    pub fn execute(self) -> Result<Self, SiftError> {
        let r = self;
        let bits = r.f64s[0].to_bits();
        fd_set(r.arg0, FD_RELOPTINFO_ROWS, bits);
        fd_set(r.arg0, FD_RELOPTINFO_TUPLES, bits);
        Ok(r)
    }
}
impl requests::PathRows {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        if r.i32s[0] != 0 {
            fd_set(r.arg0, FD_PATH_ROWS, r.f64s[0].to_bits());
        } else {
            let tc = fd_get(r.arg0, FD_PATH_TOTAL_COST);
            let rw = fd_get(r.arg0, FD_PATH_ROWS);
            let dis = inspect::disabled(r.arg0);
            r = Self::default();
            r.f64s[0] = f64::from_bits(tc);
            r.f64s[1] = f64::from_bits(rw);
            r.u64s[0] = dis;
        }
        Ok(r)
    }
}
impl requests::PathInfo {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let oid = fd_get(r.arg0, FD_INDEXOPTINFO_INDEXOID);
        let nc = fd_get(r.arg0, FD_INDEXOPTINFO_NCOLUMNS);
        let ik = fd_ptr(r.arg0, FD_INDEXOPTINFO_INDEXKEYS);
        let ip = fd_ptr(r.arg0, FD_INDEXOPTINFO_INDEXPRS);
        r = Self::default();
        r.u32s[0] = oid as u32;
        r.i32s[0] = nc as i32;
        r.arg0 = ik;
        r.arg1 = ip;
        Ok(r)
    }
}
impl requests::PathTarget {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = if r.arg0.is_null() {
            ptr::null_mut()
        } else {
            field_pointer(r.arg0, FD_GROUPPATHEXTRADATA_HAVINGQUAL)
        };
        Ok(r)
    }
}
impl requests::Sources {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = crate::plan::host::operations::ApUnnestPlan::default();
        host_op!(a, unnest_plan, u = [2], p = [r.arg0, r.arg1])?;
        r.arg0 = a.root.cast();
        r.i32s[0] = a.kind as i32;
        Ok(r)
    }
}
impl requests::SourceInfo {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let s = inspect::source(r.arg0, i64::from(r.i32s[0]));
        let oid = fd_get(s, FD_SIFTAGGRELSOURCE_RELOID);
        let tbl = fd_get(s, FD_SIFTAGGRELSOURCE_IS_TABLE);
        r = Self::default();
        r.u32s[0] = oid as u32;
        r.i32s[0] = tbl as i32;
        r.arg0 = s;
        Ok(r)
    }
}
impl requests::CloseSource {
    pub fn execute(self) -> Result<Self, SiftError> {
        let r = self;
        let mut a = crate::plan::host::operations::ApUnnestPlan::default();
        host_op!(
            a,
            unnest_plan,
            u = [4],
            p = [r.arg0],
            i = [i64::from(r.i32s[0])]
        )?;
        Ok(r)
    }
}
impl requests::JoinPath {
    pub fn execute(self) -> Result<Self, SiftError> {
        let r = self;
        let mut a = crate::plan::host::operations::ApUnnestPlan {
            action: 5,
            ..Default::default()
        };
        a.set_p_slice(0, &[r.arg0, r.arg1, r.arg2, r.arg3]);
        a.set_d_slice(0, &r.f64s[0..3]);
        operations::unnest_plan(&mut a)?;
        Ok(r)
    }
}
impl requests::PlanTarget {
    pub fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = crate::plan::host::operations::ApUnnestPlan::default();
        host_op!(
            a,
            unnest_plan,
            u = [if op == 40 { 6 } else { 7 }],
            p = [r.arg0, r.arg1]
        )?;
        if op == 40 {
            r.arg0 = a.root.cast();
        }
        r.i32s[0] = a.kind as i32;
        Ok(r)
    }
}
impl requests::PlanCosts {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = crate::plan::host::operations::ApUnnestPlan::default();
        host_op!(
            a,
            unnest_plan,
            u = [8],
            p = [r.arg0],
            i = [i64::from(r.i32s[0])]
        )?;
        r.u64s[0] = a.action;
        [r.arg0, r.arg1] = [a.root.cast(), a.relation.cast()];
        Ok(r)
    }
}
impl requests::PricePlan {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = crate::plan::host::operations::ApUnnestPlan {
            action: 9,
            kind: i64::from(r.i32s[0]),
            root: r.arg0.cast(),
            relation: r.arg1.cast(),
            ..Default::default()
        };
        a.expression = if r.i32s[0] == 1 {
            u64::from(r.u32s[1])
        } else {
            u64::from(r.u32s[0])
        };
        host_op!(a, unnest_plan, d = [r.f64s[0], r.f64s[1]])?;
        r.u64s[0] = a.action;
        Ok(r)
    }
}
impl requests::PlanInput {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = crate::plan::host::operations::ApUnnestPlan::default();
        host_op!(
            a,
            unnest_plan,
            u = [10, u64::from(r.u32s[0]), u64::from(r.u32s[1])],
            i = [i64::from(r.i32s[0]), i64::from(r.i32s[1])],
            p = [r.arg0, r.arg1]
        )?;
        r.arg0 = a.root.cast();
        r.u64s[0] = a.action;
        Ok(r)
    }
}
impl requests::PlanOutput {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = crate::plan::host::operations::ApUnnestPlan {
            action: 11,
            kind: i64::from(r.i32s[0]),
            attribute: i64::from(r.i32s[1]),
            expression: u64::from(r.u32s[0]),
            ..Default::default()
        };
        a.set_p_slice(0, &[r.arg0, r.arg1, r.arg2]);
        host_op!(a, unnest_plan, d[2] = [r.f64s[2]])?;
        [r.arg0, r.arg1] = [a.root.cast(), a.relation.cast()];
        r.u64s[0] = a.action;
        r.f64s[..2].copy_from_slice(&[a.rows, a.startup]);
        Ok(r)
    }
}
impl requests::PlanAction {
    pub fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = crate::plan::host::operations::ApUnnestPlan {
            action: 12,
            expression: u64::from(op),
            type_id: u64::from(r.u32s[0]),
            flags: u64::from(r.u32s[1]),
            kind: i64::from(r.i32s[0]),
            attribute: i64::from(r.i32s[1]),
            ..Default::default()
        };
        a.set_p_slice(0, &[r.arg0, r.arg1, r.arg2, r.arg3]);
        operations::unnest_plan(&mut a)?;
        r.arg0 = a.root.cast();
        r.arg2 = a.input.cast();
        r.u64s[0] = a.action;
        Ok(r)
    }
}
impl requests::SwitchContext {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg::switch(r.arg0);
        Ok(r)
    }
}
impl requests::Allocate {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let k = r.i32s[0];
        r.arg0 = match k {
            0 => pg::context_alloc(r.arg0, r.u64s[0])?,
            1 => pg::context_zero(r.arg0, r.u64s[0])?,
            2 => pg::aligned(r.arg0, r.u64s[0], r.u64s[1], i64::from(r.i32s[1]))?,
            3 => pg::resize(r.arg1, r.u64s[0])?,
            5 => pg::chunk_context(r.arg1),
            6 => pg::create_context(r.arg0, r.arg1)?,
            _ => {
                let settings = snapshot::planner_settings();
                settings.current_context.cast()
            }
        };
        Ok(r)
    }
}
impl requests::Datum {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let k = r.i32s[0];
        match k {
            0 => {
                let a = pg::copy_datum(r.u64s[0], i64::from(r.i32s[1]), i64::from(r.i32s[2]))?;
                r.u64s[0] = a;
            }
            1 => {
                let a = pg::text_datum(r.arg0)?;
                r.u64s[0] = a;
            }
            2 => r.arg0 = pg::text_cstring(r.u64s[0])?,
            3 => {
                let a = pg::text_with_len(r.arg0, i64::from(r.i32s[1]))?;
                r.arg0 = a;
            }
            4 => r.arg0 = pg::duplicate_n(r.arg0, r.i32s[1] as u64)?,
            5 => {
                let a = pg::packed_bytes(r.u64s[0])?;
                r = Self::default();
                r.arg0 = a.data;
                r.u32s[0] = a.len as u32;
            }
            6 => {
                let a = pg::bytea_const(r.u64s[0], r.arg0)?;
                r.arg0 = a;
            }
            7 => {
                pg::copy_interval(r.u64s[0], r.arg0)?;
            }
            8 => r.f64s[0] = pg::widen(r.u64s[0])?,
            _ => {
                let a = pg::truncate_date(r.u64s[0], i64::from(r.i32s[1]))?;
                r.i32s[0] = a as i32;
            }
        }
        Ok(r)
    }
}
impl requests::Array {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let k = r.i32s[0];
        match k {
            0 => {
                let a = pg::array_info(r.u64s[0])?;
                r = Self::default();
                r.i32s[0..3].copy_from_slice(&[
                    a.dimensions as i32,
                    a.count as i32,
                    a.has_nulls as i32,
                ]);
                r.u32s[0] = a.element as u32;
                r.arg0 = a.array;
            }
            1 => {
                let a = pg::array_values(
                    r.arg0,
                    u64::from(r.u32s[0]),
                    i64::from(r.i32s[1]),
                    i64::from(r.i32s[2]),
                    i64::from(r.i32s[3]),
                )?;
                [r.arg0, r.arg1] = [a.values, a.nulls];
                r.i32s[0] = a.count as i32;
            }
            2 | 3 => {
                if k == 2 {
                    let n = pg::exact_integer(r.arg0)?;
                    r = Self::default();
                    r.i64s[0] = n.integer;
                    r.u64s[0] = n.exact;
                } else {
                    let n = pg::finite_double(r.arg0)?;
                    r.f64s[0] = n.value;
                    r.u64s[0] = n.finite;
                }
            }
            4 => {
                let a = pg::numeric_compare(r.u64s[0], 0, r.i64s[0])?;
                r.i32s[0] = a as i32;
            }
            _ => r.arg0 = pg::numeric_out(r.u64s[0])?,
        }
        Ok(r)
    }
}
impl requests::VectorExpr {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        use exec::runtime;
        runtime::vector_expr(&mut r)?;
        Ok(r)
    }
}
impl requests::PipeExec {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        use exec::runtime;
        runtime::pipe_exec(&mut r)?;
        Ok(r)
    }
}
impl requests::TupleExec {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        use exec::runtime;
        runtime::tuple_exec(&mut r)?;
        Ok(r)
    }
}
impl requests::RecordFunction {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        use exec::runtime;
        runtime::record_function(&mut r)?;
        Ok(r)
    }
}
impl requests::JsonValue {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let k = r.i32s[0];
        match k {
            0 => {
                let v = pg::json_root(r.u64s[0], ptr::null_mut())?;
                r = Self::default();
                [r.arg0, r.arg1] = [v.root, v.numeric];
                r.i32s[..2].copy_from_slice(&[v.count as i32, v.kind as i32]);
                r.u32s[0] = v.flags as u32;
            }
            1 => {
                r.arg0 = pg::json_iter(r.arg0)?;
                r.u64s[0] = 1;
            }
            2 => {
                let v = pg::json_next(r.arg0, r.arg1, i64::from(r.i32s[1]))?;
                r = Self::default();
                [r.arg0, r.arg1] = [v.iterator, v.data];
                r.i32s[..3].copy_from_slice(&[v.token as i32, v.kind as i32, v.len as i32]);
                r.u32s[0] = v.flags as u32;
            }
            3 => {
                let v = pg::json_key(r.arg0, r.arg1, i64::from(r.i32s[1]))?;
                r = Self::default();
                r.i32s[..2].copy_from_slice(&[v.kind as i32, v.len as i32]);
                r.arg0 = v.data;
            }
            4 => r.u64s[0] = pg::json_datum(r.arg0)?,
            5 => {
                let v = pg::json_push(r.arg0, i64::from(r.i32s[1]), r.arg1)?;
                r = Self::default();
                r.arg0 = v.value;
                r.i32s[0] = v.pairs as i32;
            }
            6 => r.u64s[0] = pg::json_literal(r.arg0, r.arg1)?,
            7 => r.u64s[0] = pg::json_sizes()?.value,
            _ => r.u64s[0] = pg::json_sizes()?.build,
        }
        Ok(r)
    }
}
impl requests::JsonPath {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let k = r.i32s[0];
        match k {
            0 => {
                let v = pg::json_path(r.u64s[0])?;
                r = Self::default();
                r.arg0 = v.path;
                r.u32s[0] = v.header as u32;
            }
            1 | 4 => {
                let f = if k == 1 { pg::path_init } else { pg::path_arg };
                r.i32s[0] = f(r.arg0, r.arg1)? as i32;
                r.u64s[0] = 0;
            }
            2 => {
                let v = pg::path_next(r.arg0, r.arg1)?;
                r.i32s[0] = v.kind as i32;
                r.u64s[0] = v.found;
            }
            3 => r.u64s[0] = pg::path_has_next(r.arg0)?,
            5 => {
                let v = pg::path_args(r.arg0, r.arg1, r.arg2)?;
                r.i32s[..2].copy_from_slice(&[v.lhs as i32, v.rhs as i32]);
            }
            6 => {
                let v = pg::path_string(r.arg0)?;
                r.arg0 = v.data;
                r.i32s[0] = v.len as i32;
            }
            7 => r.u64s[0] = pg::path_compare(r.arg0)?,
            8 => {
                r.arg0 = pg::path_key(r.arg0)?;
                r.u64s[0] = 14;
            }
            9 => r.u64s[0] = pg::path_literal(r.arg0, r.arg1, r.arg2)?,
            10 => {
                let v = pg::path_vars(r.arg0)?;
                r.arg0 = v.vars;
                r.u64s[0] = v.ok;
            }
            _ => r.u64s[0] = pg::json_sizes()?.item,
        }
        Ok(r)
    }
}
