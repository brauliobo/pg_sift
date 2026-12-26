//! Direct Rust-to-Rust and `c_try`-guarded PG-exported implementations of
//! `sift_ca_op` sub-ops, reducing `src/host_pg/agg_exec_pg_a.c`.

use crate::agg::plan::pb::exports::part3::sift_agg_marker_explain;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;

use super::CoreAArgs;
use crate::agg::plan::order::bsort_cursor::{
    sift_bsort_begin_raw, sift_bsort_finish, sift_bsort_get_slot, sift_bsort_next_raw,
    sift_bsort_put_raw, sift_bsort_put_slot,
};
use crate::agg_core::exec::gen_exports::{
    agg_gen_combine, agg_gen_finish, agg_gen_free, agg_gen_new, agg_gen_unbound,
};
use crate::agg_core_b_ffi::pipe_exec::sift_agg_key_expr_reset;
use crate::agg_core_b_ffi::shells::{
    sift_ht_reserve_batch, sift_ht_upsert_wide_lazy, sift_rec_distinct_count, sift_rec_merge,
    sift_rec_merge_state, sift_tlht_upsert_batch,
};
use crate::agg_core_b_ffi::state_abi::agg_state_tail;
use crate::agg_pwt_ffi::par_node::sift_agg_par_node_summary;
use crate::agg_pwt_ffi::pg_leaves::{c_try, fast, p_u64, u64_p};
use crate::agg_pwt_ffi::pg_sys::{
    AllocSetContextCreateInternal, ExplainPropertyInteger, ExplainPropertyList,
    ExplainPropertyText, ExplainPropertyUInteger, FunctionCall1Coll, FunctionCall2Coll,
    MemoryContextAllocAligned, MemoryContextAllocExtended, cstring_to_text_with_len, datumCopy,
    datumGetSize, estimate_num_groups, float_overflow_error,
};
use crate::bm25::pg_b::pg_syms::{
    ExplainPropertyFloat, tuplestore_begin_heap, tuplestore_end, tuplestore_putvalues,
};
use crate::r3_aex_ffi::c_api::{
    group_agg_datum, group_bulk_next, group_bulk_settle, group_compact_batch, group_compact_next,
    group_dist_init, group_gid_fold_slice, group_key_datums, group_sets_settle, group_tlht_next,
    sift_agg_first_new, sift_agg_first_next, sift_agg_first_offer, sift_agg_rows_finish,
    sift_agg_rows_next, sift_agg_rows_skip, sift_str_batch_upsert, sift_wide_batch_build,
    sift_wide_batch_init, sift_wide_batch_upsert, sift_wide_dict_upsert,
};
use crate::r3_aex_ffi::group_abi::{CAggSet, CSiftAggGroup, CSiftRadixShape};
use crate::{
    agg::exec::vexpr::host::{sift_ht_presize, sift_ht_upsert_batch, sift_rec_flush_ht},
    agg_core::plan::star_run_exports::{
        sift_agg_star_close, sift_agg_star_one_pass, sift_agg_star_open,
    },
    sys::crt::host::runtime_ext::{sift_mem_allocset_create, sift_mem_allocset_exact_create},
};

unsafe extern "C" {
    fn ExplainOpenGroup(
        objtype: *const c_char,
        labelname: *const c_char,
        labeled: bool,
        es: *mut c_void,
    );
    fn ExplainCloseGroup(
        objtype: *const c_char,
        labelname: *const c_char,
        labeled: bool,
        es: *mut c_void,
    );
    fn ExplainPropertyListNested(qlabel: *const c_char, data: *mut c_void, es: *mut c_void);
    pub(crate) fn tuplestore_gettupleslot(
        ts: *mut c_void,
        fwd: bool,
        copy: bool,
        slot: *mut c_void,
    ) -> bool;
    fn tuplestore_clear(ts: *mut c_void);
}

#[inline]
pub(crate) fn try_ca_direct(op: u32, a: &mut CoreAArgs) -> Option<Result<(), SiftError>> {
    match op {
        1 => Some((|| unsafe {
            a.u[0] = if a.b[0] {
                c_try(|| cstring_to_text_with_len(a.p[0].cast(), a.w[0] as c_int))? as usize as u64
            } else {
                let v = sift_abi::ffi::CSiftI128 {
                    lo: a.u[0],
                    hi: a.i[0],
                };
                c_try(|| crate::r3_aex_ffi::host_shims::sift_agg_scaled_numeric(v, a.s[0]))?
            };
            Ok(())
        })()),
        3 if a.w[0] == 0 || a.w[0] == 2 => Some((|| unsafe {
            a.u[0] = if a.w[0] == 0 {
                c_try(|| datumCopy(a.u[0], a.b[0], i32::from(a.s[0] as i16)))?
            } else {
                c_try(|| datumGetSize(a.u[0], a.b[0], i32::from(a.s[0] as i16)))? as u64
            };
            Ok(())
        })()),
        6 => Some((|| unsafe {
            a.p[1] = match a.w[0] {
                0 => c_try(|| sift_mem_allocset_create(a.p[0].cast(), a.p[2].cast()))?.cast(),
                1 => c_try(|| {
                    MemoryContextAllocAligned(a.p[0].cast(), a.u[0] as usize, a.u[1] as usize, 0)
                })?,
                2 => {
                    let fl = 1 | if a.b[0] { 4 } else { 0 };
                    c_try(|| MemoryContextAllocExtended(a.p[0].cast(), a.u[0] as usize, fl))?
                }
                3 => c_try(|| sift_mem_allocset_exact_create(a.p[0].cast(), a.p[2].cast()))?.cast(),
                5 => c_try(|| {
                    AllocSetContextCreateInternal(a.p[0].cast(), a.p[2].cast(), 0, 1024, 8192)
                })?
                .cast(),
                _ => {
                    if !a.p[0].is_null() {
                        c_try(|| {
                            crate::r3_core_ffi::crt::cache_prog::sift_cache_create_context_in(
                                a.p[0],
                                a.p[2].cast(),
                            )
                        })?
                    } else {
                        c_try(|| {
                            crate::r3_core_ffi::crt::cache_prog::sift_cache_create_context(
                                a.p[2].cast(),
                            )
                        })?
                    }
                }
            };
            Ok(())
        })()),
        8 => Some((|| unsafe {
            a.w[2] = if a.w[0] == 0 {
                c_try(|| FunctionCall1Coll(a.p[0], a.w[1], a.u[0]))? as u32
            } else {
                u32::from(c_try(|| FunctionCall2Coll(a.p[0], a.w[1], a.u[0], a.u[1]))? != 0)
            };
            Ok(())
        })()),
        14 => Some((|| unsafe {
            a.b[0] = match a.s[0] {
                0 => c_try(|| {
                    crate::ile_ffi::call_raises_ops::agg_unplanned_const_call(a.w[1], a.p[0])
                })?,
                1 => c_try(|| crate::ile_ffi::call_raises_ops::agg_type_user_range(a.w[1]))?,
                _ => c_try(|| crate::ile_ffi::call_raises_ops::agg_type_user_compared(a.w[1]))?,
            };
            Ok(())
        })()),
        20 if a.w[0] <= 4 => Some((|| unsafe {
            let es = a.p[0];
            match a.w[0] {
                0 => {
                    if a.b[1] {
                        c_try(|| ExplainCloseGroup(a.p[1].cast(), a.p[1].cast(), a.b[0], es))?;
                    } else {
                        c_try(|| ExplainOpenGroup(a.p[1].cast(), a.p[1].cast(), a.b[0], es))?;
                    }
                }
                1 => c_try(|| ExplainPropertyText(a.p[1].cast(), a.p[2].cast(), es))?,
                2 => {
                    if a.b[0] {
                        c_try(|| {
                            ExplainPropertyUInteger(a.p[1].cast(), a.p[2].cast(), a.u[0], es)
                        })?;
                    } else {
                        c_try(|| ExplainPropertyInteger(a.p[1].cast(), a.p[2].cast(), a.i[0], es))?;
                    }
                }
                3 => {
                    c_try(|| {
                        ExplainPropertyFloat(a.p[1].cast(), a.p[2].cast(), a.f[0], a.s[0], es);
                    })?;
                }
                _ => {
                    if a.b[0] {
                        c_try(|| ExplainPropertyListNested(a.p[1].cast(), a.p[2], es))?;
                    } else {
                        c_try(|| ExplainPropertyList(a.p[1].cast(), a.p[2], es))?;
                    }
                }
            }
            Ok(())
        })()),
        21 if a.w[0] == 4 => Some(unsafe {
            c_try(|| {
                sift_agg_marker_explain(a.p[0], a.w[1], a.p[2]);
                crate::agg::plan::scope::route_plan::sift_agg_scope_route_explain(
                    a.p[1].cast(),
                    a.w[1],
                    a.p[2],
                );
            })
        }),
        31 if a.w[0] == 0 || a.w[0] == 1 || (a.w[0] == 4 && a.s[0] >= 1 && a.s[0] <= 3) => {
            Some((|| unsafe {
                if a.w[0] == 0 {
                    let old = crate::agg_pwt_ffi::pg_leaves::mcxt_switch(a.p[1].cast());
                    let res = (|| -> Result<(), SiftError> {
                        let rcx = c_try(|| {
                            AllocSetContextCreateInternal(
                                a.p[1].cast(),
                                c"sift agg tuple".as_ptr(),
                                0,
                                1024,
                                8192,
                            )
                        })?;
                        let wm = crate::agg_pwt_ffi::pg_sys::work_mem.max(4096);
                        let ts = c_try(|| tuplestore_begin_heap(false, false, wm))?;
                        let fifo =
                            a.p[0].cast::<crate::agg_core_b_ffi::stream_exec::CSiftAggFifo>();
                        (*fifo).row_cx = rcx.cast();
                        (*fifo).store = ts;
                        Ok(())
                    })();
                    crate::agg_pwt_ffi::pg_leaves::mcxt_switch(old);
                    res?;
                } else if a.w[0] == 1 {
                    match a.s[0] {
                        0 => {
                            c_try(|| {
                                tuplestore_putvalues(a.p[0], a.p[1], a.p[2].cast(), a.p[3].cast());
                            })?;
                            a.b[0] = true;
                        }
                        1 => {
                            a.b[0] =
                                c_try(|| tuplestore_gettupleslot(a.p[0], true, false, a.p[1]))?;
                        }
                        2 => c_try(|| tuplestore_clear(a.p[0]))?,
                        3 => c_try(|| tuplestore_end(a.p[0]))?,
                        _ => a.p[1] = u64_p(fast(2, p_u64(a.p[0]), 0, 0)),
                    }
                } else {
                    match a.s[0] {
                        1 => {
                            a.b[0] = c_try(|| {
                                crate::agg::plan::s1::exports::sift_agg_pgexpr_exec(a.p[0])
                            })?;
                        }
                        2 => c_try(|| {
                            crate::agg::plan::s1::exports::sift_agg_pgexpr_reset_cache(a.p[0]);
                        })?,
                        _ => c_try(|| sift_agg_key_expr_reset(a.p[0]))?,
                    }
                }
                Ok(())
            })())
        }
        32 if a.w[0] == 4 || (a.w[0] == 9 && a.s[0] >= 1 && a.s[0] <= 6) || a.w[0] == 10 => {
            Some((|| unsafe {
                if a.w[0] == 4 {
                    a.f[0] = c_try(|| {
                        estimate_num_groups(
                            a.p[0],
                            a.p[1],
                            a.f[0],
                            ptr::null_mut(),
                            ptr::null_mut(),
                        )
                    })?;
                } else if a.w[0] == 9 {
                    a.b[0] = match a.s[0] {
                        1 => c_try(|| sift_bsort_get_slot(a.p[0].cast(), true, a.p[1]))?,
                        2 => c_try(|| {
                            sift_bsort_next_raw(
                                a.p[0].cast(),
                                (&raw mut a.p[1]).cast(),
                                &raw mut a.w[1],
                            )
                        })?,
                        3 => {
                            c_try(|| sift_bsort_put_slot(a.p[0].cast(), a.p[1]))?;
                            true
                        }
                        4 => {
                            c_try(|| {
                                sift_bsort_put_raw(a.p[0].cast(), a.u[0], a.p[1].cast(), a.w[1])
                            })?;
                            true
                        }
                        5 => {
                            c_try(|| sift_bsort_finish(a.p[0].cast()))?;
                            true
                        }
                        _ => {
                            let cmp = if a.p[1].is_null() {
                                None
                            } else {
                                Some(crate::agg_pwt_ffi::pg_leaves::fn_ptr(a.p[1]))
                            };
                            a.p[2] = c_try(|| {
                                sift_bsort_begin_raw(a.p[0], a.u[0], -1, false, true, cmp, a.p[3])
                            })?
                            .cast();
                            true
                        }
                    };
                } else {
                    a.b[0] = match a.s[0] {
                        0 => {
                            a.p[3] = c_try(|| {
                                sift_agg_first_new(a.p[0].cast(), a.p[1], a.p[2].cast(), a.u[0])
                            })?
                            .cast();
                            true
                        }
                        1 => {
                            c_try(|| sift_agg_first_offer(a.p[0].cast(), a.p[1]))?;
                            true
                        }
                        _ => c_try(|| sift_agg_first_next(a.p[0].cast(), a.p[1]))?,
                    };
                }
                Ok(())
            })())
        }
        34 if a.w[0] != 2 && a.w[0] != 4 && a.w[0] != 8 => Some((|| unsafe {
            let g = a.p[0].cast::<CSiftAggGroup>();
            let set = a.p[1].cast::<CAggSet>();
            match a.w[0] {
                1 => c_try(|| {
                    if a.b[0] {
                        crate::agg_core_b_ffi::pg_exec::sift_agg_wide_overflow()
                    } else {
                        float_overflow_error()
                    }
                })?,
                3 => c_try(|| agg_gen_combine((*g).r#gen, a.s[0], a.p[1], a.p[2]))?,
                5 => c_try(|| {
                    group_dist_init(g);
                    crate::agg1_exec_ffi::group_filter_derive::group_filter_init(a.p[0]);
                    crate::agg_pwt_ffi::inline_helpers::sift_hbytes_init(
                        (&raw mut (*g).kbuf).cast(),
                        (*g).cx,
                    );
                })?,
                6 => {
                    (*g).r#gen = c_try(|| agg_gen_new(a.p[2].cast(), (*g).cx.cast(), (*g).budget))?;
                }
                7 => c_try(|| {
                    if a.b[0] {
                        agg_gen_finish((*g).r#gen, a.p[0]);
                    } else {
                        group_bulk_settle(g);
                        group_sets_settle(g);
                    }
                })?,
                9 => {
                    if a.b[0] {
                        a.b[1] = c_try(|| group_bulk_next(g, a.p[2].cast(), a.p[3].cast()))?;
                    } else {
                        a.p[4] = if !(*set).cmp.is_null() {
                            c_try(|| group_compact_next(g, set, a.p[2].cast(), a.p[3].cast()))?
                                .cast_mut()
                                .cast()
                        } else {
                            c_try(|| group_tlht_next(g, set, a.p[2].cast(), a.p[3].cast()))?
                                .cast_mut()
                                .cast()
                        };
                    }
                }
                10 => {
                    if a.b[1] {
                        a.u[0] = c_try(|| {
                            group_agg_datum(
                                g,
                                a.p[2].cast(),
                                a.p[3].cast(),
                                a.w[1],
                                &raw mut a.b[0],
                            )
                        })?;
                    } else {
                        c_try(|| {
                            group_key_datums(
                                g,
                                set,
                                a.p[4].cast(),
                                a.p[5].cast(),
                                a.p[2].cast(),
                                a.p[3].cast(),
                                u32::MAX,
                            );
                        })?;
                    }
                }
                11 => c_try(|| {
                    if a.b[0] {
                        agg_gen_free((*g).r#gen);
                    } else {
                        agg_gen_unbound((*g).r#gen);
                    }
                })?,
                12 => c_try(|| {
                    if a.b[0] {
                        sift_rec_flush_ht(
                            a.p[0].cast(),
                            a.p[1].cast(),
                            a.p[2].cast(),
                            crate::agg_pwt_ffi::pg_leaves::fn_ptr(a.p[3]),
                            a.p[4],
                        );
                    } else {
                        sift_rec_distinct_count(a.p[0].cast(), a.p[1].cast(), a.u[0]);
                    }
                })?,
                13 => {
                    if a.b[0] {
                        let ht = a.p[0].cast::<crate::flip5_agg_exec::CSiftSaltedHT>();
                        let sh = &*a.p[1].cast::<CSiftRadixShape>();
                        c_try(|| {
                            crate::agg_core_b_ffi::shells::sift_ht_init_ex(
                                ht,
                                a.w[1],
                                sh.wide_key,
                                sh.ext_stride,
                                sh.ext_dist_off,
                            );
                            (*ht).inline_ext = sh.inline_ext;
                        })?;
                    } else if a.b[1] {
                        c_try(|| sift_rec_merge(a.p[0].cast(), a.p[1].cast()))?;
                    } else {
                        a.p[2] =
                            c_try(|| sift_rec_merge_state(a.p[0].cast(), a.p[1].cast()))?.cast();
                    }
                }
                14 => {
                    let sh = &*a.p[0].cast::<CSiftRadixShape>();
                    if a.b[0] {
                        if !sh.part_begin.is_null() {
                            let f: unsafe extern "C" fn(*const CSiftRadixShape) =
                                crate::agg_pwt_ffi::pg_leaves::fn_ptr(sh.part_begin);
                            c_try(|| f(sh))?;
                        }
                    } else if !sh.held.is_null() {
                        let f: unsafe extern "C" fn(*const CSiftRadixShape) -> u64 =
                            crate::agg_pwt_ffi::pg_leaves::fn_ptr(sh.held);
                        a.u[0] = c_try(|| f(sh))?;
                    } else {
                        a.u[0] = 0;
                    }
                }
                15 => match a.s[0] {
                    0 => {
                        a.b[0] = c_try(|| {
                            group_compact_batch(g, set, a.p[2].cast(), a.p[3].cast(), a.p[4].cast())
                        })?;
                    }
                    1 => {
                        c_try(|| group_gid_fold_slice(g, set, a.w[1] as u16, a.p[2].cast()))?;
                    }
                    2 => c_try(|| {
                        crate::agg_pwt_ffi::inline_helpers::sift_hbytes_put(
                            a.p[0].cast(),
                            a.p[1],
                            a.w[1] as usize,
                        );
                    })?,
                    3 => {
                        a.p[2] = c_try(|| {
                            crate::agg_pwt_ffi::inline_helpers::sift_hbytes_room(
                                a.p[0].cast(),
                                a.u[0] as usize,
                            )
                        })?
                        .cast();
                    }
                    4 => {
                        let b = &mut *a.p[0].cast::<crate::agg1_exec_ffi::CSiftAggBudget>();
                        *b = core::mem::zeroed();
                        b.total = a.u[0];
                    }
                    _ => {
                        let tracked = &mut *a.p[1].cast::<u64>();
                        let old = *tracked;
                        let new_b = a.u[0];
                        *tracked = new_b;
                        if !a.p[0].is_null() && new_b != old {
                            let b = &mut *a.p[0].cast::<crate::agg1_exec_ffi::CSiftAggBudget>();
                            let c = a.w[1] as usize;
                            if new_b > old {
                                let d = new_b - old;
                                b.comp_cur[c] = b.comp_cur[c].wrapping_add(d);
                                b.reserved = b.reserved.wrapping_add(d);
                                if b.comp_cur[c] > b.comp_peak[c] {
                                    b.comp_peak[c] = b.comp_cur[c];
                                }
                                if b.reserved > b.peak_total {
                                    b.peak_total = b.reserved;
                                }
                            } else {
                                let d = old - new_b;
                                b.comp_cur[c] = b.comp_cur[c].saturating_sub(d);
                                b.reserved = b.reserved.saturating_sub(d);
                            }
                        }
                    }
                },
                _ => match a.s[0] {
                    0 => {
                        a.p[3] = c_try(|| {
                            sift_ht_upsert_wide_lazy(
                                (&raw mut (*set).ht).cast(),
                                a.u[0],
                                a.p[2],
                                a.w[1],
                                u64::from(a.b[0]),
                                &raw mut a.b[1],
                            )
                        })?
                        .cast();
                    }
                    1 => c_try(|| sift_ht_reserve_batch((&raw mut (*set).ht).cast(), a.w[1]))?,
                    2 => c_try(|| {
                        if !(*set).tlht.is_null() {
                            sift_tlht_upsert_batch(
                                (*set).tlht.cast(),
                                (*g).hash.as_ptr(),
                                (*g).ikey.as_ptr().cast(),
                                u32::from(a.w[1] as u16),
                                (*g).slots.as_mut_ptr().cast(),
                            );
                        } else {
                            sift_ht_upsert_batch(
                                &raw mut (*set).ht,
                                (*g).hash.as_ptr(),
                                ((*g).ikey.as_ptr()).cast(),
                                u32::from(a.w[1] as u16),
                                (*g).slots.as_mut_ptr(),
                            );
                        }
                    })?,
                    3 => c_try(|| {
                        sift_str_batch_upsert(
                            (&raw mut (*set).ht).cast(),
                            a.p[2].cast(),
                            (*g).sel.as_ptr(),
                            a.w[1] as u16,
                            (*g).hash.as_mut_ptr(),
                            (*g).slots.as_mut_ptr().cast(),
                        );
                    })?,
                    4 => c_try(|| sift_ht_presize(&raw mut (*set).ht, a.w[1]))?,
                    5 => c_try(|| {
                        sift_wide_batch_init(
                            (&raw mut (*g).wb).cast(),
                            (*g).cx.cast(),
                            a.w[1] as u16,
                        );
                    })?,
                    6 => {
                        a.b[0] = c_try(|| {
                            sift_wide_dict_upsert(
                                (&raw mut (*g).wb).cast(),
                                (*g).cx.cast(),
                                (&raw mut (*set).ht).cast(),
                                (*set).kidx.as_ptr(),
                                (*set).nk,
                                a.p[2].cast(),
                                (*g).sel.as_ptr(),
                                a.w[1] as u16,
                                (*g).hash.as_mut_ptr(),
                                (*g).slots.as_mut_ptr().cast(),
                            )
                        })?;
                    }
                    _ => c_try(|| {
                        sift_wide_batch_build(
                            (&raw mut (*g).wb).cast(),
                            (*set).kidx.as_ptr(),
                            (*set).nk,
                            a.p[2].cast(),
                            (*g).sel.as_ptr(),
                            a.w[1] as u16,
                        );
                        sift_wide_batch_upsert(
                            (&raw mut (*set).ht).cast(),
                            (&raw mut (*g).wb).cast(),
                            a.w[1] as u16,
                            (*g).slots.as_mut_ptr().cast(),
                        );
                    })?,
                },
            }
            Ok(())
        })()),
        35 if (a.w[0] == 8 && !(a.s[0] == 6 && a.b[1])) || a.w[0] == 10 => Some((|| unsafe {
            let st = agg_state_tail(a.p0_state());
            if a.w[0] == 8 {
                match a.s[0] {
                    0 => {
                        a.b[0] = c_try(|| {
                            crate::agg_pwt_ffi::par_node::sift_agg_par_node_attached(st.par.cast())
                        })?;
                    }
                    1 => c_try(|| sift_agg_par_node_summary(st.par.cast(), a.p[1].cast()))?,
                    2 => c_try(|| {
                        crate::agg_pwt_ffi::par_node::sift_agg_par_node_set_alone(
                            st.par.cast(),
                            a.b[0],
                        );
                    })?,
                    3 => {
                        c_try(|| {
                            crate::agg::plan::star::host::ext::sift_agg_star_set_budget(
                                st.star.cast(),
                                a.p[1],
                            );
                        })?;
                        a.b[0] = c_try(|| sift_agg_star_one_pass(st.star.cast()))?;
                    }
                    4 => {
                        if a.b[0] {
                            c_try(|| sift_agg_star_close(st.star.cast()))?;
                        } else {
                            let _ = c_try(|| {
                                crate::agg::plan::star::host::ext::sift_agg_star_cache(
                                    st.star.cast(),
                                    &raw mut a.w[1],
                                    &raw mut a.w[2],
                                )
                            })?;
                        }
                    }
                    5 => {
                        if a.b[0] {
                            c_try(|| {
                                crate::agg::plan::fuse::scope::sift_agg_fuse_detach(
                                    &raw mut st.arm,
                                );
                            })?;
                        } else {
                            a.u[0] = c_try(|| {
                                crate::agg::plan::fuse::scope::sift_agg_fuse_parts_sig(
                                    st.spec.cast(),
                                    st.nsources,
                                )
                            })?;
                        }
                    }
                    6 => {
                        a.b[0] = if a.b[2] {
                            let st1 = agg_state_tail(a.p[1]);
                            c_try(|| {
                                crate::agg::plan::fuse::scope::sift_agg_fuse_same_parts(
                                    st.spec.cast(),
                                    st.nsources,
                                    st1.spec.cast(),
                                    st1.nsources,
                                )
                            })?
                        } else {
                            let st1 = agg_state_tail(a.p[1]);
                            c_try(|| {
                                crate::agg::plan::scope::route_plan::sift_agg_scope_routers_equal(
                                    st1.sources.cast(),
                                    st.sources.cast(),
                                )
                            })?
                        };
                    }
                    7 => c_try(|| {
                        crate::r3_aex_ffi::gpu_query_api::sift_agg_gpu_end(&raw mut st.gpu);
                    })?,
                    8 => c_try(|| {
                        sift_agg_rows_finish(st.rows.cast());
                        sift_agg_rows_skip(st.rows.cast(), a.i[0]);
                    })?,
                    _ => {
                        a.b[0] = c_try(|| {
                            sift_agg_rows_next(st.rows.cast(), &raw mut a.w[1], &raw mut a.u[0])
                        })?;
                    }
                }
            } else {
                let c_ptr = a.p[1].cast::<crate::agg::plan::fuse::scope::CSiftAggFuseCohort>();
                match a.s[0] {
                    0 => {
                        let c = &mut *c_ptr;
                        let unnest = !(*st.spec).ext.is_null() && (*(*st.spec).ext).unnest;
                        *a = CoreAArgs::default();
                        a.p[2] = (&raw mut c.budget).cast();
                        a.s[1] = c.narms;
                        a.b[0] = unnest;
                    }
                    1 => {
                        let arms = crate::agg::plan::fuse::scope::cohort_arms_ptr(c_ptr);
                        a.p[2] = (*(*arms.add(a.s[1] as usize))).owner;
                    }
                    2 => {
                        if !a.p[2].is_null() {
                            st.gcx = a.p[2].cast();
                        }
                        if !a.p[3].is_null() {
                            st.exec_budget = a.p[3].cast();
                        }
                        if !a.p[4].is_null() {
                            st.group = a.p[4].cast();
                        }
                        st.ran = true;
                    }
                    _ => (*c_ptr).ran = true,
                }
            }
            Ok(())
        })()),
        _ => {
            let _ = (sift_agg_star_open as usize, ptr::null::<c_void>());
            None
        }
    }
}

trait CoreAArgsExt {
    fn p0_state(&self) -> *mut c_void;
}
impl CoreAArgsExt for CoreAArgs {
    #[inline]
    fn p0_state(&self) -> *mut c_void {
        self.p[0]
    }
}
