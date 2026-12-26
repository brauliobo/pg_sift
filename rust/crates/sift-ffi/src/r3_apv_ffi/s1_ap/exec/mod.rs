//! `s1_exec` leaf ops (`1..=7, 20, 22, 23`) over `ap_host`.

use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{op_e, p2u, tfn, u2p};
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    self, SiftApArgs, ap_op, ap_q, arr_rw, ast_op, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch,
    list_op, list_q, mem_op, node_tags,
};
use crate::r3_apv_ffi::s1_host::S1Io;

use crate::agg_core::exec::cube_approx::sift_approx_fold_vec_row;
use crate::agg_core::plan::bsort::sift_bsort_end;
use crate::agg_core::plan::bsort_cursor::sift_bsort_finish;
use crate::agg_core::plan::bsort_cursor::sift_bsort_get_slot;
use crate::agg_core::plan::bsort_cursor::sift_bsort_put_raw;
use crate::agg_core::plan::bsort_cursor::sift_bsort_put_slot;
use crate::agg_core::plan::bsort_cursor::sift_bsort_skip;
use crate::agg_core::plan::join_shared_dim::sift_agg_shared_dim_abort;
use crate::agg_core::plan::join_shared_dim::sift_agg_shared_dim_cx;
use crate::agg_core::plan::join_shared_dim::sift_agg_shared_dim_open;
use crate::agg_core::plan::join_shared_dim::sift_agg_shared_dim_publish;
use crate::agg_core::plan::pb::exports::sift_agg_step_open;
use crate::agg_core::plan::pb::exports::sift_star_lazy_match_const_col;
use crate::agg_core::plan::pb::exports::sift_star_lazy_match_index_keys_at;
use crate::agg_core::plan::pb::exports::sift_star_lazy_resolve_ios_var;
use crate::agg_core::plan::pb::exports::sift_star_lazy_rewrite_ios_expr;
use crate::agg_core::plan::pb::exports::sift_star_lazy_set_index;
use crate::agg_core::plan::pg_scope::sift_star_read_of;
use crate::agg_core::plan::pg_scope::sift_star_shape_of;
use crate::agg_core::plan::pg_scope::sift_star_take_row;
use crate::agg_core::plan::pg_shells::sift_star_dim_finish;
use crate::agg_core::plan::pg_shells::sift_star_dim_free;
use crate::agg_core::plan::pg_shells::sift_star_intersect_empty;
use crate::agg_core::plan::pg_shells::sift_star_intersect_pushes;
use crate::agg_core::plan::pg_shells_spill::sift_star_radix_fit;
use crate::agg_core::plan::pg_shells_spill::sift_star_radix_free;
use crate::agg_core::plan::pg_shells_spill::sift_star_radix_load;
use crate::agg_core::plan::pg_shells_spill::sift_star_radix_new;
use crate::agg_core::plan::pg_shells_spill::sift_star_radix_put;
use crate::agg_core::plan::pg_shells_spill::sift_star_radix_spill_dim;
use crate::agg_core::plan::pg_shells_spill::sift_star_radix_stream_nulls;
use crate::agg_core::plan::star_exec::sift_star_dim_add;
use crate::agg_core::plan::star_exec::sift_star_dim_add_key;
use crate::agg_core_b_ffi::pipe_exec::sift_agg_pipe_finish;
use crate::agg_core_b_ffi::shells_ext::agg_osa_takes;
use crate::agg_core_b_ffi::sql_exec::sift_approx_vec_ok;
use crate::ile::keys_src::sift_agg_source_enter;
use crate::ile::util::sift_agg_rel_open;
use crate::r3_ajsp_ffi::join_lookup_found::sift_agg_found_flat_map;
use crate::r3_ajsp_ffi::join_lookup_found::sift_agg_found_open;
use crate::r3_ajsp_ffi::join_lookup_found::sift_agg_found_serves;
use crate::r3_apv_ffi::core_a::datum::sift_agg_native_datum;
use crate::r3_apv_ffi::core_a::datum::sift_agg_numeric_nan;
use crate::r3_apv_ffi::core_a::datum::sift_agg_vec_datum;
use crate::r3_apv_ffi::core_a::dim_cache::sift_dimcache_stamped;
use crate::r3_apv_ffi::core_a::dim_keyed_open::sift_dimcache_keyed_close;
use crate::r3_apv_ffi::core_a::dim_keyed_open::sift_dimcache_keyed_next;
use crate::r3_apv_ffi::core_a::dim_keyed_open::sift_dimcache_keyed_open;
use crate::r3_apv_ffi::core_a::dim_plan::sift_dimcache_find;
use crate::r3_apv_ffi::core_a::dim_plan::sift_dimcache_keep;
use crate::r3_apv_ffi::core_a::dim_plan::sift_dimcache_read_cx;
use crate::r3_apv_ffi::core_a::dim_plan::sift_dimcache_try;
use crate::r3_apv_ffi::core_a::fuse_safety::agg_lookup_skip_unsafe;
use crate::r3_apv_ffi::core_a::fuse_safety::sift_agg_subplan_is_quiet;
use crate::r3_apv_ffi::core_a::osa::agg_mode_finish;
use crate::r3_apv_ffi::core_a::osa::agg_mode_free;
use crate::r3_apv_ffi::core_a::osa::agg_mode_new;
use crate::r3_apv_ffi::core_a::osa::agg_mode_take;
use crate::r3_apv_ffi::core_a::osa::agg_osa_hold;
use crate::r3_apv_ffi::core_a::osa::agg_osa_put;
use crate::r3_apv_ffi::core_a::osa::agg_osa_release;
use crate::r3_apv_ffi::core_a::osa::agg_osa_take;
use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_add_value;
use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_bind;
use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_init_rel;
use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_init_table;
use crate::sys::crt::host::runtime_ext::sift_mem_init;
use crate::sys::crt::host::store_host::sift_store_ops_for_oid;
use crate::sys::crt::memtrack::sift_mem_release_os;
use crate::sys::crt::memtrack::sift_mem_trim_os;
use crate::sys::crt::memtrack::sift_mem_used;

use crate::agg_plan_ffi::ap_pg_externs::sift_ap_s1_cb;

unsafe extern "C" {
    fn sift_agg_pct_cont_of(ref_: *const c_void, desc: *mut bool) -> bool;
    fn sift_agg_pct_disc_of(ref_: *const c_void, desc: *mut bool) -> bool;
}

mod star_lazy;
mod star_leaves;
use star_lazy::star_lazy_leaf;
use star_leaves::{star_leaves_leaf, star_run_leaf};

fn gen_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let sub = io.i[0];
    let i1 = io.i[1];
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let mut ap = SiftApArgs::default();
    match sub {
        1 => {
            ap.p[0] = u2p(a0);
            ap.i[0] = 1;
            Ok(p2u(op_e(407, 6, ap)?.p[0]))
        }
        2 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.u[1] = a2;
            ap.u[2] = a3;
            Ok(p2u(op_e(407, 0, ap)?.p[0]))
        }
        4 => match i1 {
            0 => {
                let [rbv, rl, inl, tt, st, hc, srt] = fd_batch(
                    u2p(a0),
                    [
                        FD_AGGGENAGG_RBYVAL,
                        FD_AGGGENAGG_RLEN,
                        FD_AGGGENAGG_INITNULL,
                        FD_AGGGENAGG_TRANSTYPE,
                        FD_AGGGENAGG_STRICT,
                        FD_AGGGENAGG_HAS_COMBINE,
                        FD_AGGGENAGG_SORT,
                    ],
                );
                ap.p[0] = u2p(a0);
                let ex = op_e(407, 6, ap)?;
                io.out[1] = rbv | ((rl as u16 as u64) << 16) | (inl << 32);
                io.out[2] = tt;
                io.out[3] = st | (ex.u[0] << 1) | (hc << 2) | (ex.u[1] << 3);
                Ok(srt)
            }
            1 => {
                let [md, ns, iv, dr] = fd_batch(
                    u2p(a0),
                    [
                        FD_AGGGENAGG_MODE,
                        FD_AGGGENAGG_NSID,
                        FD_AGGGENAGG_INITVAL,
                        FD_AGGGENAGG_DIR,
                    ],
                );
                io.out[1] = md;
                io.out[2] = ns;
                io.out[3] = iv;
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
            let [rf, ord, dist, rbv] = fd_batch(
                u2p(a0),
                [
                    FD_AGGGENAGG_REF,
                    FD_AGGGENAGG_ORDERED,
                    FD_AGGGENAGG_DISTINCT,
                    FD_AGGGENAGG_RBYVAL,
                ],
            );
            ap.p[0] = u2p(a0);
            let ex = op_e(407, 6, ap)?;
            let varies = ex.u[2] != 0;
            let ty0 = ex.u[3];
            let [fnoid, da, dd, ao] = fd_batch(
                u2p(rf),
                [
                    FD_AGGREF_AGGFNOID,
                    FD_AGGREF_AGGDIRECTARGS,
                    FD_AGGREF_AGGDISTINCT,
                    FD_AGGREF_AGGORDER,
                ],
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
                let c0 = u2p(list_q(1, u2p(da), 0, ptr::null_mut(), 0));
                fd_get(c0, FD_CONST_CONSTVALUE)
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
            let [so, eo, nf] = fd_batch(
                u2p(a0),
                [
                    FD_SORTGROUPCLAUSE_SORTOP,
                    FD_SORTGROUPCLAUSE_EQOP,
                    FD_SORTGROUPCLAUSE_NULLS_FIRST,
                ],
            );
            ap.u[0] = 29;
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap_op(200, &mut ap)?;
            let tle = ap.p[0];
            io.out[1] = so | (eo << 32);
            io.out[2] = fd_get(tle, FD_TARGETENTRY_EXPR);
            io.out[3] = nf;
            Ok(p2u(tle))
        }
        8 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.u[1] = if i1 == 3 { a3 } else { a2 };
            ap.u[2] = if i1 == 3 { a4 } else { a3 };
            ap.u[3] = a4;
            ap.i[0] = i1;
            ap.i[1] = a5 as i64;
            Ok(op_e(407, 1, ap)?.u[0])
        }
        9 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.u[1] = if i1 == 1 { a2 } else { a4 };
            ap.i[0] = i1;
            let r = op_e(407, 2, ap)?;
            io.out[1] = r.u[1];
            io.out[2] = r.u[2];
            Ok(r.u[0])
        }
        10 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(if i1 == 0 { a3 } else { a2 });
            ap.u[1] = a2;
            ap.i[0] = i1;
            let r = op_e(407, 3, ap)?;
            io.out[1] = p2u(r.p[0]);
            Ok(r.u[0])
        }
        11 => {
            ap.p[0] = u2p(a0);
            ap.u[1] = a1;
            ap.u[2] = a2;
            ap.u[3] = a3;
            ap.i[0] = i1;
            let r = op_e(407, 5, ap)?;
            if i1 < 0 {
                Ok(r.u[0])
            } else if i1 == 0 {
                io.out[1] = p2u(r.p[0]);
                io.out[2] = r.u[1];
                io.out[3] = r.u[2];
                Ok(r.u[0])
            } else if r.u[0] != 0 {
                io.out[1] = r.u[1];
                Ok(p2u(r.p[0]))
            } else {
                Ok(0)
            }
        }
        12 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.u[1] = a2;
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
            ap.u[0] = 16;
            ap.u[1] = a0;
            ap.i[0] = 1;
            ap_op(106, &mut ap)?;
            Ok(ap.u[0])
        }
        17 => tfn(164, agg_osa_put as *mut c_void, &[a1, a2, a3, a4]),
        18 => tfn(29, agg_osa_take as *mut c_void, &[a0, a1, a2, a3]),
        19 => {
            tfn(31, agg_osa_release as *mut c_void, &[a0])?;
            ap.p[0] = u2p(fd_get(u2p(a0), FD_AGGGENAGG_CX));
            ap.i[0] = 5;
            let _ = op_e(408, 1, ap)?;
            Ok(0)
        }
        20 => {
            tfn(32, agg_osa_hold as *mut c_void, &[a0, a1])?;
            fd_set(u2p(a1), FD_AGGGENAGG_NSID, 0);
            Ok(0)
        }
        21 => {
            tfn(165, agg_mode_finish as *mut c_void, &[a0, a1, a2, a3])?;
            Ok(0)
        }
        _ => {
            ap.u[0] = 4;
            ap.u[1] = a0;
            ap_op(102, &mut ap)?;
            Ok(ap.u[0])
        }
    }
}

pub(super) fn exec_leaf(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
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
                let _ = ast_op(
                    33,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                )?;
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
                ap.u[0] = 19;
                ap.p[0] = u2p(a0);
                ap.u[1] = a1;
                ap_op(3, &mut ap)?;
                Ok(ap.u[0])
            }
            9 => {
                let _ = mem_op(3, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                Ok(0)
            }
            11 => {
                let mut g0 = SiftApArgs::default();
                ap_q(10, &mut g0);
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
                ap.u[0] = 23;
                ap.i[0] = a0 as i64;
                ap_op(404, &mut ap)?;
                Ok(p2u(ap.p[0]))
            }
            1 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.u[1] = a1;
                ap.u[2] = a3;
                ap.i[0] = 9;
                ap.i[1] = i1;
                let _ = op_e(408, 1, ap)?;
                Ok(0)
            }
            2 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = a1;
                ap.u[2] = a2;
                ap.i[0] = 0;
                let _ = op_e(408, 1, ap)?;
                Ok(0)
            }
            3 => {
                ap.u[0] = 25;
                ap.p[0] = u2p(a0);
                ap_op(404, &mut ap)?;
                Ok(0)
            }
            4 => {
                ap.u[0] = 19;
                ap.p[0] = u2p(a0);
                ap.i[0] = a1 as i64;
                ap_op(404, &mut ap)?;
                Ok(p2u(ap.p[0]))
            }
            5 => {
                ap.u[0] = 20;
                ap.p[0] = u2p(a0);
                ap_op(404, &mut ap)?;
                Ok(0)
            }
            6 => {
                ap.u[0] = 10;
                ap.p[0] = u2p(a0);
                ap_op(404, &mut ap)?;
                Ok(0)
            }
            7 => {
                ap.u[0] = 11;
                ap.p[0] = u2p(a0);
                ap_op(404, &mut ap)?;
                Ok(p2u(ap.p[0]))
            }
            8 => {
                ap.u[0] = 15;
                ap.p[0] = u2p(a0);
                ap.i[0] = a1 as i64;
                ap_op(404, &mut ap)?;
                io.out[1] = ap.u[1];
                Ok(ap.u[0])
            }
            9 => {
                ap.u[0] = 14;
                ap.p[0] = u2p(a0);
                ap_op(404, &mut ap)?;
                arr_rw(ap.p[0], 8, a1, true, a2);
                arr_rw(ap.p[1], 1, a1, true, u64::from(a3 != 0));
                Ok(0)
            }
            10 => {
                ap.u[0] = 14;
                ap.p[0] = u2p(a0);
                ap_op(404, &mut ap)?;
                let n = ap.u[1] as usize;
                // SAFETY: `ap.p[1]` is `tts_isnull[natts]`.
                unsafe { ptr::write_bytes(ap.p[1].cast::<u8>(), 1, n) };
                Ok(0)
            }
            11 => {
                ap.u[0] = 12;
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap_op(404, &mut ap)?;
                Ok(p2u(ap.p[0]))
            }
            12 => {
                ap.p[0] = u2p(a0);
                ap.i[0] = 1;
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            13 => {
                ap.p[0] = u2p(a0);
                ap.i[0] = 2;
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            14 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.p[2] = u2p(a2);
                ap.p[3] = u2p(a3);
                ap.p[4] = u2p(a4);
                ap.i[0] = 3;
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            16 => {
                ap.u[0] = 14;
                ap.p[0] = u2p(a0);
                ap_op(404, &mut ap)?;
                Ok(ap.u[0])
            }
            _ => {
                ap.u[0] = 13;
                ap.p[0] = u2p(a0);
                ap_op(404, &mut ap)?;
                Ok(p2u(ap.p[0]))
            }
        },
        3 => match i0 {
            0 => {
                if a0 != 0 {
                    ap.u[0] = 28;
                    ap.p[0] = u2p(fd_get(u2p(a0), FD_PLANSTATE_STATE));
                    ap_op(404, &mut ap)?;
                    Ok(p2u(ap.p[0]))
                } else {
                    ap.i[0] = 4;
                    Ok(p2u(op_e(408, 1, ap)?.p[0]))
                }
            }
            1 => {
                ap.u[0] = 29;
                ap.p[0] = u2p(a0);
                ap_op(404, &mut ap)?;
                Ok(0)
            }
            2 => {
                ap.p[0] = u2p(a0);
                ap.i[0] = 5;
                let _ = op_e(408, 1, ap)?;
                Ok(0)
            }
            3 => {
                ap.p[0] = u2p(a0);
                ap.i[0] = 6;
                let _ = op_e(408, 1, ap)?;
                Ok(0)
            }
            4 => {
                ap.u[0] = 4;
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap_op(404, &mut ap)?;
                Ok(p2u(ap.p[0]))
            }
            5 => {
                ap.u[0] = 5;
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap_op(404, &mut ap)?;
                Ok(p2u(ap.p[0]))
            }
            6 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.i[0] = 7;
                let r = op_e(408, 1, ap)?;
                io.out[1] = r.u[1];
                Ok(r.u[0])
            }
            7 => {
                ap.u[0] = 7;
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap_op(404, &mut ap)?;
                Ok(ap.u[0])
            }
            8 => {
                ap.u[0] = 1;
                ap.u[1] = a0;
                ap.i[0] = i64::from(a1 != 0);
                ap.i[1] = (a2 as u16 as i16) as i64;
                ap_op(106, &mut ap)?;
                Ok(ap.u[0])
            }
            9 => {
                ap.u[0] = 16;
                ap.u[1] = a0;
                ap.u[2] = u64::from(a1 != 0);
                ap.i[0] = 0;
                ap.i[1] = (a2 as u16 as i16) as i64;
                ap_op(106, &mut ap)?;
                Ok(ap.u[0])
            }
            11 => {
                if a2 == 1 {
                    fd_set(u2p(a0), FD_EXPRCONTEXT_ECXT_SCANTUPLE, a1);
                } else if a2 == 2 {
                    fd_set(u2p(a0), FD_EXPRCONTEXT_ECXT_OUTERTUPLE, a1);
                }
                let cx = fd_get(u2p(a0), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
                ap.u[0] = 19;
                ap.p[0] = u2p(cx);
                ap.u[1] = 0;
                ap_op(3, &mut ap)?;
                io.out[1] = ap.u[0];
                Ok(cx)
            }
            12 => {
                ap.u[0] = 6;
                ap.u[1] = a0;
                ap_op(106, &mut ap)?;
                io.out[1] = ap.u[0];
                Ok(p2u(ap.p[0]))
            }
            13 => {
                ap.u[0] = 3;
                ap.p[0] = u2p(a0);
                ap_op(404, &mut ap)?;
                Ok(p2u(ap.p[0]))
            }
            _ => {
                ap.u[0] = 2;
                ap.p[0] = u2p(a0);
                ap_op(404, &mut ap)?;
                Ok(0)
            }
        },
        4 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.u[1] = a1;
            ap.u[2] = a2;
            ap.i[0] = i0;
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
                ap.p[0] = u2p(a0);
                ap.u[1] = a1;
                ap.i[0] = 8;
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            1 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = a1;
                ap.u[2] = a2;
                ap.u[3] = a3;
                ap.i[0] = 10;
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
                ap.p[0] = u2p(a1);
                ap.p[2] = u2p(a4);
                ap.u[1] = a0;
                ap.u[2] = a2;
                ap.u[3] = a3;
                ap.i[0] = 15;
                let _ = op_e(408, 1, ap)?;
                Ok(0)
            }
            5 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.p[2] = u2p(a2);
                ap.p[3] = u2p(a3);
                ap.p[4] = u2p(a4);
                ap.i[0] = 11;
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
                ap.u[0] = 16;
                ap.i[0] = 4;
                ap.d[0] = f64::from_bits(a0);
                ap_op(106, &mut ap)?;
                Ok(ap.u[0])
            }
            14 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.u[1] = a2;
                ap.u[2] = a3;
                ap.i[0] = 14;
                ap.i[1] = i1;
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            _ => {
                let items = u2p(fd_get(u2p(a0), FD_SIFTAGGEXEC_ITEM));
                Ok(arr_rw(items, 8, i1 as u64, false, 0))
            }
        },
        6 => match i0 {
            0 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.p[2] = u2p(a3);
                ap.u[1] = a1;
                ap.i[0] = 17;
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            1 => {
                tfn(186, sift_bsort_put_raw as *mut c_void, &[a0, a1, a2, a3])?;
                Ok(0)
            }
            2 => {
                tfn(31, sift_bsort_finish as *mut c_void, &[a0])?;
                Ok(0)
            }
            3 => {
                ap.p[0] = u2p(a0);
                ap.i[0] = 12;
                let r = op_e(408, 1, ap)?;
                io.out[1] = p2u(r.p[0]);
                Ok(r.u[0])
            }
            4 => {
                tfn(187, sift_bsort_skip as *mut c_void, &[a0, i1 as u64])?;
                Ok(0)
            }
            5 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.p[2] = u2p(a2);
                ap.p[3] = u2p(a3);
                ap.p[4] = u2p(a4);
                ap.p[5] = u2p(a5);
                ap.i[0] = 16;
                ap.i[1] = i1;
                Ok(p2u(op_e(408, 1, ap)?.p[0]))
            }
            6 => {
                tfn(32, sift_bsort_put_slot as *mut c_void, &[a0, a1])?;
                Ok(0)
            }
            7 => tfn(188, sift_bsort_get_slot as *mut c_void, &[a0, 1, a1]),
            8 => {
                tfn(31, sift_bsort_end as *mut c_void, &[a0])?;
                Ok(0)
            }
            9 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.u[1] = a2;
                ap.u[2] = a3;
                ap.i[0] = 13;
                ap.i[1] = a4 as i64;
                let _ = op_e(408, 1, ap)?;
                Ok(0)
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
