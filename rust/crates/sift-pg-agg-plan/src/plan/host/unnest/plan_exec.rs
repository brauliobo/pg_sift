use super::{p2u, u2p};
use crate::plan::host::client::{SiftApArgs, fd_batch, fd_get, fd_set, fd_set_batch};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{host_op, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;
use crate::plan::unnest::host::requests;
use core::ptr;
use sift_host::SiftError;

impl requests::PlanFields {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = SiftApArgs::default();
        host_op!(a, unnest_plan, u = [0], p = [r.arg0, r.arg1])?;
        r.u32s[0] = a.u[0] as u32;

        Ok(r)
    }
}

impl requests::AllocatePlan {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = SiftApArgs::default();
        a.u[0] = 1;
        a.p[0..4].copy_from_slice(&[r.arg0, r.arg1, r.arg2, r.arg3]);
        operations::unnest_plan(&mut a)?;
        r.arg0 = a.p[0];

        Ok(r)
    }
}

impl requests::PlannerInfo {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        read_fields!(
            r.arg0,
            parse = FD_PLANNERINFO_PARSE,
            glob = FD_PLANNERINFO_GLOB,
            br = FD_PLANNERINFO_ALL_BASERELS,
            oj = FD_PLANNERINFO_OUTER_JOIN_RELS,
            ji = FD_PLANNERINFO_JOIN_INFO_LIST,
            pr = FD_PLANNERINFO_PARENT_ROOT,
            pp = FD_PLANNERINFO_PLAN_PARAMS,
            sz = FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE
        );
        let ip = fd_get(r.arg0, FD_PLANNERINFO_INIT_PLANS);
        let [sr, sp] = if glob != 0 {
            fd_batch(
                u2p(glob),
                [FD_PLANNERGLOBAL_SUBROOTS, FD_PLANNERGLOBAL_SUBPLANS],
            )
        } else {
            [0, 0]
        };
        r = Self::default();
        [
            r.arg0, r.arg1, r.arg2, r.arg3, r.arg4, r.arg5, r.arg6, r.arg7,
        ] = [
            u2p(parse),
            u2p(sr),
            u2p(sp),
            u2p(br),
            u2p(oj),
            u2p(ji),
            u2p(pr),
            u2p(pp),
        ];
        r.i32s[0] = sz as i32;
        r.u64s[0] = glob;
        r.u64s[1] = ip;

        Ok(r)
    }
}

impl requests::PlannerRelation {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        match r.i32s[0] {
            0 => {
                r.arg0 = u2p(inspect::simple_rel(r.arg0, i64::from(r.i32s[1])));
            }
            1 => {
                let a = pg_leaf::planner_rte(r.arg0, u64::from(r.u32s[0]))?;
                r.arg0 = a;
            }
            3 => fd_set(r.arg0, FD_PLANNERINFO_INIT_PLANS, p2u(r.arg1)),
            _ => {
                let a = pg_leaf::base_rel(r.arg0, i64::from(r.i32s[1]))?;
                r.arg0 = a;
            }
        }
        Ok(r)
    }
}

impl requests::RelationPaths {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let [rid, rok, rk, ts, rw, tp, rids, lrel] = fd_batch(r.arg0, UNNEST_REL_STATS_FIELDS);
        let [ji, bri, rt, ctp, pl] = fd_batch(r.arg0, UNNEST_REL_PATHS_FIELDS);
        let rtex = if rt != 0 {
            u2p(fd_get(u2p(rt), FD_PATHTARGET_EXPRS))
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
        ] = [
            u2p(rids),
            u2p(lrel),
            u2p(ji),
            u2p(bri),
            u2p(rt),
            rtex,
            u2p(ctp),
            u2p(pl),
        ];

        Ok(r)
    }
}

impl requests::SetRows {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let r = self;
        let bits = r.f64s[0].to_bits();
        fd_set_batch(
            r.arg0,
            [(FD_RELOPTINFO_ROWS, bits), (FD_RELOPTINFO_TUPLES, bits)],
        );

        Ok(r)
    }
}

impl requests::PathRows {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        if r.i32s[0] != 0 {
            fd_set(r.arg0, FD_PATH_ROWS, r.f64s[0].to_bits());
        } else {
            let [tc, rw] = fd_batch(r.arg0, [FD_PATH_TOTAL_COST, FD_PATH_ROWS]);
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
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        read_fields!(
            r.arg0,
            oid = FD_INDEXOPTINFO_INDEXOID,
            nc = FD_INDEXOPTINFO_NCOLUMNS,
            ik = FD_INDEXOPTINFO_INDEXKEYS,
            ip = FD_INDEXOPTINFO_INDEXPRS
        );
        r = Self::default();
        r.u32s[0] = oid as u32;
        r.i32s[0] = nc as i32;
        r.arg0 = u2p(ik);
        r.arg1 = u2p(ip);

        Ok(r)
    }
}

impl requests::PathTarget {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = if r.arg0.is_null() {
            ptr::null_mut()
        } else {
            u2p(fd_get(r.arg0, FD_GROUPPATHEXTRADATA_HAVINGQUAL))
        };

        Ok(r)
    }
}

impl requests::Sources {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = SiftApArgs::default();
        host_op!(a, unnest_plan, u = [2], p = [r.arg0, r.arg1])?;
        r.arg0 = a.p[0];
        r.i32s[0] = a.i[0] as i32;

        Ok(r)
    }
}

impl requests::SourceInfo {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let s = u2p(inspect::source(r.arg0, i64::from(r.i32s[0])));
        let [oid, tbl] = fd_batch(
            s,
            [FD_SIFTAGGRELSOURCE_RELOID, FD_SIFTAGGRELSOURCE_IS_TABLE],
        );
        r = Self::default();
        r.u32s[0] = oid as u32;
        r.i32s[0] = tbl as i32;
        r.arg0 = s;

        Ok(r)
    }
}

impl requests::CloseSource {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let r = self;
        let mut a = SiftApArgs::default();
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
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let r = self;
        let mut a = SiftApArgs::default();
        a.u[0] = 5;
        a.p[0..4].copy_from_slice(&[r.arg0, r.arg1, r.arg2, r.arg3]);
        a.d[0..3].copy_from_slice(&r.f64s[0..3]);
        operations::unnest_plan(&mut a)?;

        Ok(r)
    }
}

impl requests::PlanTarget {
    pub(crate) fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = SiftApArgs::default();
        host_op!(
            a,
            unnest_plan,
            u = [if op == 40 { 6 } else { 7 }],
            p = [r.arg0, r.arg1]
        )?;
        if op == 40 {
            r.arg0 = a.p[0];
        }
        r.i32s[0] = a.i[0] as i32;

        Ok(r)
    }
}

impl requests::PlanCosts {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = SiftApArgs::default();
        host_op!(
            a,
            unnest_plan,
            u = [8],
            p = [r.arg0],
            i = [i64::from(r.i32s[0])]
        )?;
        r.u64s[0] = a.u[0];
        [r.arg0, r.arg1] = [a.p[0], a.p[1]];

        Ok(r)
    }
}

impl requests::DistinctKeys {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = SiftApArgs::default();
        host_op!(a, unnest_plan, u = [3], p = [r.arg0])?;
        r = Self::default();
        r.u64s[0] = a.u[0];
        r.i32s[0] = a.i[0] as i32;
        [r.arg0, r.arg1, r.arg2] = [a.p[0], a.p[1], a.p[2]];

        Ok(r)
    }
}

impl requests::PricePlan {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = SiftApArgs::default();
        a.u[0] = 9;
        a.i[0] = i64::from(r.i32s[0]);
        a.p[0] = r.arg0;
        a.p[1] = r.arg1;
        a.u[1] = if r.i32s[0] == 1 {
            u64::from(r.u32s[1])
        } else {
            u64::from(r.u32s[0])
        };
        host_op!(a, unnest_plan, d = [r.f64s[0], r.f64s[1]])?;
        r.u64s[0] = a.u[0];

        Ok(r)
    }
}

impl requests::PlanInput {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = SiftApArgs::default();
        host_op!(
            a,
            unnest_plan,
            u = [10, u64::from(r.u32s[0]), u64::from(r.u32s[1])],
            i = [i64::from(r.i32s[0]), i64::from(r.i32s[1])],
            p = [r.arg0, r.arg1]
        )?;
        r.arg0 = a.p[0];
        r.u64s[0] = a.u[0];

        Ok(r)
    }
}

impl requests::PlanOutput {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = SiftApArgs::default();
        a.u[0] = 11;
        a.i[0] = i64::from(r.i32s[0]);
        a.i[1] = i64::from(r.i32s[1]);
        a.u[1] = u64::from(r.u32s[0]);
        a.p[0..3].copy_from_slice(&[r.arg0, r.arg1, r.arg2]);
        host_op!(a, unnest_plan, d[2] = [r.f64s[2]])?;
        [r.arg0, r.arg1] = [a.p[0], a.p[1]];
        r.u64s[0] = a.u[0];
        r.f64s[..2].copy_from_slice(&a.d[..2]);

        Ok(r)
    }
}

impl requests::PlanAction {
    pub(crate) fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = SiftApArgs::default();
        a.u[0] = 12;
        a.u[1] = u64::from(op);
        a.u[2] = u64::from(r.u32s[0]);
        a.u[3] = u64::from(r.u32s[1]);
        a.i[0] = i64::from(r.i32s[0]);
        a.i[1] = i64::from(r.i32s[1]);
        a.p[0..4].copy_from_slice(&[r.arg0, r.arg1, r.arg2, r.arg3]);
        operations::unnest_plan(&mut a)?;
        r.arg0 = a.p[0];
        r.arg2 = a.p[2];
        r.u64s[0] = a.u[0];

        Ok(r)
    }
}

impl requests::SwitchContext {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = pg_leaf::switch(r.arg0);
        Ok(r)
    }
}

impl requests::Allocate {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let k = r.i32s[0];
        r.arg0 = match k {
            0 => pg_leaf::context_alloc(r.arg0, r.u64s[0])?,
            1 => pg_leaf::context_zero(r.arg0, r.u64s[0])?,
            2 => pg_leaf::aligned(r.arg0, r.u64s[0], r.u64s[1], i64::from(r.i32s[1]))?,
            3 => pg_leaf::resize(r.arg1, r.u64s[0])?,
            5 => pg_leaf::chunk_context(r.arg1),
            6 => pg_leaf::create_context(r.arg0, r.arg1)?,
            _ => {
                let settings = crate::plan::host::snapshot::planner_settings();
                settings.current_context
            }
        };

        Ok(r)
    }
}

impl requests::Datum {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let k = r.i32s[0];
        match k {
            0 => {
                let a = pg_leaf::copy_datum(r.u64s[0], i64::from(r.i32s[1]), i64::from(r.i32s[2]))?;
                r.u64s[0] = a;
            }
            1 => {
                let a = pg_leaf::text_datum(r.arg0)?;
                r.u64s[0] = a;
            }
            2 => r.arg0 = pg_leaf::text_cstring(r.u64s[0])?,
            3 => {
                let a = pg_leaf::text_with_len(r.arg0, i64::from(r.i32s[1]))?;
                r.arg0 = a;
            }
            4 => r.arg0 = pg_leaf::duplicate_n(r.arg0, r.i32s[1] as u64)?,
            5 => {
                let a = pg_leaf::packed_bytes(r.u64s[0])?;
                r = Self::default();
                r.arg0 = a.data;
                r.u32s[0] = a.len as u32;
            }
            6 => {
                let a = pg_leaf::bytea_const(r.u64s[0], r.arg0)?;
                r.arg0 = a;
            }
            7 => {
                pg_leaf::copy_interval(r.u64s[0], r.arg0)?;
            }
            8 => r.f64s[0] = pg_leaf::widen(r.u64s[0])?,
            _ => {
                let a = pg_leaf::truncate_date(r.u64s[0], i64::from(r.i32s[1]))?;
                r.i32s[0] = a as i32;
            }
        }
        Ok(r)
    }
}

impl requests::Array {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let k = r.i32s[0];
        match k {
            0 => {
                let a = pg_leaf::array_info(r.u64s[0])?;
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
                let a = pg_leaf::array_values(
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
                    let n = pg_leaf::exact_integer(r.arg0)?;
                    r = Self::default();
                    r.i64s[0] = n.integer;
                    r.u64s[0] = n.exact;
                } else {
                    let n = pg_leaf::finite_double(r.arg0)?;
                    r.f64s[0] = n.value;
                    r.u64s[0] = n.finite;
                }
            }
            4 => {
                let a = pg_leaf::numeric_compare(r.u64s[0], 0, r.i64s[0])?;
                r.i32s[0] = a as i32;
            }
            _ => r.arg0 = pg_leaf::numeric_out(r.u64s[0])?,
        }
        Ok(r)
    }
}

impl requests::VectorExpr {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        use crate::plan::host::exec::runtime;
        runtime::vector_expr(&mut r)?;
        Ok(r)
    }
}

impl requests::PipeExec {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        use crate::plan::host::exec::runtime;
        runtime::pipe_exec(&mut r)?;
        Ok(r)
    }
}

impl requests::TupleExec {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        use crate::plan::host::exec::runtime;
        runtime::tuple_exec(&mut r)?;
        Ok(r)
    }
}

impl requests::RecordFunction {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        use crate::plan::host::exec::runtime;
        runtime::record_function(&mut r)?;
        Ok(r)
    }
}

impl requests::JsonValue {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let k = r.i32s[0];
        match k {
            0 => {
                let v = pg_leaf::json_root(r.u64s[0], core::ptr::null_mut())?;
                r = Self::default();
                [r.arg0, r.arg1] = [v.root, v.numeric];
                r.i32s[..2].copy_from_slice(&[v.count as i32, v.kind as i32]);
                r.u32s[0] = v.flags as u32;
            }
            1 => {
                r.arg0 = pg_leaf::json_iter(r.arg0)?;
                r.u64s[0] = 1;
            }
            2 => {
                let v = pg_leaf::json_next(r.arg0, r.arg1, i64::from(r.i32s[1]))?;
                r = Self::default();
                [r.arg0, r.arg1] = [v.iterator, v.data];
                r.i32s[..3].copy_from_slice(&[v.token as i32, v.kind as i32, v.len as i32]);
                r.u32s[0] = v.flags as u32;
            }
            3 => {
                let v = pg_leaf::json_key(r.arg0, r.arg1, i64::from(r.i32s[1]))?;
                r = Self::default();
                r.i32s[..2].copy_from_slice(&[v.kind as i32, v.len as i32]);
                r.arg0 = v.data;
            }
            4 => r.u64s[0] = pg_leaf::json_datum(r.arg0)?,
            5 => {
                let v = pg_leaf::json_push(r.arg0, i64::from(r.i32s[1]), r.arg1)?;
                r = Self::default();
                r.arg0 = v.value;
                r.i32s[0] = v.pairs as i32;
            }
            6 => r.u64s[0] = pg_leaf::json_literal(r.arg0, r.arg1)?,
            7 => r.u64s[0] = pg_leaf::json_sizes()?.value,
            _ => r.u64s[0] = pg_leaf::json_sizes()?.build,
        }
        Ok(r)
    }
}

impl requests::JsonPath {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let k = r.i32s[0];
        match k {
            0 => {
                let v = pg_leaf::json_path(r.u64s[0])?;
                r = Self::default();
                r.arg0 = v.path;
                r.u32s[0] = v.header as u32;
            }
            1 | 4 => {
                let f = if k == 1 {
                    pg_leaf::path_init
                } else {
                    pg_leaf::path_arg
                };
                r.i32s[0] = f(r.arg0, r.arg1)? as i32;
                r.u64s[0] = 0;
            }
            2 => {
                let v = pg_leaf::path_next(r.arg0, r.arg1)?;
                r.i32s[0] = v.kind as i32;
                r.u64s[0] = v.found;
            }
            3 => r.u64s[0] = pg_leaf::path_has_next(r.arg0)?,
            5 => {
                let v = pg_leaf::path_args(r.arg0, r.arg1, r.arg2)?;
                r.i32s[..2].copy_from_slice(&[v.lhs as i32, v.rhs as i32]);
            }
            6 => {
                let v = pg_leaf::path_string(r.arg0)?;
                r.arg0 = v.data;
                r.i32s[0] = v.len as i32;
            }
            7 => r.u64s[0] = pg_leaf::path_compare(r.arg0)?,
            8 => {
                r.arg0 = pg_leaf::path_key(r.arg0)?;
                r.u64s[0] = 14;
            }
            9 => r.u64s[0] = pg_leaf::path_literal(r.arg0, r.arg1, r.arg2)?,
            10 => {
                let v = pg_leaf::path_vars(r.arg0)?;
                r.arg0 = v.vars;
                r.u64s[0] = v.ok;
            }
            _ => r.u64s[0] = pg_leaf::json_sizes()?.item,
        }
        Ok(r)
    }
}
const UNNEST_REL_STATS_FIELDS: [u16; 8] = [
    FD_RELOPTINFO_RELID,
    FD_RELOPTINFO_RELOPTKIND,
    FD_RELOPTINFO_RTEKIND,
    FD_RELOPTINFO_RELTABLESPACE,
    FD_RELOPTINFO_ROWS,
    FD_RELOPTINFO_TUPLES,
    FD_RELOPTINFO_RELIDS,
    FD_RELOPTINFO_LATERAL_RELIDS,
];
const UNNEST_REL_PATHS_FIELDS: [u16; 5] = [
    FD_RELOPTINFO_JOININFO,
    FD_RELOPTINFO_BASERESTRICTINFO,
    FD_RELOPTINFO_RELTARGET,
    FD_RELOPTINFO_CHEAPEST_TOTAL_PATH,
    FD_RELOPTINFO_PATHLIST,
];
