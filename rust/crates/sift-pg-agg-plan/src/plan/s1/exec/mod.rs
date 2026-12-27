//! `s1_exec` leaf ops (`1..=7, 20, 22, 23`) over `ap_host`.

use crate::hooks::{sift_agg_pct_cont_of, sift_agg_pct_disc_of};
use crate::plan::host::inlines::{pack, read_fields};
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;
#[cfg(feature = "host-pg")]
pub mod star_lazy;
#[cfg(feature = "host-pg")]
pub mod star_leaves;

use core::ffi::{CStr, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{op_e, p2u, u2p};
use crate::plan::host::client::{
    SiftApArgs, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_ptr, node_tags, read,
};
use crate::plan::host::fields::*;
use crate::plan::s1::host::S1Io;

use crate::hooks::agg_osa_takes;
use crate::hooks::sift_agg_pipe_finish;
use crate::hooks::sift_approx_fold_vec_row;
use crate::hooks::sift_approx_vec_ok;
use crate::hooks::sift_mem_init;
use crate::hooks::sift_mem_release_os;
use crate::hooks::sift_mem_trim_os;
use crate::hooks::sift_mem_used;
use crate::hooks::sift_store_ops_for_oid;
use crate::ile::keys_src::sift_agg_source_enter;
use crate::ile::util::sift_agg_rel_open;
use crate::plan::bridge::shells::sift_star_dim_finish;
use crate::plan::bridge::shells::sift_star_dim_free;
use crate::plan::bridge::shells::sift_star_intersect_empty;
use crate::plan::bridge::shells::sift_star_intersect_pushes;
use crate::plan::bridge::shells_spill::sift_star_radix_fit;
use crate::plan::bridge::shells_spill::sift_star_radix_free;
use crate::plan::bridge::shells_spill::sift_star_radix_load;
use crate::plan::bridge::shells_spill::sift_star_radix_new;
use crate::plan::bridge::shells_spill::sift_star_radix_put;
use crate::plan::bridge::shells_spill::sift_star_radix_spill_dim;
use crate::plan::bridge::shells_spill::sift_star_radix_stream_nulls;
use crate::plan::dim::cache::sift_dimcache_stamped;
use crate::plan::dim::keyed_open::sift_dimcache_keyed_close;
use crate::plan::dim::keyed_open::sift_dimcache_keyed_next;
use crate::plan::dim::keyed_open::sift_dimcache_keyed_open;
use crate::plan::dim::plan::sift_dimcache_find;
use crate::plan::dim::plan::sift_dimcache_keep;
use crate::plan::dim::plan::sift_dimcache_read_cx;
use crate::plan::dim::plan::sift_dimcache_try;
use crate::plan::expr::lower::sift_agg_input_add_value;
use crate::plan::expr::lower::sift_agg_input_bind;
use crate::plan::expr::lower::sift_agg_input_init_rel;
use crate::plan::expr::lower::sift_agg_input_init_table;
use crate::plan::fuse::exec_safety::agg_lookup_skip_unsafe;
use crate::plan::fuse::exec_safety::sift_agg_subplan_is_quiet;
use crate::plan::join::lookup_found::sift_agg_found_flat_map;
use crate::plan::join::lookup_found::sift_agg_found_open;
use crate::plan::join::lookup_found::sift_agg_found_serves;
use crate::plan::join::shared_dim::sift_agg_shared_dim_abort;
use crate::plan::join::shared_dim::sift_agg_shared_dim_cx;
use crate::plan::join::shared_dim::sift_agg_shared_dim_open;
use crate::plan::join::shared_dim::sift_agg_shared_dim_publish;
use crate::plan::node::datum::sift_agg_native_datum;
use crate::plan::node::datum::sift_agg_numeric_nan;
use crate::plan::node::datum::sift_agg_vec_datum;
use crate::plan::order::bsort::sift_bsort_end;
use crate::plan::order::bsort_cursor::sift_bsort_finish;
use crate::plan::order::bsort_cursor::sift_bsort_get_slot;
use crate::plan::order::bsort_cursor::sift_bsort_put_raw;
use crate::plan::order::bsort_cursor::sift_bsort_put_slot;
use crate::plan::order::bsort_cursor::sift_bsort_skip;
use crate::plan::order::osa::agg_mode_finish;
use crate::plan::order::osa::agg_mode_free;
use crate::plan::order::osa::agg_mode_new;
use crate::plan::order::osa::agg_mode_take;
use crate::plan::order::osa::agg_osa_hold;
use crate::plan::order::osa::agg_osa_put;
use crate::plan::order::osa::agg_osa_release;
use crate::plan::order::osa::agg_osa_take;
use crate::plan::pb::exports::part3::sift_agg_step_open;
use crate::plan::pb::exports::part3::sift_star_lazy_match_const_col;
use crate::plan::pb::exports::part3::sift_star_lazy_match_index_keys_at;
use crate::plan::pb::exports::part3::sift_star_lazy_resolve_ios_var;
use crate::plan::pb::exports::part3::sift_star_lazy_rewrite_ios_expr;
use crate::plan::pb::exports::part3::sift_star_lazy_set_index;
use crate::plan::scope::scan_shell::sift_star_read_of;
use crate::plan::scope::scan_shell::sift_star_shape_of;
use crate::plan::scope::scan_shell::sift_star_take_row;
use crate::plan::star::exec::sift_star_dim_add;
use crate::plan::star::exec::sift_star_dim_add_key;

use crate::plan::host::externs::sift_ap_s1_cb;

use crate::plan::s1::exec::star_lazy::star_lazy_leaf;
use crate::plan::s1::exec::star_leaves::{star_leaves_leaf, star_run_leaf};

fn gen_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let [sub, i1, ..] = io.i;
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let mut ap = SiftApArgs::default();
    match sub {
        1 => {
            pack!(ap, p = [u2p(a0)], i = [1]);
            Ok(p2u(op_e(operations::star_build, 6, ap)?.p[0]))
        }
        2 => {
            pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a2, a3]);
            Ok(p2u(op_e(operations::star_build, 0, ap)?.p[0]))
        }
        4 => match i1 {
            0 => {
                read_fields!(
                    u2p(a0),
                    rbv = FD_AGGGENAGG_RBYVAL,
                    rl = FD_AGGGENAGG_RLEN,
                    inl = FD_AGGGENAGG_INITNULL,
                    tt = FD_AGGGENAGG_TRANSTYPE,
                    st = FD_AGGGENAGG_STRICT,
                    hc = FD_AGGGENAGG_HAS_COMBINE,
                    srt = FD_AGGGENAGG_SORT
                );
                ap.p[0] = u2p(a0);
                let ex = op_e(operations::star_build, 6, ap)?;
                io.out[1..4].copy_from_slice(&[
                    rbv | ((rl as u16 as u64) << 16) | (inl << 32),
                    tt,
                    st | (ex.u[0] << 1) | (hc << 2) | (ex.u[1] << 3),
                ]);
                Ok(srt)
            }
            1 => {
                let [md, ns, iv, dr] = fd_batch(u2p(a0), AGG_MODE_FIELDS);
                io.out[1..4].copy_from_slice(&[md, ns, iv]);
                Ok(dr)
            }
            2 => {
                let [dr, dn] = fd_batch(u2p(a0), [FD_AGGGENAGG_DIR, FD_AGGGENAGG_DIRNULL]);
                arr_rw(u2p(dr), 8, a1, true, a2);
                arr_rw(u2p(dn), 1, a1, true, u64::from(a3 != 0));
                Ok(0)
            }
            3 => {
                let ok = invoke::call!(sift_approx_vec_ok, bool_ptr, a0)?;
                fd_set(u2p(a0), FD_AGGGENAGG_HLL_VEC, ok);
                Ok(0)
            }
            4 => {
                fd_set(u2p(a0), FD_AGGGENAGG_NSID, a1);
                Ok(0)
            }
            5 => {
                let md = fd_get(u2p(a0), FD_AGGGENAGG_MODE);
                if md != 0 {
                    invoke::call!(agg_mode_free, void_ptr, md)?;
                }
                fd_set_batch(u2p(a0), [(FD_AGGGENAGG_SORT, 0), (FD_AGGGENAGG_MODE, 0)]);
                Ok(0)
            }
            6 => {
                fd_set(u2p(a0), FD_AGGGENAGG_SORT, a1);
                let md = invoke::call!(agg_mode_new, ptr_ptr_ptr_int, a0, a2, a3)?;
                fd_set(u2p(a0), FD_AGGGENAGG_MODE, md);
                Ok(0)
            }
            _ => Ok(fd_get(u2p(a0), FD_AGGGENAGG_CX)),
        },
        5 => {
            read_fields!(
                u2p(a0),
                rf = FD_AGGGENAGG_REF,
                ord = FD_AGGGENAGG_ORDERED,
                dist = FD_AGGGENAGG_DISTINCT,
                rbv = FD_AGGGENAGG_RBYVAL
            );
            ap.p[0] = u2p(a0);
            let ex = op_e(operations::star_build, 6, ap)?;
            let varies = ex.u[2] != 0;
            let ty0 = ex.u[3];
            read_fields!(
                u2p(rf),
                fnoid = FD_AGGREF_AGGFNOID,
                da = FD_AGGREF_AGGDIRECTARGS,
                dd = FD_AGGREF_AGGDISTINCT,
                ao = FD_AGGREF_AGGORDER
            );
            let mut pd = false;
            let w = fnoid == 3984 && varies; // F_MODE == 3984
            let pc = varies
                && invoke::call!(
                    sift_agg_pct_cont_of,
                    bool_ptr_ptr,
                    rf,
                    p2u((&mut pd as *mut bool).cast())
                )? != 0;
            let pdisc = !pc
                && varies
                && invoke::call!(
                    sift_agg_pct_disc_of,
                    bool_ptr_ptr,
                    rf,
                    p2u((&mut pd as *mut bool).cast())
                )? != 0;
            let cut = if pc || pdisc || dist != 0 {
                0
            } else {
                let mut ca = SiftApArgs::default();
                ca.p[0] = u2p(rf);
                ca.i[0] = 2;
                op_e(operations::star_build, 6, ca)?.u[0]
            };
            io.out[1] = if pc || pdisc {
                let c0 = u2p(list_ptr(u2p(da), 0));
                read::const_value(c0 as u64)
            } else {
                0.0f64.to_bits()
            };
            io.out[2] = cut;
            io.out[3] = if ord != 0 && !w && !pc && !pdisc {
                0
            } else if dd != 0 {
                dd
            } else {
                ao
            };
            Ok(u64::from(w)
                | (u64::from(pc) << 1)
                | (u64::from(pdisc) << 2)
                | (u64::from(pd) << 3)
                | (u64::from((pc || pdisc) && ty0 == 701) << 4)
                | (dist << 5)
                | (rbv << 6))
        }
        6 => {
            read_fields!(
                u2p(a0),
                so = FD_SORTGROUPCLAUSE_SORTOP,
                eo = FD_SORTGROUPCLAUSE_EQOP,
                nf = FD_SORTGROUPCLAUSE_NULLS_FIRST
            );
            let ap = pg_leaf::sort_tle(u2p(a0), u2p(a1))?;
            let tle = ap;
            io.out[1..4].copy_from_slice(&[so | (eo << 32), read::tle_expr(tle as u64), nf]);
            Ok(p2u(tle))
        }
        8 => {
            pack!(
                ap,
                p = [a0, a1, a2].map(u2p),
                u[1] = [
                    if i1 == 3 { a3 } else { a2 },
                    if i1 == 3 { a4 } else { a3 },
                    a4
                ],
                i = [i1, a5 as i64]
            );
            Ok(op_e(operations::star_build, 1, ap)?.u[0])
        }
        9 => {
            pack!(
                ap,
                p = [a0, a1, a2].map(u2p),
                u[1] = [if i1 == 1 { a2 } else { a4 }],
                i = [i1]
            );
            let r = op_e(operations::star_build, 2, ap)?;
            io.out[1..3].copy_from_slice(&[r.u[1], r.u[2]]);
            Ok(r.u[0])
        }
        10 => {
            pack!(
                ap,
                p = [u2p(a0), u2p(a1), u2p(if i1 == 0 { a3 } else { a2 })],
                u[1] = [a2],
                i = [i1]
            );
            let r = op_e(operations::star_build, 3, ap)?;
            io.out[1] = p2u(r.p[0]);
            Ok(r.u[0])
        }
        11 => {
            pack!(ap, p = [u2p(a0)], u[1] = [a1, a2, a3], i = [i1]);
            let r = op_e(operations::star_build, 5, ap)?;
            if i1 < 0 {
                Ok(r.u[0])
            } else if i1 == 0 {
                io.out[1..4].copy_from_slice(&[p2u(r.p[0]), r.u[1], r.u[2]]);
                Ok(r.u[0])
            } else if r.u[0] != 0 {
                io.out[1] = r.u[1];
                Ok(p2u(r.p[0]))
            } else {
                Ok(0)
            }
        }
        12 => {
            pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a2]);
            let r = op_e(operations::star_build, 4, ap)?;
            io.out[1] = r.u[1];
            Ok(r.u[0])
        }
        13 => {
            invoke::call!(
                sift_approx_fold_vec_row,
                void_ptr_ptr_ptr_u16,
                a0,
                a1,
                a2,
                a3
            )?;
            Ok(0)
        }
        14 => invoke::call!(agg_osa_takes, bool_ptr_ptr, a0, a1),
        15 => invoke::call!(agg_mode_take, bool_ptr_u32_u64, a0, a1, a2),
        16 => {
            let ap = pg_leaf::expanded(a0)?;
            Ok(ap)
        }
        17 => invoke::call!(agg_osa_put, bool_ptr_u32_ptr_ptr, a1, a2, a3, a4),
        18 => invoke::call!(agg_osa_take, ptr_ptr_ptr_ptr_ptr, a0, a1, a2, a3),
        19 => {
            invoke::call!(agg_osa_release, void_ptr, a0)?;
            pack!(ap, p = [u2p(fd_get(u2p(a0), FD_AGGGENAGG_CX))], i = [5]);
            op_e(operations::star_exec, 1, ap).map(|_| 0)
        }
        20 => {
            invoke::call!(agg_osa_hold, void_ptr_ptr, a0, a1)?;
            fd_set(u2p(a1), FD_AGGGENAGG_NSID, 0);
            Ok(0)
        }
        21 => invoke::call!(agg_mode_finish, void_ptr_ptr_ptr_u32, a0, a1, a2, a3).map(|_| 0),
        _ => {
            let ap = pg_leaf::operator_info(a0)?;
            Ok(ap.function)
        }
    }
}

pub fn exec_leaf(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let [i0, i1, _, _] = io.i;
    let mut ap = SiftApArgs::default();
    match op {
        1 => match i0 {
            0 => Ok(p2u(pg_leaf::context_alloc(u2p(a0), a1)?)),
            1 => Ok(p2u(pg_leaf::context_zero(u2p(a0), a1)?)),
            2 => {
                let _ = pg_leaf::reset_context(u2p(a0))?;
                Ok(0)
            }
            3 => {
                let _ = pg_leaf::delete_context(u2p(a0))?;
                if a1 != 0 {
                    let _ = pg_leaf::free(u2p(a1))?;
                }
                Ok(0)
            }
            4 => Ok(p2u(pg_leaf::create_context(u2p(a0), u2p(a1))?)),
            5 => {
                let _ = pg_leaf::ast_check_stack()?;
                Ok(0)
            }
            6 => Ok(p2u(pg_leaf::small_context(u2p(a0), u2p(a1))?)),
            7 => Ok(p2u(pg_leaf::switch(u2p(a0)))),
            8 => pg_leaf::allocated(u2p(a0), a1),
            9 => {
                let _ = pg_leaf::free(u2p(a0))?;
                Ok(0)
            }
            11 => {
                let g0 = crate::plan::host::snapshot::planner_settings();
                Ok(p2u(g0.current_context))
            }
            _ => Ok(p2u(pg_leaf::aligned(u2p(a0), a1, a2, a3 as i64)?)),
        },
        2 => match i0 {
            0 => {
                let ap = pg_leaf::template_desc(a0 as i64)?;
                Ok(p2u(ap))
            }
            1 => {
                pack!(ap, p = [u2p(a0), u2p(a2)], u[1] = [a1, a3], i = [9, i1]);
                op_e(operations::star_exec, 1, ap).map(|_| 0)
            }
            2 => {
                pack!(ap, p = [u2p(a0)], u[1] = [a1, a2], i = [0]);
                op_e(operations::star_exec, 1, ap).map(|_| 0)
            }
            3 => crate::plan::host::inlines::sift_tupdesc_finalize(u2p(a0)).map(|_| 0),
            4 => {
                let ap = pg_leaf::single_slot(u2p(a0), a1 as i64)?;
                Ok(p2u(ap))
            }
            5 => pg_leaf::drop_slot(u2p(a0)).map(|_| 0),
            6 => pg_leaf::clear_tuple(u2p(a0)).map(|_| 0),
            7 => pg_leaf::store_virtual(u2p(a0)).map(|v| v as u64),
            8 => {
                let ap = pg_leaf::slot_attr(u2p(a0), a1 as i64)?;
                io.out[1] = ap.is_null;
                Ok(ap.value)
            }
            9 => {
                let ap = pg_leaf::slot_info(u2p(a0), 0)?;
                arr_rw(ap.values, 8, a1, true, a2);
                arr_rw(ap.nulls, 1, a1, true, u64::from(a3 != 0));
                Ok(0)
            }
            10 => {
                let ap = pg_leaf::slot_info(u2p(a0), 0)?;
                let n = ap.natts as usize;
                // SAFETY: `ap.nulls` is `tts_isnull[natts]`.
                unsafe { ptr::write_bytes(ap.nulls.cast::<u8>(), 1, n) };
                Ok(0)
            }
            11 => pg_leaf::copy_slot(u2p(a0), u2p(a1)).map(|v| v as u64),
            12 | 13 => {
                pack!(ap, p = [u2p(a0)], i = [i0 - 11]);
                Ok(p2u(op_e(operations::star_exec, 1, ap)?.p[0]))
            }
            14 => {
                pack!(ap, p = [a0, a1, a2, a3, a4].map(u2p), i = [3]);
                Ok(p2u(op_e(operations::star_exec, 1, ap)?.p[0]))
            }
            16 => {
                let ap = pg_leaf::slot_info(u2p(a0), 0)?;
                Ok(ap.is_null)
            }
            _ => pg_leaf::project(u2p(a0)).map(|v| v as u64),
        },
        3 => match i0 {
            0 => {
                if a0 != 0 {
                    let ap = pg_leaf::expr_context(u2p(fd_get(u2p(a0), FD_PLANSTATE_STATE)))?;
                    Ok(p2u(ap))
                } else {
                    ap.i[0] = 4;
                    Ok(p2u(op_e(operations::star_exec, 1, ap)?.p[0]))
                }
            }
            1 => crate::plan::host::inlines::reset_expr_context(u2p(a0)).map(|_| 0),
            2 | 3 => {
                pack!(ap, p = [u2p(a0)], i = [i0 + 3]);
                op_e(operations::star_exec, 1, ap).map(|_| 0)
            }
            4 => pg_leaf::init_expr(u2p(a0), u2p(a1)).map(|v| v as u64),
            5 => pg_leaf::init_qual(u2p(a0), u2p(a1)).map(|v| v as u64),
            6 => {
                pack!(ap, p = [u2p(a0), u2p(a1)], i = [7]);
                let r = op_e(operations::star_exec, 1, ap)?;
                io.out[1] = r.u[1];
                Ok(r.u[0])
            }
            7 => {
                let ap = pg_leaf::exec_qual(u2p(a0), u2p(a1), core::ptr::null_mut())?;
                Ok(ap)
            }
            8 => {
                let ap = pg_leaf::copy_datum(a0, i64::from(a1 != 0), (a2 as u16 as i16) as i64)?;
                Ok(ap)
            }
            9 => {
                let ap = pg_leaf::datum_size(a0, u64::from(a1 != 0), (a2 as u16 as i16) as i64)?;
                Ok(ap)
            }
            11 => {
                if a2 == 1 {
                    fd_set(u2p(a0), FD_EXPRCONTEXT_ECXT_SCANTUPLE, a1);
                } else if a2 == 2 {
                    fd_set(u2p(a0), FD_EXPRCONTEXT_ECXT_OUTERTUPLE, a1);
                }
                let cx = fd_get(u2p(a0), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
                io.out[1] = pg_leaf::allocated(u2p(cx), 0)?;
                Ok(cx)
            }
            12 => {
                let ap = pg_leaf::packed_bytes(a0)?;
                io.out[1] = ap.len;
                Ok(p2u(ap.data))
            }
            13 => pg_leaf::proc_node(u2p(a0)).map(|v| v.slot as u64),
            _ => pg_leaf::rescan(u2p(a0)).map(|_| 0),
        },
        4 => {
            pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a1, a2], i = [i0]);
            let r = op_e(operations::star_exec, 0, ap)?;
            if i0 == 0 {
                Ok(p2u(r.p[0]))
            } else if i0 == 2 {
                io.out[1] = r.u[1];
                Ok(r.u[0])
            } else {
                Ok(r.u[0])
            }
        }
        5 => match i0 {
            0 => {
                pack!(ap, p = [u2p(a0)], u[1] = [a1], i = [8]);
                Ok(p2u(op_e(operations::star_exec, 1, ap)?.p[0]))
            }
            1 => {
                pack!(ap, p = [u2p(a0)], u[1] = [a1, a2, a3], i = [10]);
                Ok(op_e(operations::star_exec, 1, ap)?.u[0])
            }
            2 => {
                let mut nl = false;
                let d = invoke::call!(
                    sift_agg_vec_datum,
                    u64_ptr_u16_u32_int_ptr,
                    a0,
                    a1,
                    a2,
                    a3 as i32 as i64 as u64,
                    p2u((&mut nl as *mut bool).cast())
                )?;
                io.out[1] = u64::from(nl);
                Ok(d)
            }
            3 => invoke::call!(
                sift_agg_native_datum,
                u64_ptr_u16_u32_int,
                a0,
                a1,
                a2,
                a3 as i32 as i64 as u64
            ),
            4 => {
                pack!(
                    ap,
                    p = [u2p(a1)],
                    p[2] = [u2p(a4)],
                    u[1] = [a0, a2, a3],
                    i = [15]
                );
                op_e(operations::star_exec, 1, ap).map(|_| 0)
            }
            5 => {
                pack!(ap, p = [a0, a1, a2, a3, a4].map(u2p), i = [11]);
                Ok(op_e(operations::star_exec, 1, ap)?.u[0])
            }
            6 => {
                let mut v: *const c_void = ptr::null();
                invoke::call!(
                    sift_agg_step_open,
                    bool_ptr_ptr_u32_ptr_ptr,
                    a0,
                    a1,
                    1,
                    a2,
                    p2u((&mut v as *mut *const c_void).cast())
                )?;
                Ok(0)
            }
            7 => invoke::call!(sift_agg_numeric_nan, u64),
            13 => {
                let ap = pg_leaf::float8(f64::from_bits(a0))?;
                Ok(ap)
            }
            14 => {
                pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a2, a3], i = [14, i1]);
                Ok(p2u(op_e(operations::star_exec, 1, ap)?.p[0]))
            }
            _ => {
                let items = u2p(fd_get(u2p(a0), FD_SIFTAGGEXEC_ITEM));
                Ok(arr_rw(items, 8, i1 as u64, false, 0))
            }
        },
        6 => match i0 {
            0 => {
                pack!(ap, p = [a0, a2, a3].map(u2p), u[1] = [a1], i = [17]);
                Ok(p2u(op_e(operations::star_exec, 1, ap)?.p[0]))
            }
            1 => invoke::call!(sift_bsort_put_raw, void_ptr_u64_ptr_u32, a0, a1, a2, a3).map(|_| 0),
            2 => invoke::call!(sift_bsort_finish, void_ptr, a0).map(|_| 0),
            3 => {
                pack!(ap, p = [u2p(a0)], i = [12]);
                let r = op_e(operations::star_exec, 1, ap)?;
                io.out[1] = p2u(r.p[0]);
                Ok(r.u[0])
            }
            4 => invoke::call!(sift_bsort_skip, bool_ptr_u64, a0, i1 as u64).map(|_| 0),
            5 => {
                pack!(ap, p = [a0, a1, a2, a3, a4, a5].map(u2p), i = [16, i1]);
                Ok(p2u(op_e(operations::star_exec, 1, ap)?.p[0]))
            }
            6 => invoke::call!(sift_bsort_put_slot, void_ptr_ptr, a0, a1).map(|_| 0),
            7 => invoke::call!(sift_bsort_get_slot, bool_ptr_bool_ptr, a0, 1, a1),
            8 => invoke::call!(sift_bsort_end, void_ptr, a0).map(|_| 0),
            9 => {
                pack!(
                    ap,
                    p = [u2p(a0), u2p(a1)],
                    u[1] = [a2, a3],
                    i = [13, a4 as i64]
                );
                op_e(operations::star_exec, 1, ap).map(|_| 0)
            }
            10 => Ok(p2u(pg_leaf::own(u2p(a0), u2p(a1), u2p(a2))?)),
            _ => {
                fd_set(u2p(a0), FD_SIFTRSOWNED_PTR, 0);
                Ok(0)
            }
        },
        7 => gen_leaf(io),
        20 => star_leaves_leaf(io),
        22 => star_lazy_leaf(io),
        23 => star_run_leaf(io),
        _ => Ok(0),
    }
}

const AGG_MODE_FIELDS: [u16; 4] = [
    FD_AGGGENAGG_MODE,
    FD_AGGGENAGG_NSID,
    FD_AGGGENAGG_INITVAL,
    FD_AGGGENAGG_DIR,
];

fn scan_state(io: &mut S1Io, kind: i64) -> Result<u64, SiftError> {
    let args = SiftApArgs::default()
        .with_p(&[u2p(io.a[0])])
        .with_i(&[kind]);
    let r = op_e(operations::star_exec, 2, args)?;
    io.out[1..].copy_from_slice(&[p2u(r.p[0]), p2u(r.p[1]), p2u(r.p[2])]);
    Ok(r.u[0])
}
