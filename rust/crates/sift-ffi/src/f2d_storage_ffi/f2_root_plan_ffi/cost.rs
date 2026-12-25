//! Format 2 scan costing and native-order matching
//! (replaces `src/host_pg/f2_root_pg_cost.c` and `flip3_f2_storage/cost_tail_ffi.rs`).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::cost_est::{
    AmCostOut, AmCostParams, CostPartCache, CostPartStats, NativeOrderCol, compute_am_cost,
    const_in_runs, estimate_parts_surv, is_integer_leaf, native_order_cols_match,
    point_cost_finish, point_cost_plan, scattered_in_mark_bound,
};

use crate::f2d_storage_ffi::abi::{CRelFileLocator, pg_free};
use crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry;
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::f2_cache_ffi::{CPlanPartStats, sift_plan_cache_nparts};
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    SIFT_PARTENTRY_TAIL_BACKED, partentry_disk_tail_blk,
};
use crate::guard::{opt_slice, run_ffi};
use crate::r3_f2_pc_ffi::pg_rs_call;

const SIFT_COST_GRANULE_ROWS: f64 = 8192.0;
const SIFT_PARTENTRY_L1_COUNT_BIT: u32 = 1 << 4;
const SIFT_PARTENTRY_L1_SHIFT: u32 = 16;

thread_local! {
    static COST_PART_CACHE: RefCell<CostPartCache> = const { RefCell::new(CostPartCache::new()) };
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub(super) struct CAmCostPgInput {
    pub(super) locator: CRelFileLocator,
    pub(super) manifest_version: u64,
    pub(super) total_rows: u64,
    pub(super) total_dead: u64,
    pub(super) total_bytes: u64,
    pub(super) has_epoch: bool,
    pub(super) nkey: c_int,
    pub(super) index_only: bool,
    pub(super) has_pathkeys: bool,
    pub(super) has_sortopfamily: bool,
    pub(super) index_ncols: c_int,
    pub(super) index_pages: f64,
    pub(super) n_clauses: c_int,
    pub(super) n_filt: c_int,
    pub(super) n_rest: c_int,
    pub(super) lookups: c_int,
    pub(super) sel: f64,
    pub(super) f_time: f64,
    pub(super) f_mark: f64,
    pub(super) lead_sel: f64,
    pub(super) filt_ops: f64,
    pub(super) in_lists_cost: f64,
    pub(super) seq_page_cost: f64,
    pub(super) random_page_cost: f64,
    pub(super) shared_buffers: f64,
    pub(super) cpu_operator_cost: f64,
    pub(super) cpu_index_tuple_cost: f64,
    pub(super) lead_corr: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CScatteredInArg {
    pub(super) has_in: bool,
    pub(super) has_eq: bool,
    pub(super) max_nonconst_runs: f64,
    pub(super) has_range: bool,
    pub(super) min_i64: i64,
    pub(super) max_i64: i64,
    pub(super) nlists: c_int,
    pub(super) list_lens: [c_int; 8],
    pub(super) list_vals: [i64; 256],
    pub(super) list_offs: [c_int; 8],
}

use super::prims::{
    sift_f2s3_cost_count_parts_try, sift_f2s3_cost_def_fields, sift_f2s3_cost_finish_close,
    sift_f2s3_cost_gather_try, sift_f2s3_cost_native_order_cols_try, sift_f2s3_cost_pages_fetched,
    sift_f2s3_cost_visit,
};

#[inline]
fn cost_clamp(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

unsafe fn cost_part_count(
    rel: *mut c_void,
    loc: CRelFileLocator,
    version: u64,
) -> Result<CostPartStats, sift_host::SiftError> {
    if let Some(s) = COST_PART_CACHE.with(|c| {
        c.borrow()
            .get(loc.spc_oid, loc.db_oid, loc.rel_number, version)
    }) {
        return Ok(s);
    }
    let mut ps = CPlanPartStats::default();
    if unsafe { !sift_plan_cache_nparts(rel, version, &mut ps) } {
        let mut ents = ptr::null_mut();
        let mut nents: c_int = 0;
        let mut eb = SiftErrBuf::zeroed();
        let st =
            unsafe { sift_f2s3_cost_count_parts_try(rel, &mut ents, &mut nents, &mut ps, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if nents > 0 && !ents.is_null() {
            for e in unsafe { opt_slice(ents, nents as usize) } {
                let l1 = if (e.flags & SIFT_PARTENTRY_L1_COUNT_BIT) != 0 {
                    u64::from(e.flags >> SIFT_PARTENTRY_L1_SHIFT)
                } else {
                    0
                };
                let uncomp = u64::from(e.l0_count) + l1;
                ps.nparts += u64::from(e.nparts);
                ps.uncompacted += uncomp.min(u64::from(e.nparts));
                let has_tail = if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
                    partentry_disk_tail_blk(e) != INVALID_BLOCK_NUMBER
                } else {
                    e.l0_slab_blk != INVALID_BLOCK_NUMBER
                };
                if has_tail {
                    ps.tails += 1;
                }
            }
        }
        if !ents.is_null() {
            unsafe { pg_free(ents.cast()) };
        }
    }
    let stats = CostPartStats {
        nparts: ps.nparts,
        uncompacted: ps.uncompacted,
        tails: ps.tails,
    };
    COST_PART_CACHE.with(|c| {
        c.borrow_mut()
            .put(loc.spc_oid, loc.db_oid, loc.rel_number, version, stats)
    });
    Ok(stats)
}

/// # Safety
/// Caller upholds PostgreSQL `amcostestimate` C-ABI invariants.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_amcostestimate(
    root: *mut c_void,
    path: *mut c_void,
    loop_count: f64,
    index_startup_cost: *mut f64,
    index_total_cost: *mut f64,
    index_selectivity: *mut f64,
    index_correlation: *mut f64,
    index_pages: *mut f64,
) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            run_ffi(eb, || {
                let mut ceb = SiftErrBuf::zeroed();
                let mut inp = CAmCostPgInput::default();
                let mut in_arg: CScatteredInArg = zeroed();
                let mut rel = ptr::null_mut();
                let st = sift_f2s3_cost_gather_try(
                    root,
                    path,
                    &mut inp,
                    &mut in_arg,
                    &mut rel,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let cres = (|| -> Result<(), sift_host::SiftError> {
                    let rows = ((inp.total_rows as f64) - (inp.total_dead as f64)).max(1.0);
                    let ps = cost_part_count(rel, inp.locator, inp.manifest_version)?;
                    let total_granules = (rows / SIFT_COST_GRANULE_ROWS).ceil().max(1.0);
                    let (parts_surv, total_units) = estimate_parts_surv(
                        rows,
                        inp.f_time,
                        ps.nparts,
                        ps.uncompacted,
                        ps.tails,
                        inp.has_epoch,
                    );
                    sift_f2s3_cost_visit();
                    let mut f_mark = inp.f_mark;
                    if inp.nkey > 0 && in_arg.has_in && !in_arg.has_eq {
                        let mut max_runs = in_arg.max_nonconst_runs;
                        let nl = usize::try_from(in_arg.nlists).unwrap_or(0).min(8);
                        for li in 0..nl {
                            let off = in_arg.list_offs[li] as usize;
                            let len = in_arg.list_lens[li] as usize;
                            let runs = if in_arg.has_range
                                && in_arg.max_i64 > in_arg.min_i64
                                && off + len <= in_arg.list_vals.len()
                            {
                                let mut buf = in_arg.list_vals[off..off + len].to_vec();
                                const_in_runs(
                                    &mut buf,
                                    in_arg.min_i64,
                                    in_arg.max_i64,
                                    parts_surv,
                                    total_granules,
                                )
                            } else {
                                len as f64
                            };
                            if runs > max_runs {
                                max_runs = runs;
                            }
                        }
                        f_mark =
                            scattered_in_mark_bound(f_mark, max_runs, parts_surv, total_granules);
                    }
                    let mut cp = AmCostParams {
                        seq_page_cost: inp.seq_page_cost,
                        random_page_cost: inp.random_page_cost,
                        shared_buffers: inp.shared_buffers,
                        cpu_operator_cost: inp.cpu_operator_cost,
                        cpu_index_tuple_cost: inp.cpu_index_tuple_cost,
                        block_size: 8192.0,
                        rows,
                        total_bytes: (inp.total_bytes as f64).max(1.0),
                        total_granules,
                        parts_surv,
                        total_units,
                        nparts: ps.nparts as f64,
                        f_time: inp.f_time,
                        f_mark,
                        sel: inp.sel,
                        lead_sel: inp.lead_sel,
                        filt_ops: inp.filt_ops,
                        in_lists_cost: inp.in_lists_cost,
                        loop_count,
                        io_reuse: 1.0,
                        n_filt: inp.n_filt,
                        n_rest: inp.n_rest,
                        index_ncols: inp.index_ncols,
                        index_only: inp.index_only,
                        has_pathkeys: inp.has_pathkeys,
                        pad: [0; 2],
                    };
                    let mut out: AmCostOut = compute_am_cost(&cp);
                    if loop_count > 1.0 {
                        let pages = (out.bytes_read / 8192.0).max(1.0);
                        let fetched = sift_f2s3_cost_pages_fetched(
                            root,
                            path,
                            pages * loop_count,
                            inp.index_pages.max(1.0),
                        );
                        cp.io_reuse = cost_clamp(fetched / (pages * loop_count), 0.02, 1.0);
                        out = compute_am_cost(&cp);
                    }
                    *index_startup_cost = out.startup;
                    *index_total_cost = out.total;
                    *index_selectivity = inp.sel;
                    *index_correlation = if inp.has_pathkeys && inp.has_sortopfamily {
                        inp.lead_corr
                    } else {
                        0.0
                    };
                    *index_pages = inp.index_pages.max(1.0);
                    if inp.lookups > 0 {
                        let share = ((inp.n_clauses.max(1) as f64)
                            / (inp.index_ncols.max(1) as f64))
                            .min(1.0);
                        let plan = point_cost_plan(rows, inp.sel, inp.lookups, share, *index_pages);
                        let io_reuse = if loop_count > 1.0 {
                            let fetched = sift_f2s3_cost_pages_fetched(
                                root,
                                path,
                                plan.read * loop_count,
                                inp.index_pages.max(1.0),
                            );
                            cost_clamp(fetched / (plan.read * loop_count), 0.02, 1.0)
                        } else {
                            1.0
                        };
                        let (st_c, tot_c) = point_cost_finish(
                            &plan,
                            io_reuse,
                            inp.random_page_cost,
                            inp.cpu_operator_cost,
                        );
                        *index_startup_cost = st_c;
                        *index_total_cost = tot_c;
                        *index_pages = plan.out_pages;
                    }
                    Ok(())
                })();
                sift_f2s3_cost_finish_close(rel);
                cres
            })
        });
    }
}

/// # Safety
/// `d` must point to a valid `SiftColDef`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_integer_leaf(d: *const c_void) -> bool {
    let mut col_type = 0u8;
    let mut path_empty = false;
    let mut lane = 0u8;
    let mut kind = 0u8;
    let mut flags = 0u16;
    // SAFETY: reads fields from `SiftColDef`.
    unsafe {
        sift_f2s3_cost_def_fields(
            d,
            &mut col_type,
            &mut path_empty,
            &mut lane,
            &mut kind,
            &mut flags,
        )
    };
    is_integer_leaf(col_type, path_empty, lane, kind, flags)
}

/// # Safety
/// `index` must be a valid open PostgreSQL index `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_native_order_matches(index: *mut c_void) -> bool {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(index, false, |out, eb| {
            run_ffi(eb, || {
                let mut cols: [NativeOrderCol; 3] = [zeroed(); 3];
                let mut nk: c_int = 0;
                let mut elig = false;
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_cost_native_order_cols_try(
                    index,
                    cols.as_mut_ptr(),
                    &mut nk,
                    &mut elig,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let n = usize::try_from(nk).unwrap_or(0).min(cols.len());
                *out = elig && native_order_cols_match(&cols[..n]);
                Ok(())
            })
        })
    }
}
