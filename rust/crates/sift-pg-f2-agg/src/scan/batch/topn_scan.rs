use super::bridge::{CF2AggCtx, CF2AggGran, CF2AggPart, eval_rows_impl};
use super::topn::{
    CSiftTopNSchedTok, CSiftTournStats, SF2_ORDER_NONE, SF2_ORDER_REVERSE, SIFT_TOURN_MAX_KEYS,
    STOK_GRANULE, STOK_KEY_FRONTIER, STOK_PARTITION, TOP_OPS, TOPN_L0_SLAB, TopSrc,
    expand_partition, f64_order_i64, part_close, part_of, pending, push_granule,
};
use crate::common::{err_failed, err_status, host_alloc_in};
use crate::scan::fill::pg_scan::{
    sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset, sift_pg_topn_phase_and_cap,
};
use crate::source::table_arms::{
    f2agg_part_why, sift_r3_rs_f2agg_end, sift_r3_rs_f2agg_fetch, sift_r3_rs_f2agg_granule_begin,
    sift_r3_rs_f2agg_granule_tids_rows, sift_r3_rs_f2agg_granule_views_rows, sift_r3_rs_f2agg_slab,
    sift_r3_rs_f2agg_vet,
};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::agg::SIFT_CELL_F8;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_agg::agg_topn::{
    drop_worse_than_theta_f64, drop_worse_than_theta_i64, drop_worse_than_theta_null,
    live_rows_collect,
};
use sift_pg_agg_exec::compat::execution_kernels::win_plan_ffi::CSiftTopNWinRow;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::consts::SIFT_POINT_ROWS_MAX;
use sift_pg_f2_storage::storage::leaf;
use sift_vec::VEC_LEN;
const TOPN_PROGRESS_INTERVAL: u32 = 4096;
/// C-ABI mirror of `F2AggGranState` (`src/col/f2/agg/ffi.h`, 224 bytes).
use crate::leaf::pg::CF2AggGranState;
use sift_pg_f2_storage::consts::SIFT_VET_NONE;
const _: () = {
    assert!(size_of::<CF2AggGranState>() == 224);
    assert!(offset_of!(CF2AggGranState, gran) == 192);
};
#[inline]
unsafe fn sift_tourn_theta(t: *const c_void, key0: *mut i64, null0: *mut bool) -> bool {
    unsafe {
        sift_pg_agg_exec::compat::agg_core_b_ffi::pg_tourn::sift_tourn_theta(t.cast(), key0, null0)
    }
}
#[inline]
unsafe fn sift_tourn_stats(t: *mut c_void) -> *mut CSiftTournStats {
    unsafe { sift_pg_agg_exec::compat::agg_core_b_ffi::pg_tourn::sift_tourn_stats(t.cast()).cast() }
}
#[inline]
fn topn_expand_phase() -> i32 {
    sift_pg_topn_phase_and_cap(4) as i32
}
pub(super) unsafe extern "C" fn top_expand_cb(
    src: *mut c_void,
    t: *mut c_void,
    tok: *const c_void,
) {
    unsafe {
        pg_global::call(|eb| {
            let s = src.cast::<TopSrc>();
            let tk = &*tok.cast::<CSiftTopNSchedTok>();
            let stats = sift_tourn_stats(t);
            if c_int::from(tk.kind) == STOK_PARTITION {
                expand_partition(s, t, tk.part_slot, eb);
                return err_status(eb);
            }
            let p = part_of(s, tk.part_slot, tk.part_idx, eb);
            sift_pg_base::try_status!(err_status(eb));
            let ng = (*(*p).part).ngranules;
            if (*p).r#match != SF2_ORDER_NONE {
                let first_g = if (*p).r#match == SF2_ORDER_REVERSE {
                    ng - 1
                } else {
                    0
                };
                push_granule(
                    s,
                    t,
                    STOK_KEY_FRONTIER,
                    tk.part_slot,
                    tk.part_idx,
                    first_g,
                    eb,
                );
                if !err_failed(eb) {
                    let _ = leaf::preaggregate::tourn_run(
                        t,
                        ptr::addr_of!(TOP_OPS).cast_mut().cast(),
                        src,
                        eb,
                    );
                }
            } else {
                (*stats).unsorted_granules += u64::from(ng);
                let mut g = 0u32;
                while g < ng {
                    let end = g + (*s).granules.min(ng - g);
                    while g < end {
                        push_granule(s, t, STOK_GRANULE, tk.part_slot, tk.part_idx, g, eb);
                        sift_pg_base::try_status!(err_status(eb));
                        g += 1;
                    }
                    let _ = leaf::preaggregate::tourn_run(
                        t,
                        ptr::addr_of!(TOP_OPS).cast_mut().cast(),
                        src,
                        eb,
                    );
                    sift_pg_base::try_status!(err_status(eb));
                }
            }
            if !err_failed(eb) {
                part_close(s, stats, eb);
            }
            err_status(eb)
        });
    }
}
pub(super) unsafe extern "C" fn top_frontier_next_cb(
    src: *mut c_void,
    t: *mut c_void,
    tok: *const c_void,
) {
    unsafe {
        pg_global::call(|eb| {
            let s = src.cast::<TopSrc>();
            let tk = &*tok.cast::<CSiftTopNSchedTok>();
            let p = &(*s).current;
            let ng = (*p.part).ngranules;
            let next = if p.r#match == SF2_ORDER_REVERSE {
                tk.local_g.checked_sub(1)
            } else if tk.local_g + 1 < ng {
                Some(tk.local_g + 1)
            } else {
                None
            };
            if let Some(ng_idx) = next {
                push_granule(
                    s,
                    t,
                    STOK_KEY_FRONTIER,
                    tk.part_slot,
                    tk.part_idx,
                    ng_idx,
                    eb,
                );
            }
            err_status(eb)
        });
    }
}
unsafe fn drop_worse_than_theta(s: &TopSrc, t: *mut c_void, g: &CF2AggGran, cand: *mut u64) -> u32 {
    unsafe {
        let (mut th, mut th_null) = (0i64, false);
        if !sift_tourn_theta(t, &mut th, &mut th_null) {
            return 0;
        }
        let v = &*g.views.add(s.key_leaf[0] as usize);
        let o = s.spec.order[0];
        let strict = s.spec.nkeys == 1 && !s.spec.with_ties;
        let nu = g.n.max(0) as usize;
        let csl = opt_slice_mut(cand, nu.div_ceil(64));
        let nsl = opt_slice(v.isnull, nu);
        let pruned = if th_null {
            drop_worse_than_theta_null(csl, nsl, nu, o.nulls_first, strict)
        } else if v.kind == SIFT_CELL_F8 {
            drop_worse_than_theta_f64(
                csl,
                opt_slice(v.f, nu),
                nsl,
                nu,
                th,
                o.desc,
                o.nulls_first,
                strict,
            )
        } else {
            drop_worse_than_theta_i64(
                csl,
                opt_slice(v.i, nu),
                nsl,
                nu,
                th,
                o.desc,
                o.nulls_first,
                strict,
            )
        };
        (*sift_tourn_stats(t)).simd_pruned_rows += u64::from(pruned);
        pruned
    }
}
unsafe fn vet_granule(
    c: *mut CF2AggCtx,
    p: *const CF2AggPart,
    tid: *const u64,
    n: c_int,
    mask: *mut u64,
    err: *mut SiftErrBuf,
) -> u32 {
    unsafe {
        let why = f2agg_part_why(c.cast(), p.cast());
        let mut total = 0u32;
        if why == SIFT_VET_NONE {
            for w in 0..(n.max(0) as usize).div_ceil(64) {
                total += (*mask.add(w)).count_ones();
            }
            return total;
        }
        let mut r0: c_int = 0;
        while r0 < n {
            let chunk = (VEC_LEN as i32).min(n - r0);
            let words = (chunk as usize).div_ceil(64);
            let (w0, mut any) = ((r0 as usize) / 64, 0u64);
            for w in 0..words {
                any |= *mask.add(w0 + w);
            }
            if any != 0 {
                let mut kept = 0u16;
                sift_r3_rs_f2agg_vet(
                    c.cast(),
                    tid.add(r0 as usize),
                    chunk,
                    why,
                    mask.add(w0),
                    &mut kept,
                    &mut *err,
                );
                return_on_error!(err, 0);
                total += u32::from(kept);
            }
            r0 += VEC_LEN as i32;
        }
        total
    }
}
unsafe fn offer_rows(
    s: &TopSrc,
    t: *mut c_void,
    g: &CF2AggGran,
    pass: *const u64,
    slot: u32,
    granule: u32,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let phase = topn_expand_phase();
        let mut rows = g.n.max(0) as u32;
        let nw = (g.n.max(0) as usize).div_ceil(64);
        for w in 0..nw {
            if w != 0 && w % ((TOPN_PROGRESS_INTERVAL as usize) / 64) == 0 {
                (crate::host().sift_progress_inputs)(phase, TOPN_PROGRESS_INTERVAL);
                rows = rows.saturating_sub(TOPN_PROGRESS_INTERVAL);
            }
            let mut bits = *pass.add(w);
            while bits != 0 {
                let r = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let mut row = CSiftTopNWinRow {
                    key: [0; SIFT_TOURN_MAX_KEYS],
                    tid: *g.tid.add(r),
                    part_slot: slot,
                    local_g: granule as u16,
                    row_ord: r as u16,
                    nulls: 0,
                };
                for k in 0..(s.spec.nkeys.max(0) as usize) {
                    let v = &*g.views.add(s.key_leaf[k] as usize);
                    if *v.isnull.add(r) {
                        row.nulls |= 1u8 << k;
                    } else {
                        row.key[k] = if v.kind == SIFT_CELL_F8 {
                            f64_order_i64(*v.f.add(r))
                        } else {
                            *v.i.add(r)
                        };
                    }
                }
                let mut offered = false;
                let _ = leaf::preaggregate::tourn_offer(
                    t,
                    ptr::addr_of!(row).cast_mut().cast(),
                    &mut offered,
                    &mut *err,
                );
                return_on_error!(err);
            }
        }
        (crate::host().sift_progress_inputs)(phase, rows);
    }
}
#[inline]
unsafe fn sparse_rows(
    bits: *const u64,
    nu: usize,
    ncnt: u32,
    arows: &mut [u16; SIFT_POINT_ROWS_MAX],
) -> (*const u16, c_int, bool) {
    let sparse = (ncnt as usize) * 4 < nu && (ncnt as usize) <= SIFT_POINT_ROWS_MAX;
    if sparse {
        let _ = live_rows_collect(
            unsafe { opt_slice(bits, nu.div_ceil(64)) },
            nu,
            Some(arows),
            SIFT_POINT_ROWS_MAX,
        );
        (arows.as_ptr(), ncnt as i32, true)
    } else {
        (ptr::null(), 0, false)
    }
}
pub(super) unsafe extern "C" fn top_scan_cb(src: *mut c_void, t: *mut c_void, tok: *const c_void) {
    sift_pg_base::ffi_catch_or!((), {
        unsafe {
            pg_global::call(|eb| {
                let s = src.cast::<TopSrc>();
                let tk = &*tok.cast::<CSiftTopNSchedTok>();
                let _ = sift_host_pg_mcxt_reset((*s).gcx, eb);
                let mut _old_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch((*s).gcx));
                let mut g = CF2AggGran::default();
                let mut pass: *mut u64 = ptr::null_mut();
                if c_int::from(tk.kind) == TOPN_L0_SLAB {
                    let Some(plan) = crate::views::PlanView::from_raw((*(*s).c).plan) else {
                        drop(_old_mcxt.take());
                        return sift_abi::SiftStatus::Ok;
                    };
                    let slot = tk.part_slot as usize;
                    let l0_head = plan
                        .tail(slot)
                        .map_or(INVALID_BLOCK_NUMBER, |tv| tv.l0_head);
                    let px = pending(&*s, slot, eb);
                    if !err_failed(eb)
                        && let Some(part_e) = plan.partition(slot)
                    {
                        let _ = sift_r3_rs_f2agg_slab(
                            (*s).c.cast(),
                            ptr::from_ref(part_e),
                            l0_head,
                            px,
                            false,
                            (*s).leaves.as_ptr(),
                            (*s).nleaves,
                            ptr::addr_of_mut!(g),
                            eb,
                        );
                    }
                    if !err_failed(eb) {
                        let _ = drop_worse_than_theta(&*s, t, &g, g.live);
                        let nu = g.n.max(0) as usize;
                        if live_rows_collect(
                            opt_slice(g.live, nu.div_ceil(64)),
                            nu,
                            None,
                            SIFT_POINT_ROWS_MAX,
                        ) > 0
                        {
                            pass = host_alloc_in(
                                (*s).gcx,
                                nu.div_ceil(64).max(1) * size_of::<u64>(),
                                8,
                                false,
                            )
                            .cast();
                            if eval_rows_impl((*s).ev, &g, g.live, pass, eb) == 0 {
                                pass = ptr::null_mut();
                            }
                        }
                    }
                } else {
                    let mut st: CF2AggGranState = FromZeros::new_zeroed();
                    sift_r3_rs_f2agg_granule_begin(
                        (*s).c.cast(),
                        (*s).current.part.cast(),
                        tk.local_g,
                        ptr::addr_of_mut!(st),
                        eb,
                    );
                    if !err_failed(eb) {
                        let had_tid = !st.gran.tid.is_null();
                        let nu = st.gran.n.max(0) as usize;
                        let mut nlive = live_rows_collect(
                            opt_slice(st.gran.live, nu.div_ceil(64)),
                            nu,
                            None,
                            SIFT_POINT_ROWS_MAX,
                        );
                        if nlive > 0 {
                            (*sift_tourn_stats(t)).key_rows += nu as u64;
                        }
                        let (mut th, mut th_null) = (0i64, false);
                        if nlive > 0 && sift_tourn_theta(t, &mut th, &mut th_null) {
                            sift_r3_rs_f2agg_granule_views_rows(
                                (*s).c.cast(),
                                ptr::addr_of_mut!(st),
                                ptr::addr_of!((*s).key_leaf[0]),
                                1,
                                ptr::null(),
                                0,
                                eb,
                            );
                            if !err_failed(eb) {
                                nlive -= drop_worse_than_theta(&*s, t, &st.gran, st.gran.live);
                            }
                        }
                        if !err_failed(eb) && nlive > 0 {
                            let mut arows = [0u16; SIFT_POINT_ROWS_MAX];
                            if (*s).n_eval_leaves > 0 {
                                let (rptr, rcnt, _) =
                                    sparse_rows(st.gran.live, nu, nlive, &mut arows);
                                sift_r3_rs_f2agg_granule_views_rows(
                                    (*s).c.cast(),
                                    ptr::addr_of_mut!(st),
                                    (*s).leaves.as_ptr(),
                                    (*s).n_eval_leaves,
                                    rptr,
                                    rcnt,
                                    eb,
                                );
                            }
                            if !err_failed(eb) {
                                pass = host_alloc_in(
                                    (*s).gcx,
                                    nu.div_ceil(64).max(1) * size_of::<u64>(),
                                    8,
                                    false,
                                )
                                .cast();
                                let mut npass =
                                    eval_rows_impl((*s).ev, &st.gran, st.gran.live, pass, eb);
                                if !err_failed(eb) && npass > 0 && !had_tid {
                                    let (rptr, rcnt, _) = sparse_rows(pass, nu, npass, &mut arows);
                                    sift_r3_rs_f2agg_granule_tids_rows(
                                        (*s).c.cast(),
                                        ptr::addr_of_mut!(st),
                                        rptr,
                                        rcnt,
                                        eb,
                                    );
                                    if !err_failed(eb) {
                                        npass = vet_granule(
                                            (*s).c,
                                            (*s).current.part,
                                            st.gran.tid,
                                            st.gran.n,
                                            pass,
                                            eb,
                                        );
                                    }
                                }
                                if !err_failed(eb) && npass > 0 {
                                    let (rptr, rcnt, sp) = sparse_rows(pass, nu, npass, &mut arows);
                                    sift_r3_rs_f2agg_granule_views_rows(
                                        (*s).c.cast(),
                                        ptr::addr_of_mut!(st),
                                        (*s).key_leaf.as_ptr(),
                                        (*s).spec.nkeys,
                                        rptr,
                                        rcnt,
                                        eb,
                                    );
                                    if !err_failed(eb) && (*s).spec.nkeys > 1 {
                                        (*sift_tourn_stats(t)).secondary_rows_decoded +=
                                            if sp { u64::from(npass) } else { nu as u64 };
                                    }
                                } else {
                                    pass = ptr::null_mut();
                                }
                            }
                        }
                        g = st.gran;
                    }
                }
                if !err_failed(eb) {
                    if !pass.is_null() {
                        offer_rows(
                            &*s,
                            t,
                            &g,
                            pass,
                            tk.part_slot,
                            if c_int::from(tk.kind) == TOPN_L0_SLAB {
                                0
                            } else {
                                tk.local_g
                            },
                            eb,
                        );
                    } else {
                        (crate::host().sift_progress_inputs)(
                            topn_expand_phase(),
                            g.n.max(0) as u32,
                        );
                    }
                }
                drop(_old_mcxt.take());
                err_status(eb)
            });
        }
    })
}
pub(super) unsafe extern "C" fn top_fetch_cb(
    src: *mut c_void,
    w: *const CSiftTopNWinRow,
    attnos: *const i16,
    n: c_int,
    values: *mut u64,
    isnull: *mut bool,
) -> bool {
    let mut ok = false;
    unsafe {
        let s = src.cast::<TopSrc>();
        pg_global::call(|eb| {
            sift_r3_rs_f2agg_fetch(
                (*s).c.cast(),
                (*w).tid,
                attnos,
                n,
                values,
                isnull,
                &mut ok,
                eb,
            );
            err_status(eb)
        });
    }
    ok
}
pub(super) unsafe extern "C" fn top_close_cb(src: *mut c_void) {
    unsafe {
        let s = src.cast::<TopSrc>();
        pg_global::call(|eb| {
            sift_r3_rs_f2agg_end((*s).c.cast(), eb);
            let _ = sift_host_pg_mcxt_delete((*s).cx, eb);
            err_status(eb)
        });
    }
}
