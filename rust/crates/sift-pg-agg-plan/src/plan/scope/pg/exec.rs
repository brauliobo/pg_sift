//! `exec` backend for `agg::plan::scope::pg`.

#![cfg(feature = "host-pg")]

use crate::plan::host::inlines::{host_op, read_fields};
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::plan::host::client::{SiftApArgs, fd_batch, fd_get, fd_set, fd_set_batch};
use crate::plan::host::fields::*;

pub fn exec_ap(op: u32, a: u64, b: u64, c: i32, in_u64: &[u64; 16]) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let mut ap = SiftApArgs::default();
    let code = op * 8 + c as u32;
    let g = |i: usize| in_u64[i];
    match code {
        8 => {
            if b == 1 {
                let settings = crate::plan::host::snapshot::planner_settings();
                out = [
                    settings.operator_cost.to_bits(),
                    settings.tuple_cost.to_bits(),
                    settings.index_cost.to_bits(),
                    settings.seq_cost.to_bits(),
                ];
            } else if b == 2 {
                let settings = crate::plan::host::snapshot::planner_settings();
                let rpc = settings.random_cost.to_bits();
                let psc = settings.setup_cost.to_bits();
                let csb = settings.cache_bytes;
                let g2 = crate::plan::host::snapshot::plan_limits();
                out = [rpc, psc, g2.scope_members, csb];
            } else {
                let settings = crate::plan::host::snapshot::planner_settings();
                let fl = settings.flags;
                let pg_ver = settings.version & 0xFFFF_FFFF;
                let wm = settings.work_mem as u64;
                let mpw = settings.max_workers as u64;
                let g2 = crate::plan::host::snapshot::plan_limits();
                let rme = g2.memo_entries;
                let g3 = crate::plan::host::snapshot::planner_constants();
                let juo = g3.encoding & 0xFFFF;
                let bits = ((fl >> 2) & 1)
                    | ((fl & 1) << 1)
                    | (((fl >> 6) & 1) << 2)
                    | (((fl >> 1) & 1) << 3)
                    | (((fl >> 3) & 1) << 4)
                    | (((fl >> 4) & 1) << 5)
                    | (((fl >> 5) & 1) << 6)
                    | (((fl >> 7) & 1) << 7)
                    | (u64::from(pg_ver >= 190_000) << 8)
                    | (juo << 16);
                out = [bits, wm, mpw, rme];
            }
        }
        9 => match b {
            0 => {
                let settings = crate::plan::host::snapshot::planner_settings();
                out[0] = p2u(settings.current_context);
            }
            1 => out[0] = p2u(pg_leaf::switch(u2p(a))),
            2 => out[0] = p2u(pg_leaf::create_context(u2p(a), u2p(g(0)))?),
            3 => {
                pg_leaf::delete_context(u2p(a))?;
            }
            4 => out[0] = p2u(pg_leaf::context_alloc(u2p(a), g(0))?),
            5 => out[0] = p2u(pg_leaf::context_zero(u2p(a), g(0))?),
            6 => {
                let ap = pg_leaf::route_callback()?;
                let cb = ap;
                pg_leaf::on_reset(u2p(a), cb, u2p(a))?;
            }
            7 => out[0] = p2u(pg_leaf::huge_zero(u2p(a), g(0))?),
            _ => out[0] = p2u(pg_leaf::own(u2p(a), u2p(g(0)), u2p(g(1)))?),
        },
        16 => match g(7) {
            0 => out[0] = p2u(pg_leaf::init_node(u2p(a), u2p(b), g(0) as i64)?),
            1 => pg_leaf::end_node(u2p(a))?,
            2 => pg_leaf::rescan(u2p(a))?,
            3 => out[0] = p2u(pg_leaf::proc_node(u2p(a))?.slot),
            4 => out[0] = p2u(pg_leaf::init_expr(u2p(a), u2p(b))?),
            5 => out[0] = p2u(pg_leaf::init_qual(u2p(a), u2p(b))?),
            6 => {
                let v = pg_leaf::eval_switch(u2p(a), u2p(b))?;
                out = [v.value, v.is_null, v.ty, 0];
            }
            7 => out[0] = pg_leaf::exec_qual(u2p(a), u2p(b), u2p(g(0)))?,
            8 => pg_leaf::runtime_keys(u2p(a), u2p(b), g(0) as i64)?,
            9 => pg_leaf::custom_rescan(u2p(a))?,
            _ => {}
        },
        17 => match b {
            0 => {
                read_fields!(
                    u2p(a),
                    ec = FD_PLANSTATE_PS_EXPRCONTEXT,
                    st = FD_PLANSTATE_STATE,
                    pl = FD_PLANSTATE_PLAN
                );
                let [sn, qc] = fd_batch(u2p(st), [FD_ESTATE_ES_SNAPSHOT, FD_ESTATE_ES_QUERY_CXT]);
                out = [ec, sn, qc, pl];
            }
            1 => {
                read_fields!(
                    u2p(a),
                    cps = FD_CUSTOMSCANSTATE_CUSTOM_PS,
                    pi = FD_PLANSTATE_PS_PROJINFO,
                    ec = FD_PLANSTATE_PS_EXPRCONTEXT
                );
                let pt = fd_get(u2p(ec), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
                // Using ap_fds: let's add FD_SCANSTATE_SS_SCANTUPLESLOT in agg_plan_pg_ast.c!
                let sl = fd_get(u2p(a), FD_SCANSTATE_SS_SCANTUPLESLOT);
                out = [sl, cps, pi, pt];
            }
            2 => {
                fd_set(u2p(a), FD_CUSTOMSCANSTATE_CUSTOM_PS, g(0));
                if g(1) != 0 {
                    fd_set(u2p(a), FD_PLANSTATE_LEFTTREE, g(1));
                }
            }
            3 => {
                if a == 0 {
                    out[0] = 1;
                } else {
                    let ap = pg_leaf::slot_info(u2p(a), 0)?;
                    out = [ap.is_null, ap.natts, p2u(ap.values), p2u(ap.nulls)];
                }
            }
            4 => {
                if a != 0 {
                    let ap = pg_leaf::slot_info(u2p(a), 0)?;
                    out[0] = p2u(ap.desc);
                }
                if g(0) != 0 {
                    let ap = pg_leaf::result_count(u2p(g(0)))?;
                    out[1] = ap;
                }
            }
            5 | 6 => {
                let ap = pg_leaf::scope_shell(u2p(a), u2p(g(1)), i64::from(g(0) != 0))?;
                out[0] = p2u(ap);
            }
            7 => {
                let st = fd_get(u2p(a), FD_PLANSTATE_STATE);
                out[0] = fd_get(u2p(st), FD_ESTATE_ES_PARAM_LIST_INFO);
            }
            8 => {
                let ext = fd_get(u2p(a), FD_SIFTAGGSPEC_EXT);
                out[0] = fd_get(u2p(ext), FD_SIFTAGGEXT_UNNEST);
            }
            _ => match g(0) {
                0 => fd_set(u2p(a), FD_SIFTAGGSPEC_RELID, g(1)),
                1 => out[0] = fd_get(u2p(a), FD_SIFTAGGSPEC_INDEXQUAL),
                2 => fd_set(u2p(a), FD_SIFTAGGSPEC_SCOPE_WEIGHTS, g(1)),
                _ => fd_set_batch(
                    u2p(a),
                    [(FD_SIFTAGGSPEC_RELID, 0), (FD_SIFTAGGSPEC_IS_TABLE, 0)],
                ),
            },
        },
        18 => match b {
            0 => {
                pg_leaf::clear_tuple(u2p(a))?;
            }
            1 => out[0] = pg_leaf::store_virtual(u2p(a))? as u64,
            2 => out[0] = pg_leaf::copy_slot(u2p(a), u2p(g(0)))? as u64,
            3 => out[0] = pg_leaf::project(u2p(a))? as u64,
            4 => {
                pg_leaf::slot_info(u2p(a), 1)?;
            }
            5 => fd_set_batch(
                u2p(a),
                [
                    (FD_EXPRCONTEXT_ECXT_SCANTUPLE, g(0)),
                    (FD_EXPRCONTEXT_ECXT_OUTERTUPLE, g(1)),
                ],
            ),
            6 => {
                let ap = pg_leaf::slot_attr(u2p(a), g(0) as i64)?;
                out[0] = ap.value;
                out[1] = ap.is_null;
            }
            10 => out[0] = fd_get(u2p(a), FD_EXPLAINSTATE_ANALYZE),
            11 => {
                pg_leaf::explain_text(u2p(a), u2p(g(0)), u2p(g(1)))?;
            }
            12 => {
                pg_leaf::explain_integer(u2p(a), u2p(g(0)), g(1) as i64)?;
            }
            13 => {
                crate::plan::host::inlines::pgstat_count_index_scan(u2p(a))?;
            }
            14 | 15 => {
                ap.u[0] = 0;
                ap.u[1] = u64::from(b == 15);
                ap.p[0] = u2p(a);
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                operations::scope_exec(&mut ap)?;
            }
            _ => {}
        },
        24 => {
            host_op!(
                ap,
                scope_exec,
                u = [1],
                p = [u2p(a), u2p(b), in_u64.as_ptr().cast_mut().cast()]
            )?;
            if g(0) == 1 {
                out[0] = p2u(ap.p[0]);
                out[1] = p2u(ap.p[1]);
            } else {
                out[0] = ap.u[0];
            }
        }
        25 => {
            ap.u[0] = 2;
            ap.u[1] = b;
            ap.p[0] = u2p(a);
            ap.i[0] = a as i64;
            ap.p[2] = in_u64.as_ptr().cast_mut().cast();
            operations::scope_exec(&mut ap)?;
            if b == 0 {
                out[0] = p2u(ap.p[0]);
            } else if b == 2 {
                out[0] = p2u(ap.p[0]);
                out[1] = ap.u[0];
            } else if b > 3 {
                out[0] = p2u(ap.p[0]);
                out[1] = p2u(ap.p[1]);
            } else {
                out[0] = ap.u[0];
            }
        }
        32 | 33 | 34 | 40 | 41 => {
            ap.u[0] = match code {
                32 => 3,
                33 => 4,
                34 => 5,
                40 => 6,
                _ => 7,
            };
            host_op!(
                ap,
                scope_exec,
                u[1] = [b],
                p = [u2p(a), u2p(b), in_u64.as_ptr().cast_mut().cast()]
            )?;
            out = [ap.u[0], ap.u[1], ap.u[2], ap.u[3]];
        }
        _ => {}
    }
    Ok(out)
}
