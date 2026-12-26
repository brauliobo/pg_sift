//! `s1_exec` leaf ops (`1..=7, 20, 22, 23`) over `ap_host`.

use crate::hooks::{sift_agg_pct_cont_of, sift_agg_pct_disc_of};
use crate::plan::host::inlines::{guc_args, host_op, pack, pointer_op, read_fields, unary_ast};
#[cfg(feature = "host-pg")]
pub mod star_lazy;
#[cfg(feature = "host-pg")]
pub mod star_leaves;

use core::ffi::{CStr, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{op_e, p2u, tfn, u2p};
use crate::plan::host::client as ap_host;
use crate::plan::host::client::{
    SiftApArgs, ap_q, arr_rw, ast_op, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_op,
    list_ptr, list_q, mem_op, node_tags, read,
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
            Ok(p2u(op_e(407, 6, ap)?.p[0]))
        }
        2 => {
            pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a2, a3]);
            Ok(p2u(op_e(407, 0, ap)?.p[0]))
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
                let ex = op_e(407, 6, ap)?;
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
                let ok = tfn(0, sift_approx_vec_ok as *mut c_void, &[a0])?;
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
                    tfn(31, agg_mode_free as *mut c_void, &[md])?;
                }
                fd_set_batch(u2p(a0), [(FD_AGGGENAGG_SORT, 0), (FD_AGGGENAGG_MODE, 0)]);
                Ok(0)
            }
            6 => {
                fd_set(u2p(a0), FD_AGGGENAGG_SORT, a1);
                let md = tfn(138, agg_mode_new as *mut c_void, &[a0, a2, a3])?;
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
            let ex = op_e(407, 6, ap)?;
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
                && tfn(
                    1,
                    sift_agg_pct_cont_of as *mut c_void,
                    &[rf, p2u((&mut pd as *mut bool).cast())],
                )? != 0;
            let pdisc = !pc
                && varies
                && tfn(
                    1,
                    sift_agg_pct_disc_of as *mut c_void,
                    &[rf, p2u((&mut pd as *mut bool).cast())],
                )? != 0;
            let cut = if pc || pdisc || dist != 0 {
                0
            } else {
                let mut ca = SiftApArgs::default();
                ca.p[0] = u2p(rf);
                ca.i[0] = 2;
                op_e(407, 6, ca)?.u[0]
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
            host_op!(ap, 200, u = [29], p = [u2p(a0), u2p(a1)])?;
            let tle = ap.p[0];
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
            Ok(op_e(407, 1, ap)?.u[0])
        }
        9 => {
            pack!(
                ap,
                p = [a0, a1, a2].map(u2p),
                u[1] = [if i1 == 1 { a2 } else { a4 }],
                i = [i1]
            );
            let r = op_e(407, 2, ap)?;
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
            let r = op_e(407, 3, ap)?;
            io.out[1] = p2u(r.p[0]);
            Ok(r.u[0])
        }
        11 => {
            pack!(ap, p = [u2p(a0)], u[1] = [a1, a2, a3], i = [i1]);
            let r = op_e(407, 5, ap)?;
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
            let r = op_e(407, 4, ap)?;
            io.out[1] = r.u[1];
            Ok(r.u[0])
        }
        13 => {
            tfn(
                162,
                sift_approx_fold_vec_row as *mut c_void,
                &[a0, a1, a2, a3],
            )?;
            Ok(0)
        }
        14 => tfn(1, agg_osa_takes as *mut c_void, &[a0, a1]),
        15 => tfn(163, agg_mode_take as *mut c_void, &[a0, a1, a2]),
        16 => {
            host_op!(ap, 106, u = [16, a0], i = [1])?;
            Ok(ap.u[0])
        }
        17 => tfn(164, agg_osa_put as *mut c_void, &[a1, a2, a3, a4]),
        18 => tfn(29, agg_osa_take as *mut c_void, &[a0, a1, a2, a3]),
        19 => {
            tfn(31, agg_osa_release as *mut c_void, &[a0])?;
            pack!(ap, p = [u2p(fd_get(u2p(a0), FD_AGGGENAGG_CX))], i = [5]);
            op_e(408, 1, ap).map(|_| 0)
        }
        20 => {
            tfn(32, agg_osa_hold as *mut c_void, &[a0, a1])?;
            fd_set(u2p(a1), FD_AGGGENAGG_NSID, 0);
            Ok(0)
        }
        21 => tfn(165, agg_mode_finish as *mut c_void, &[a0, a1, a2, a3]).map(|_| 0),
        _ => {
            host_op!(ap, 102, u = [4, a0])?;
            Ok(ap.u[0])
        }
    }
}

pub fn exec_leaf(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let [i0, i1, _, _] = io.i;
    let mut ap = SiftApArgs::default();
    match op {
        1 => match i0 {
            0 => Ok(p2u(mem_op(
                if a0 != 0 { 7 } else { 0 },
                u2p(a0),
                ptr::null_mut(),
                ptr::null_mut(),
                a1,
                0,
                0,
            )?)),
            1 => Ok(p2u(mem_op(
                8,
                u2p(a0),
                ptr::null_mut(),
                ptr::null_mut(),
                a1,
                0,
                0,
            )?)),
            2 => {
                let _ = mem_op(11, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                Ok(0)
            }
            3 => {
                let _ = mem_op(10, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                if a1 != 0 {
                    let _ = mem_op(3, u2p(a1), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                }
                Ok(0)
            }
            4 => Ok(p2u(mem_op(13, u2p(a0), u2p(a1), ptr::null_mut(), 0, 0, 0)?)),
            5 => {
                let _ = unary_ast(33, ptr::null_mut(), 0)?;
                Ok(0)
            }
            6 => Ok(p2u(mem_op(20, u2p(a0), u2p(a1), ptr::null_mut(), 0, 0, 0)?)),
            7 => Ok(p2u(mem_op(
                6,
                u2p(a0),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                0,
            )?)),
            8 => {
                host_op!(ap, 3, u = [19, a1], p = [u2p(a0)])?;
                Ok(ap.u[0])
            }
            9 => {
                let _ = mem_op(3, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                Ok(0)
            }
            11 => {
                let g0 = guc_args(0);
                Ok(p2u(g0.p[0]))
            }
            _ => Ok(p2u(mem_op(
                9,
                u2p(a0),
                ptr::null_mut(),
                ptr::null_mut(),
                a1,
                a2,
                a3 as i64,
            )?)),
        },
        2 => match i0 {
            0 => {
                host_op!(ap, 404, u = [23], i = [a0 as i64])?;
                Ok(p2u(ap.p[0]))
            }
            1 => {
                pack!(ap, p = [u2p(a0), u2p(a2)], u[1] = [a1, a3], i = [9, i1]);
                op_e(408, 1, ap).map(|_| 0)
            }
            2 => {
                pack!(ap, p = [u2p(a0)], u[1] = [a1, a2], i = [0]);
                op_e(408, 1, ap).map(|_| 0)
            }
            3 => pointer_op(404, 25, &[a0]).map(|_| 0),
            4 => {
                host_op!(ap, 404, u = [19], p = [u2p(a0)], i = [a1 as i64])?;
                Ok(p2u(ap.p[0]))
            }
            5 => pointer_op(404, 20, &[a0]).map(|_| 0),
            6 => pointer_op(404, 10, &[a0]).map(|_| 0),
            7 => pointer_op(404, 11, &[a0]),
            8 => {
                host_op!(ap, 404, u = [15], p = [u2p(a0)], i = [a1 as i64])?;
                io.out[1] = ap.u[1];
                Ok(ap.u[0])
            }
            9 => {
                host_op!(ap, 404, u = [14], p = [u2p(a0)])?;
                arr_rw(ap.p[0], 8, a1, true, a2);
                arr_rw(ap.p[1], 1, a1, true, u64::from(a3 != 0));
                Ok(0)
            }
            10 => {
                host_op!(ap, 404, u = [14], p = [u2p(a0)])?;
                let n = ap.u[1] as usize;
                // SAFETY: `ap.p[1]` is `tts_isnull[natts]`.
                unsafe { ptr::write_bytes(ap.p[1].cast::<u8>(), 1, n) };
                Ok(0)
            }
            11 => pointer_op(404, 12, &[a0, a1]),
            12 | 13 => {
                pack!(ap, p = [u2p(a0)], i = [i0 - 11]);
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            14 => {
                pack!(ap, p = [a0, a1, a2, a3, a4].map(u2p), i = [3]);
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            16 => {
                host_op!(ap, 404, u = [14], p = [u2p(a0)])?;
                Ok(ap.u[0])
            }
            _ => pointer_op(404, 13, &[a0]),
        },
        3 => match i0 {
            0 => {
                if a0 != 0 {
                    host_op!(
                        ap,
                        404,
                        u = [28],
                        p = [u2p(fd_get(u2p(a0), FD_PLANSTATE_STATE))]
                    )?;
                    Ok(p2u(ap.p[0]))
                } else {
                    ap.i[0] = 4;
                    Ok(p2u(op_e(408, 1, ap)?.p[0]))
                }
            }
            1 => pointer_op(404, 29, &[a0]).map(|_| 0),
            2 | 3 => {
                pack!(ap, p = [u2p(a0)], i = [i0 + 3]);
                op_e(408, 1, ap).map(|_| 0)
            }
            4 => pointer_op(404, 4, &[a0, a1]),
            5 => pointer_op(404, 5, &[a0, a1]),
            6 => {
                pack!(ap, p = [u2p(a0), u2p(a1)], i = [7]);
                let r = op_e(408, 1, ap)?;
                io.out[1] = r.u[1];
                Ok(r.u[0])
            }
            7 => {
                host_op!(ap, 404, u = [7], p = [u2p(a0), u2p(a1)])?;
                Ok(ap.u[0])
            }
            8 => {
                host_op!(
                    ap,
                    106,
                    u = [1, a0],
                    i = [i64::from(a1 != 0), (a2 as u16 as i16) as i64]
                )?;
                Ok(ap.u[0])
            }
            9 => {
                host_op!(
                    ap,
                    106,
                    u = [16, a0, u64::from(a1 != 0)],
                    i = [0, (a2 as u16 as i16) as i64]
                )?;
                Ok(ap.u[0])
            }
            11 => {
                if a2 == 1 {
                    fd_set(u2p(a0), FD_EXPRCONTEXT_ECXT_SCANTUPLE, a1);
                } else if a2 == 2 {
                    fd_set(u2p(a0), FD_EXPRCONTEXT_ECXT_OUTERTUPLE, a1);
                }
                let cx = fd_get(u2p(a0), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
                host_op!(ap, 3, u = [19, 0], p = [u2p(cx)])?;
                io.out[1] = ap.u[0];
                Ok(cx)
            }
            12 => {
                host_op!(ap, 106, u = [6, a0])?;
                io.out[1] = ap.u[0];
                Ok(p2u(ap.p[0]))
            }
            13 => pointer_op(404, 3, &[a0]),
            _ => pointer_op(404, 2, &[a0]).map(|_| 0),
        },
        4 => {
            pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a1, a2], i = [i0]);
            let r = op_e(408, 0, ap)?;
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
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            1 => {
                pack!(ap, p = [u2p(a0)], u[1] = [a1, a2, a3], i = [10]);
                Ok(op_e(408, 1, ap)?.u[0])
            }
            2 => {
                let mut nl = false;
                let d = tfn(
                    184,
                    sift_agg_vec_datum as *mut c_void,
                    &[
                        a0,
                        a1,
                        a2,
                        a3 as i32 as i64 as u64,
                        p2u((&mut nl as *mut bool).cast()),
                    ],
                )?;
                io.out[1] = u64::from(nl);
                Ok(d)
            }
            3 => tfn(
                185,
                sift_agg_native_datum as *mut c_void,
                &[a0, a1, a2, a3 as i32 as i64 as u64],
            ),
            4 => {
                pack!(
                    ap,
                    p = [u2p(a1)],
                    p[2] = [u2p(a4)],
                    u[1] = [a0, a2, a3],
                    i = [15]
                );
                op_e(408, 1, ap).map(|_| 0)
            }
            5 => {
                pack!(ap, p = [a0, a1, a2, a3, a4].map(u2p), i = [11]);
                Ok(op_e(408, 1, ap)?.u[0])
            }
            6 => {
                let mut v: *const c_void = ptr::null();
                tfn(
                    79,
                    sift_agg_step_open as *mut c_void,
                    &[a0, a1, 1, a2, p2u((&mut v as *mut *const c_void).cast())],
                )?;
                Ok(0)
            }
            7 => tfn(127, sift_agg_numeric_nan as *mut c_void, &[]),
            13 => {
                host_op!(ap, 106, u = [16], i = [4], d = [f64::from_bits(a0)])?;
                Ok(ap.u[0])
            }
            14 => {
                pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a2, a3], i = [14, i1]);
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            _ => {
                let items = u2p(fd_get(u2p(a0), FD_SIFTAGGEXEC_ITEM));
                Ok(arr_rw(items, 8, i1 as u64, false, 0))
            }
        },
        6 => match i0 {
            0 => {
                pack!(ap, p = [a0, a2, a3].map(u2p), u[1] = [a1], i = [17]);
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            1 => tfn(186, sift_bsort_put_raw as *mut c_void, &[a0, a1, a2, a3]).map(|_| 0),
            2 => tfn(31, sift_bsort_finish as *mut c_void, &[a0]).map(|_| 0),
            3 => {
                pack!(ap, p = [u2p(a0)], i = [12]);
                let r = op_e(408, 1, ap)?;
                io.out[1] = p2u(r.p[0]);
                Ok(r.u[0])
            }
            4 => tfn(183, sift_bsort_skip as *mut c_void, &[a0, i1 as u64]).map(|_| 0),
            5 => {
                pack!(ap, p = [a0, a1, a2, a3, a4, a5].map(u2p), i = [16, i1]);
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            6 => tfn(32, sift_bsort_put_slot as *mut c_void, &[a0, a1]).map(|_| 0),
            7 => tfn(188, sift_bsort_get_slot as *mut c_void, &[a0, 1, a1]),
            8 => tfn(31, sift_bsort_end as *mut c_void, &[a0]).map(|_| 0),
            9 => {
                pack!(
                    ap,
                    p = [u2p(a0), u2p(a1)],
                    u[1] = [a2, a3],
                    i = [13, a4 as i64]
                );
                op_e(408, 1, ap).map(|_| 0)
            }
            10 => Ok(p2u(mem_op(14, u2p(a0), u2p(a1), u2p(a2), 0, 0, 0)?)),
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
    let r = op_e(408, 2, args)?;
    io.out[1..].copy_from_slice(&[p2u(r.p[0]), p2u(r.p[1]), p2u(r.p[2])]);
    Ok(r.u[0])
}
