use super::bridge::{CF2AggCtx, CF2AggGran, CF2AggPart, eval_rows_impl};
use super::topn::{
    CSiftTopNSchedTok, SF2_ORDER_NONE, SF2_ORDER_REVERSE, SIFT_TOURN_MAX_KEYS, STOK_GRANULE, STOK_KEY_FRONTIER,
    STOK_PARTITION, TOPN_L0_SLAB, TopSrc, expand_partition, f64_order_i64, part_close, part_of, pending, push_granule,
    tourn_run,
};
use crate::common::result_to_status;
use crate::scan::fill::pg_scan::sift_pg_topn_phase_and_cap;
use crate::source::table_arms::{
    f2agg_part_why, sift_r3_rs_f2agg_end, sift_r3_rs_f2agg_fetch, sift_r3_rs_f2agg_granule_begin,
    sift_r3_rs_f2agg_granule_tids_rows, sift_r3_rs_f2agg_granule_views_rows, sift_r3_rs_f2agg_slab,
    sift_r3_rs_f2agg_vet,
};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use pg_tourn::sift_tourn_theta;
use sift_abi::agg::SIFT_CELL_F8;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_agg::agg_topn::{
    drop_worse_than_theta_f64, drop_worse_than_theta_i64, drop_worse_than_theta_null, live_rows_collect,
};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::agg_core_b_ffi::pg_tourn::{self, CSiftTournament, SiftTopNWinRow, SiftTournStats};
use sift_pg_agg_exec::compat::execution_kernels::win_plan_ffi::CSiftTopNWinRow;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mcxt::host_mcxt_reset;
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::consts::SIFT_POINT_ROWS_MAX;
use sift_vec::VEC_LEN;
const TOPN_PROGRESS_INTERVAL: u32 = 4096;
/// C-ABI mirror of `F2AggGranState` (`src/col/f2/agg/ffi.h`, 224 bytes).
use crate::leaf::pg::CF2AggGranState;
use sift_pg_f2_storage::consts::SIFT_VET_NONE;
const _: () = {
    assert!(size_of::<CF2AggGranState>() == 224);
    assert!(offset_of!(CF2AggGranState, gran) == 192);
};
fn stats(t: &CSiftTournament) -> Result<ptr::NonNull<SiftTournStats>, SiftError> {
    pg_tourn::sift_tourn_stats(t)
        .and_then(|st| ptr::NonNull::new(st.as_ptr()))
        .ok_or_else(|| SiftError::invariant("missing tournament statistics"))
}
#[inline]
fn topn_expand_phase() -> i32 {
    sift_pg_topn_phase_and_cap(4) as i32
}
pub(super) unsafe extern "C" fn top_expand_cb(src: *mut c_void, t: *mut c_void, tok: *const c_void) {
    unsafe {
        let t = &*t.cast::<CSiftTournament>();
        pg_global::call(|eb| {
            let res = (|| -> Result<(), SiftError> {
                let s = &mut *src.cast::<TopSrc>();
                let tk = &*tok.cast::<CSiftTopNSchedTok>();
                let mut stats = stats(t)?;
                if c_int::from(tk.kind) == STOK_PARTITION {
                    return expand_partition(s, t, tk.part_slot);
                }
                part_of(s, tk.part_slot, tk.part_idx)?;
                let ng = (*s.current.part).ngranules;
                if ng == 0 {
                    return part_close(s, stats.as_mut());
                }
                if s.current.r#match != SF2_ORDER_NONE {
                    let first_g = if s.current.r#match == SF2_ORDER_REVERSE { ng - 1 } else { 0 };
                    push_granule(s, t, STOK_KEY_FRONTIER, tk.part_slot, tk.part_idx, first_g)?;
                    tourn_run(t, s)?;
                } else {
                    stats.as_mut().unsorted_granules += u64::from(ng);
                    let step = s.granules.max(1);
                    for base in (0..ng).step_by(step as usize) {
                        for g in base..base.saturating_add(step).min(ng) {
                            push_granule(s, t, STOK_GRANULE, tk.part_slot, tk.part_idx, g)?;
                        }
                        tourn_run(t, s)?;
                    }
                }
                part_close(s, stats.as_mut())
            })();
            result_to_status(eb, res)
        });
    }
}
pub(super) unsafe extern "C" fn top_frontier_next_cb(src: *mut c_void, t: *mut c_void, tok: *const c_void) {
    unsafe {
        let t = &*t.cast::<CSiftTournament>();
        pg_global::call(|eb| {
            let s = &*src.cast::<TopSrc>();
            let tk = &*tok.cast::<CSiftTopNSchedTok>();
            let p = &s.current;
            let ng = (*p.part).ngranules;
            let next = if p.r#match == SF2_ORDER_REVERSE {
                tk.local_g.checked_sub(1)
            } else if tk.local_g + 1 < ng {
                Some(tk.local_g + 1)
            } else {
                None
            };
            let res = if let Some(ng_idx) = next {
                push_granule(s, t, STOK_KEY_FRONTIER, tk.part_slot, tk.part_idx, ng_idx)
            } else {
                Ok(())
            };
            result_to_status(eb, res)
        });
    }
}
crate::scan::pg_safe_fns! {
    drop_worse_than_theta(s: &TopSrc, t: &CSiftTournament, g: &CF2AggGran, cand: &mut [u64]) -> Result<u32, SiftError> => {
    {
        let (mut th, mut th_null) = (0i64, false);
        if !sift_tourn_theta(t, &mut th, &mut th_null) {
            return Ok(0);
        }
        let kl0 = s.key_leaf[0] as usize;
        let v = &opt_slice(g.views, kl0 + 1)[kl0];
        let o = s.spec.order[0];
        let strict = s.spec.nkeys == 1 && !s.spec.with_ties;
        let nu = g.n.max(0) as usize;
        let csl = &mut *cand;
        let nsl = opt_slice(v.isnull, nu);
        let pruned = if th_null {
            drop_worse_than_theta_null(csl, nsl, nu, o.nulls_first, strict)
        } else if v.kind == SIFT_CELL_F8 {
            drop_worse_than_theta_f64(csl, opt_slice(v.f, nu), nsl, nu, th, o.desc, o.nulls_first, strict)
        } else {
            drop_worse_than_theta_i64(csl, opt_slice(v.i, nu), nsl, nu, th, o.desc, o.nulls_first, strict)
        };
        stats(t)?.as_mut().simd_pruned_rows += u64::from(pruned);
        Ok(pruned)
    }
    };
}
crate::scan::pg_safe_fns! {
    vet_granule(c: &mut CF2AggCtx, p: &CF2AggPart, tid: &[u64], mask: &mut [u64]) -> Result<u32, SiftError> => {
    {
        let why = f2agg_part_why(c, Some(p));
        let mut total = 0u32;
        if why == SIFT_VET_NONE {
            return Ok(mask.iter().map(|word| word.count_ones()).sum());
        }
        for (tids, words) in tid.chunks(VEC_LEN).zip(mask.chunks_mut(VEC_LEN / 64)) {
            if words.iter().any(|&word| word != 0) {
                total += u32::from(sift_r3_rs_f2agg_vet(c, tids.as_ptr(), tids.len() as i32, why, words.as_mut_ptr())?);
            }
        }
        Ok(total)
    }
    };
}
fn offer_rows(
    s: &TopSrc,
    t: &CSiftTournament,
    g: &CF2AggGran,
    pass: &[u64],
    slot: u32,
    granule: u32,
) -> Result<(), SiftError> {
    unsafe {
        let phase = topn_expand_phase();
        let mut rows = g.n.max(0) as u32;
        for (w, mut bits) in pass.iter().copied().enumerate() {
            if w != 0 && w % ((TOPN_PROGRESS_INTERVAL as usize) / 64) == 0 {
                (crate::host().sift_progress_inputs)(phase, TOPN_PROGRESS_INTERVAL);
                rows = rows.saturating_sub(TOPN_PROGRESS_INTERVAL);
            }
            while bits != 0 {
                let r = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let mut row = SiftTopNWinRow {
                    pad: [0; 7],
                    key: [0; SIFT_TOURN_MAX_KEYS],
                    tid: opt_slice(g.tid, r + 1)[r],
                    part_slot: slot,
                    local_g: granule as u16,
                    row_ord: r as u16,
                    nulls: 0,
                };
                for k in 0..(s.spec.nkeys.max(0) as usize) {
                    let kl = s.key_leaf[k] as usize;
                    let v = &opt_slice(g.views, kl + 1)[kl];
                    let cell = crate::scan::fill::ColRow::at(v, r, 0);
                    if cell.isnull {
                        row.nulls |= 1u8 << k;
                    } else {
                        row.key[k] = if v.kind == SIFT_CELL_F8 { f64_order_i64(cell.f) } else { cell.i };
                    }
                }
                pg_try_call(|| pg_tourn::sift_tourn_offer(t, &row))?;
            }
        }
        (crate::host().sift_progress_inputs)(phase, rows);
        Ok(())
    }
}
#[inline]
fn sparse_rows<'a>(bits: &[u64], nu: usize, ncnt: u32, rows: &'a mut [u16; SIFT_POINT_ROWS_MAX]) -> &'a [u16] {
    if (ncnt as usize) * 4 >= nu || ncnt as usize > SIFT_POINT_ROWS_MAX {
        return &[];
    }
    let count = live_rows_collect(bits, nu, Some(rows), SIFT_POINT_ROWS_MAX);
    &rows[..count as usize]
}
pub(super) unsafe extern "C" fn top_scan_cb(src: *mut c_void, t: *mut c_void, tok: *const c_void) {
    unsafe {
        let t = &*t.cast::<CSiftTournament>();
        pg_global::call(|eb| {
            let res = (|| -> Result<(), SiftError> {
                let s = &*src.cast::<TopSrc>();
                let tk = &*tok.cast::<CSiftTopNSchedTok>();
                host_mcxt_reset(s.gcx)?;
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.gcx);
                let mut g = CF2AggGran::default();
                let mut pass: *mut u64 = ptr::null_mut();
                if c_int::from(tk.kind) == TOPN_L0_SLAB {
                    let Some(plan) = crate::views::PlanView::from_optional((*s.c).plan.as_ref()) else {
                        return Ok(());
                    };
                    let slot = tk.part_slot as usize;
                    let l0_head = plan.tail(slot).map_or(INVALID_BLOCK_NUMBER, |tv| tv.l0_head);
                    let px = pending(s, slot)?;
                    if let Some(part_e) = plan.partition(slot) {
                        if let Some(gran) = sift_r3_rs_f2agg_slab(
                            &mut *s.c,
                            &part_e,
                            l0_head,
                            px.map_or(ptr::null(), |p| p.as_ptr()),
                            false,
                            &s.leaves[..s.nleaves.max(0) as usize],
                        )? {
                            g = gran;
                        }
                    }
                    drop_worse_than_theta(
                        s,
                        t,
                        &g,
                        sift_pg_base::guard::opt_slice_mut(g.live, ((&g).n.max(0) as usize).div_ceil(64)),
                    )?;
                    let nu = g.n.max(0) as usize;
                    if live_rows_collect(opt_slice(g.live, nu.div_ceil(64)), nu, None, SIFT_POINT_ROWS_MAX) > 0 {
                        pass = alloc_typed_in::<u64>(s.gcx, nu.div_ceil(64).max(1), false)?.cast();
                        if eval_rows_impl(
                            &mut *s.ev,
                            &g,
                            sift_pg_base::guard::opt_slice(g.live, ((&g).n.max(0) as usize).div_ceil(64)),
                            sift_pg_base::guard::opt_slice_mut(pass, ((&g).n.max(0) as usize).div_ceil(64)),
                        )? == 0
                        {
                            pass = ptr::null_mut();
                        }
                    }
                } else {
                    let mut st: CF2AggGranState = FromZeros::new_zeroed();
                    sift_r3_rs_f2agg_granule_begin(&mut *s.c, s.current.part, tk.local_g, &mut st)?;
                    let had_tid = !st.gran.tid.is_null();
                    let nu = st.gran.n.max(0) as usize;
                    let mut nlive =
                        live_rows_collect(opt_slice(st.gran.live, nu.div_ceil(64)), nu, None, SIFT_POINT_ROWS_MAX);
                    if nlive > 0 {
                        stats(t)?.as_mut().key_rows += nu as u64;
                    }
                    let (mut th, mut th_null) = (0i64, false);
                    if nlive > 0 && sift_tourn_theta(t, &mut th, &mut th_null) {
                        sift_r3_rs_f2agg_granule_views_rows(&*s.c, &mut st, &s.key_leaf[..1], &[])?;
                        nlive -= drop_worse_than_theta(
                            s,
                            t,
                            &st.gran,
                            sift_pg_base::guard::opt_slice_mut(
                                st.gran.live,
                                ((&st.gran).n.max(0) as usize).div_ceil(64),
                            ),
                        )?;
                    }
                    if nlive > 0 {
                        let mut arows = [0u16; SIFT_POINT_ROWS_MAX];
                        if s.n_eval_leaves > 0 {
                            let rows = sparse_rows(opt_slice(st.gran.live, nu.div_ceil(64)), nu, nlive, &mut arows);
                            sift_r3_rs_f2agg_granule_views_rows(
                                &*s.c,
                                &mut st,
                                &s.leaves[..s.n_eval_leaves as usize],
                                rows,
                            )?;
                        }
                        pass = alloc_typed_in::<u64>(s.gcx, nu.div_ceil(64).max(1), false)?.cast();
                        let mut npass = eval_rows_impl(
                            &mut *s.ev,
                            &st.gran,
                            sift_pg_base::guard::opt_slice(st.gran.live, ((&st.gran).n.max(0) as usize).div_ceil(64)),
                            sift_pg_base::guard::opt_slice_mut(pass, ((&st.gran).n.max(0) as usize).div_ceil(64)),
                        )?;
                        if npass > 0 && !had_tid {
                            let rows = sparse_rows(opt_slice(pass, nu.div_ceil(64)), nu, npass, &mut arows);
                            sift_r3_rs_f2agg_granule_tids_rows(&*s.c, &mut st, rows)?;
                            npass = vet_granule(
                                &mut *s.c,
                                &*s.current.part,
                                opt_slice(st.gran.tid, nu),
                                sift_pg_base::guard::opt_slice_mut(pass, nu.div_ceil(64)),
                            )?;
                        }
                        if npass > 0 {
                            let rows = sparse_rows(opt_slice(pass, nu.div_ceil(64)), nu, npass, &mut arows);
                            sift_r3_rs_f2agg_granule_views_rows(
                                &*s.c,
                                &mut st,
                                &s.key_leaf[..s.spec.nkeys as usize],
                                rows,
                            )?;
                            if s.spec.nkeys > 1 {
                                stats(t)?.as_mut().secondary_rows_decoded +=
                                    if !rows.is_empty() { u64::from(npass) } else { nu as u64 };
                            }
                        } else {
                            pass = ptr::null_mut();
                        }
                    }
                    g = st.gran;
                }
                if !pass.is_null() {
                    offer_rows(
                        s,
                        t,
                        &g,
                        opt_slice(pass, (g.n.max(0) as usize).div_ceil(64)),
                        tk.part_slot,
                        if c_int::from(tk.kind) == TOPN_L0_SLAB { 0 } else { tk.local_g },
                    )?;
                } else {
                    (crate::host().sift_progress_inputs)(topn_expand_phase(), g.n.max(0) as u32);
                }
                Ok(())
            })();
            result_to_status(eb, res)
        });
    }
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
        pg_global::result(|| {
            ok = sift_r3_rs_f2agg_fetch(&mut *(*s).c.cast(), (*w).tid, attnos, n, values, isnull)?;
            Ok(())
        });
    }
    ok
}
pub(super) unsafe extern "C" fn top_close_cb(src: *mut c_void) {
    unsafe {
        let s = src.cast::<TopSrc>();
        pg_global::result(|| {
            crate::common::closed(
                sift_r3_rs_f2agg_end(&mut *(*s).c.cast()),
                crate::common::call_eb(|eb| crate::leaf::pg_context::sift_f2as_pg_mcxt_delete((*s).cx, eb)),
            )
        });
    }
}
