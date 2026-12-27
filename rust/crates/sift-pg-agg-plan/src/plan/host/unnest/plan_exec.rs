use super::{p2u, u2p};
use crate::plan::host::client::{SiftApArgs, fd_batch, fd_get, fd_set, fd_set_batch};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{host_op, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;
use crate::plan::unnest::host::SiftUnPgReq;
use core::ptr;
use sift_host::SiftError;

pub fn plan_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    let mut a = SiftApArgs::default();
    match op {
        1 => {
            host_op!(a, unnest_plan, u = [0], p = [r.p[0], r.p[1]])?;
            r.u32s[0] = a.u[0] as u32;
        }
        2 => {
            a.u[0] = 1;
            a.p[0..4].copy_from_slice(&r.p[0..4]);
            operations::unnest_plan(&mut a)?;
            r.p[0] = a.p[0];
        }
        3 => {
            read_fields!(
                r.p[0],
                parse = FD_PLANNERINFO_PARSE,
                glob = FD_PLANNERINFO_GLOB,
                br = FD_PLANNERINFO_ALL_BASERELS,
                oj = FD_PLANNERINFO_OUTER_JOIN_RELS,
                ji = FD_PLANNERINFO_JOIN_INFO_LIST,
                pr = FD_PLANNERINFO_PARENT_ROOT,
                pp = FD_PLANNERINFO_PLAN_PARAMS,
                sz = FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE
            );
            let ip = fd_get(r.p[0], FD_PLANNERINFO_INIT_PLANS);
            let [sr, sp] = if glob != 0 {
                fd_batch(
                    u2p(glob),
                    [FD_PLANNERGLOBAL_SUBROOTS, FD_PLANNERGLOBAL_SUBPLANS],
                )
            } else {
                [0, 0]
            };
            r = SiftUnPgReq::default();
            r.p = [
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
        }
        4 => match r.i32s[0] {
            0 => {
                r.p[0] = u2p(inspect::simple_rel(r.p[0], i64::from(r.i32s[1])));
            }
            1 => {
                let a = pg_leaf::planner_rte(r.p[0], u64::from(r.u32s[0]))?;
                r.p[0] = a;
            }
            3 => fd_set(r.p[0], FD_PLANNERINFO_INIT_PLANS, p2u(r.p[1])),
            _ => {
                let a = pg_leaf::base_rel(r.p[0], i64::from(r.i32s[1]))?;
                r.p[0] = a;
            }
        },
        5 => {
            let [rid, rok, rk, ts, rw, tp, rids, lrel] = fd_batch(r.p[0], UNNEST_REL_STATS_FIELDS);
            let [ji, bri, rt, ctp, pl] = fd_batch(r.p[0], UNNEST_REL_PATHS_FIELDS);
            let rtex = if rt != 0 {
                u2p(fd_get(u2p(rt), FD_PATHTARGET_EXPRS))
            } else {
                ptr::null_mut()
            };
            r = SiftUnPgReq::default();
            r.i32s[0..3].copy_from_slice(&[rid as i32, rok as i32, rk as i32]);
            r.u32s[0] = ts as u32;
            r.f64s[0] = f64::from_bits(rw);
            r.f64s[1] = f64::from_bits(tp);
            r.p = [
                u2p(rids),
                u2p(lrel),
                u2p(ji),
                u2p(bri),
                u2p(rt),
                rtex,
                u2p(ctp),
                u2p(pl),
            ];
        }
        6 => {
            let bits = r.f64s[0].to_bits();
            fd_set_batch(
                r.p[0],
                [(FD_RELOPTINFO_ROWS, bits), (FD_RELOPTINFO_TUPLES, bits)],
            );
        }
        7 => {
            if r.i32s[0] != 0 {
                fd_set(r.p[0], FD_PATH_ROWS, r.f64s[0].to_bits());
            } else {
                let [tc, rw] = fd_batch(r.p[0], [FD_PATH_TOTAL_COST, FD_PATH_ROWS]);
                let dis = inspect::disabled(r.p[0]);
                r = SiftUnPgReq::default();
                r.f64s[0] = f64::from_bits(tc);
                r.f64s[1] = f64::from_bits(rw);
                r.u64s[0] = dis;
            }
        }
        8 => {
            read_fields!(
                r.p[0],
                oid = FD_INDEXOPTINFO_INDEXOID,
                nc = FD_INDEXOPTINFO_NCOLUMNS,
                ik = FD_INDEXOPTINFO_INDEXKEYS,
                ip = FD_INDEXOPTINFO_INDEXPRS
            );
            r = SiftUnPgReq::default();
            r.u32s[0] = oid as u32;
            r.i32s[0] = nc as i32;
            r.p[0] = u2p(ik);
            r.p[1] = u2p(ip);
        }
        9 => {
            r.p[0] = if r.p[0].is_null() {
                ptr::null_mut()
            } else {
                u2p(fd_get(r.p[0], FD_GROUPPATHEXTRADATA_HAVINGQUAL))
            }
        }
        13 => {
            host_op!(a, unnest_plan, u = [2], p = [r.p[0], r.p[1]])?;
            r.p[0] = a.p[0];
            r.i32s[0] = a.i[0] as i32;
        }
        14 => {
            let s = u2p(inspect::source(r.p[0], i64::from(r.i32s[0])));
            let [oid, tbl] = fd_batch(
                s,
                [FD_SIFTAGGRELSOURCE_RELOID, FD_SIFTAGGRELSOURCE_IS_TABLE],
            );
            r = SiftUnPgReq::default();
            r.u32s[0] = oid as u32;
            r.i32s[0] = tbl as i32;
            r.p[0] = s;
        }
        16 => {
            host_op!(
                a,
                unnest_plan,
                u = [4],
                p = [r.p[0]],
                i = [i64::from(r.i32s[0])]
            )?;
        }
        19 => {
            a.u[0] = 5;
            a.p[0..4].copy_from_slice(&r.p[0..4]);
            a.d[0..3].copy_from_slice(&r.f64s[0..3]);
            operations::unnest_plan(&mut a)?;
        }
        40 | 46 => {
            host_op!(
                a,
                unnest_plan,
                u = [if op == 40 { 6 } else { 7 }],
                p = [r.p[0], r.p[1]]
            )?;
            if op == 40 {
                r.p[0] = a.p[0];
            }
            r.i32s[0] = a.i[0] as i32;
        }
        47 => {
            host_op!(
                a,
                unnest_plan,
                u = [8],
                p = [r.p[0]],
                i = [i64::from(r.i32s[0])]
            )?;
            r.u64s[0] = a.u[0];
            r.p[..2].copy_from_slice(&a.p[..2]);
        }
        53 => {
            host_op!(a, unnest_plan, u = [3], p = [r.p[0]])?;
            r = SiftUnPgReq::default();
            r.u64s[0] = a.u[0];
            r.i32s[0] = a.i[0] as i32;
            r.p[0..3].copy_from_slice(&a.p[0..3]);
        }
        55 => {
            a.u[0] = 9;
            a.i[0] = i64::from(r.i32s[0]);
            a.p[0] = r.p[0];
            a.p[1] = r.p[1];
            a.u[1] = if r.i32s[0] == 1 {
                u64::from(r.u32s[1])
            } else {
                u64::from(r.u32s[0])
            };
            host_op!(a, unnest_plan, d = [r.f64s[0], r.f64s[1]])?;
            r.u64s[0] = a.u[0];
        }
        56 => {
            host_op!(
                a,
                unnest_plan,
                u = [10, u64::from(r.u32s[0]), u64::from(r.u32s[1])],
                i = [i64::from(r.i32s[0]), i64::from(r.i32s[1])],
                p = [r.p[0], r.p[1]]
            )?;
            r.p[0] = a.p[0];
            r.u64s[0] = a.u[0];
        }
        57 => {
            a.u[0] = 11;
            a.i[0] = i64::from(r.i32s[0]);
            a.i[1] = i64::from(r.i32s[1]);
            a.u[1] = u64::from(r.u32s[0]);
            a.p[0..3].copy_from_slice(&r.p[0..3]);
            host_op!(a, unnest_plan, d[2] = [r.f64s[2]])?;
            r.p[..2].copy_from_slice(&a.p[..2]);
            r.u64s[0] = a.u[0];
            r.f64s[..2].copy_from_slice(&a.d[..2]);
        }
        _ => {
            a.u[0] = 12;
            a.u[1] = u64::from(op);
            a.u[2] = u64::from(r.u32s[0]);
            a.u[3] = u64::from(r.u32s[1]);
            a.i[0] = i64::from(r.i32s[0]);
            a.i[1] = i64::from(r.i32s[1]);
            a.p[0..4].copy_from_slice(&r.p[0..4]);
            operations::unnest_plan(&mut a)?;
            r.p[0] = a.p[0];
            r.p[2] = a.p[2];
            r.u64s[0] = a.u[0];
        }
    }
    Ok(r)
}

pub fn exec_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    use crate::plan::host::exec::runtime;
    let k = r.i32s[0];
    match op {
        1 => r.p[0] = pg_leaf::switch(r.p[0]),
        2 => {
            r.p[0] = match k {
                0 => pg_leaf::context_alloc(r.p[0], r.u64s[0])?,
                1 => pg_leaf::context_zero(r.p[0], r.u64s[0])?,
                2 => pg_leaf::aligned(r.p[0], r.u64s[0], r.u64s[1], i64::from(r.i32s[1]))?,
                3 => pg_leaf::resize(r.p[1], r.u64s[0])?,
                5 => pg_leaf::chunk_context(r.p[1]),
                6 => pg_leaf::create_context(r.p[0], r.p[1])?,
                _ => {
                    let settings = crate::plan::host::snapshot::planner_settings();
                    settings.current_context
                }
            };
        }
        3 => match k {
            0 => {
                let a = pg_leaf::copy_datum(r.u64s[0], i64::from(r.i32s[1]), i64::from(r.i32s[2]))?;
                r.u64s[0] = a;
            }
            1 => {
                let a = pg_leaf::text_datum(r.p[0])?;
                r.u64s[0] = a;
            }
            2 => r.p[0] = pg_leaf::text_cstring(r.u64s[0])?,
            3 => {
                let a = pg_leaf::text_with_len(r.p[0], i64::from(r.i32s[1]))?;
                r.p[0] = a;
            }
            4 => r.p[0] = pg_leaf::duplicate_n(r.p[0], r.i32s[1] as u64)?,
            5 => {
                let a = pg_leaf::packed_bytes(r.u64s[0])?;
                r = SiftUnPgReq::default();
                r.p[0] = a.data;
                r.u32s[0] = a.len as u32;
            }
            6 => {
                let a = pg_leaf::bytea_const(r.u64s[0], r.p[0])?;
                r.p[0] = a;
            }
            7 => {
                pg_leaf::copy_interval(r.u64s[0], r.p[0])?;
            }
            8 => r.f64s[0] = pg_leaf::widen(r.u64s[0])?,
            _ => {
                let a = pg_leaf::truncate_date(r.u64s[0], i64::from(r.i32s[1]))?;
                r.i32s[0] = a as i32;
            }
        },
        4 => match k {
            0 => {
                let a = pg_leaf::array_info(r.u64s[0])?;
                r = SiftUnPgReq::default();
                r.i32s[0..3].copy_from_slice(&[
                    a.dimensions as i32,
                    a.count as i32,
                    a.has_nulls as i32,
                ]);
                r.u32s[0] = a.element as u32;
                r.p[0] = a.array;
            }
            1 => {
                let a = pg_leaf::array_values(
                    r.p[0],
                    u64::from(r.u32s[0]),
                    i64::from(r.i32s[1]),
                    i64::from(r.i32s[2]),
                    i64::from(r.i32s[3]),
                )?;
                r.p[..2].copy_from_slice(&[a.values, a.nulls]);
                r.i32s[0] = a.count as i32;
            }
            2 | 3 => {
                if k == 2 {
                    let n = pg_leaf::exact_integer(r.p[0])?;
                    r = SiftUnPgReq::default();
                    r.i64s[0] = n.integer;
                    r.u64s[0] = n.exact;
                } else {
                    let n = pg_leaf::finite_double(r.p[0])?;
                    r.f64s[0] = n.value;
                    r.u64s[0] = n.finite;
                }
            }
            4 => {
                let a = pg_leaf::numeric_compare(r.u64s[0], 0, r.i64s[0])?;
                r.i32s[0] = a as i32;
            }
            _ => r.p[0] = pg_leaf::numeric_out(r.u64s[0])?,
        },
        5 => runtime::vector_expr(&mut r)?,
        6 => runtime::pipe_exec(&mut r)?,
        7 => runtime::tuple_exec(&mut r)?,
        8 => runtime::record_function(&mut r)?,
        9 => match k {
            0 => {
                let v = pg_leaf::json_root(r.u64s[0], core::ptr::null_mut())?;
                r = SiftUnPgReq::default();
                r.p[..2].copy_from_slice(&[v.root, v.numeric]);
                r.i32s[..2].copy_from_slice(&[v.count as i32, v.kind as i32]);
                r.u32s[0] = v.flags as u32;
            }
            1 => {
                r.p[0] = pg_leaf::json_iter(r.p[0])?;
                r.u64s[0] = 1;
            }
            2 => {
                let v = pg_leaf::json_next(r.p[0], r.p[1], i64::from(r.i32s[1]))?;
                r = SiftUnPgReq::default();
                r.p[..2].copy_from_slice(&[v.iterator, v.data]);
                r.i32s[..3].copy_from_slice(&[v.token as i32, v.kind as i32, v.len as i32]);
                r.u32s[0] = v.flags as u32;
            }
            3 => {
                let v = pg_leaf::json_key(r.p[0], r.p[1], i64::from(r.i32s[1]))?;
                r = SiftUnPgReq::default();
                r.i32s[..2].copy_from_slice(&[v.kind as i32, v.len as i32]);
                r.p[0] = v.data;
            }
            4 => r.u64s[0] = pg_leaf::json_datum(r.p[0])?,
            5 => {
                let v = pg_leaf::json_push(r.p[0], i64::from(r.i32s[1]), r.p[1])?;
                r = SiftUnPgReq::default();
                r.p[0] = v.value;
                r.i32s[0] = v.pairs as i32;
            }
            6 => r.u64s[0] = pg_leaf::json_literal(r.p[0], r.p[1])?,
            7 => r.u64s[0] = pg_leaf::json_sizes()?.value,
            _ => r.u64s[0] = pg_leaf::json_sizes()?.build,
        },
        10 => match k {
            0 => {
                let v = pg_leaf::json_path(r.u64s[0])?;
                r = SiftUnPgReq::default();
                r.p[0] = v.path;
                r.u32s[0] = v.header as u32;
            }
            1 | 4 => {
                let f = if k == 1 {
                    pg_leaf::path_init
                } else {
                    pg_leaf::path_arg
                };
                r.i32s[0] = f(r.p[0], r.p[1])? as i32;
                r.u64s[0] = 0;
            }
            2 => {
                let v = pg_leaf::path_next(r.p[0], r.p[1])?;
                r.i32s[0] = v.kind as i32;
                r.u64s[0] = v.found;
            }
            3 => r.u64s[0] = pg_leaf::path_has_next(r.p[0])?,
            5 => {
                let v = pg_leaf::path_args(r.p[0], r.p[1], r.p[2])?;
                r.i32s[..2].copy_from_slice(&[v.lhs as i32, v.rhs as i32]);
            }
            6 => {
                let v = pg_leaf::path_string(r.p[0])?;
                r.p[0] = v.data;
                r.i32s[0] = v.len as i32;
            }
            7 => r.u64s[0] = pg_leaf::path_compare(r.p[0])?,
            8 => {
                r.p[0] = pg_leaf::path_key(r.p[0])?;
                r.u64s[0] = 14;
            }
            9 => r.u64s[0] = pg_leaf::path_literal(r.p[0], r.p[1], r.p[2])?,
            10 => {
                let v = pg_leaf::path_vars(r.p[0])?;
                r.p[0] = v.vars;
                r.u64s[0] = v.ok;
            }
            _ => r.u64s[0] = pg_leaf::json_sizes()?.item,
        },
        _ => {}
    }
    Ok(r)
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
