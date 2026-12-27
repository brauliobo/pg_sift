//! Format 2 `key_order = 'auto'` sampling and resolution
//! (replaces `src/host_pg/f2_root_pg_order.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::collections::HashSet;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::storage::common::{err_from_buf, pg_rs_call, pg_rs_call_out};
use crate::f2::storage::source_root::{
    F2RsAutoCandSummaryC, sift_f2rs_auto_order_pick, sift_f2rs_ends_in_id,
    sift_f2rs_sample_range_blocks,
};
use crate::guard::run_ffi;

const F2_AUTO_SAMPLE: u32 = 4096;
const F2_AUTO_MIN_SAMPLE: u32 = 64;
use crate::f2::storage::abi::consts::SIFT_META_FLAG_AUTO_PENDING;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColSampleRow {
    pub tuple: *mut c_void,
    pub range: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColSample {
    pub pages: u32,
    pub page_budget: u32,
    pub tuples: f64,
    pub capacity: c_int,
    pub nranges: c_int,
    pub nrows: c_int,
    pub rows: *mut CSiftColSampleRow,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CAutoCandInfo {
    hatt: i16,
    is_time: bool,
    is_fk: bool,
    is_unique: bool,
    name: [u8; 68],
}

impl Default for CAutoCandInfo {
    fn default() -> Self {
        Self {
            hatt: 0,
            is_time: false,
            is_fk: false,
            is_unique: false,
            name: [0u8; 68],
        }
    }
}

pub type SampleVisitFn = unsafe extern "C" fn(*mut c_void, c_int, *mut c_void) -> bool;

use super::prims::{
    sift_f2s3_order_auto_prelude_try, sift_f2s3_order_cands_try, sift_f2s3_order_collect_try,
    sift_f2s3_order_sample_vals_try, sift_f2s3_order_scan_ctx_try, sift_f2s3_order_set_picked_try,
    sift_f2s3_order_visit_range_try, sift_f2s3_order_visit_stored_try,
};

/// # Safety
/// `heap`, `sample`, and `visit` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_sample_visit(
    heap: *mut HostRel,
    sample: *const CSiftColSample,
    visit: SampleVisitFn,
    arg: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(heap, |eb| {
            run_ffi(eb, || {
                let s = &*sample;
                let mut ceb = SiftErrBuf::zeroed();
                if !s.rows.is_null() {
                    let st = sift_f2s3_order_visit_stored_try(heap, sample, visit, arg, &mut ceb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    return Ok(());
                }
                let mut snap = ptr::null_mut();
                let mut slot = ptr::null_mut();
                let st = sift_f2s3_order_scan_ctx_try(heap, true, &mut snap, &mut slot, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let rres = (|| -> Result<(), SiftError> {
                    let ranges = s.nranges;
                    let mut seen: c_int = 0;
                    let quota = if ranges > 0 {
                        (s.capacity + ranges - 1) / ranges
                    } else {
                        0
                    };
                    for i in 0..ranges {
                        if seen >= s.capacity {
                            break;
                        }
                        let mut start = 0u32;
                        let mut len = 0u32;
                        sift_f2rs_sample_range_blocks(
                            i as u32,
                            ranges as u32,
                            s.pages,
                            s.page_budget,
                            s.capacity as u32,
                            s.tuples,
                            &mut start,
                            &mut len,
                        );
                        let limit = s.capacity.min(seen + quota);
                        let st = sift_f2s3_order_visit_range_try(
                            heap,
                            snap.cast(),
                            slot,
                            start,
                            len,
                            i,
                            limit,
                            &mut seen,
                            visit,
                            arg,
                            &mut ceb,
                        );
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &ceb));
                        }
                    }
                    Ok(())
                })();
                let _ = sift_f2s3_order_scan_ctx_try(heap, false, &mut snap, &mut slot, &mut ceb);
                rres
            })
        });
    }
}

/// # Safety
/// `heap` and `sample` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_sample_collect(
    heap: *mut HostRel,
    sample: *mut CSiftColSample,
    budget: usize,
) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(heap, |eb| {
            sift_f2s3_order_collect_try(heap, sample, budget, eb)
        });
    }
}

/// # Safety
/// `heap`, `index`, and `sample` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_resolve_auto(
    heap: *mut HostRel,
    index: *mut HostRel,
    sample: *const CSiftColSample,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, 0u32, |out, eb| {
            run_ffi(eb, || {
                let mut ceb = SiftErrBuf::zeroed();
                let mut need_sample = false;
                let mut paths_pending = false;
                let st = sift_f2s3_order_auto_prelude_try(
                    heap,
                    index,
                    sample,
                    &mut need_sample,
                    &mut paths_pending,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let mut deferred = false;
                if need_sample {
                    let mut cands = [CAutoCandInfo::default(); 32];
                    let mut nc: c_int = 0;
                    let st = sift_f2s3_order_cands_try(
                        heap,
                        index,
                        cands.as_mut_ptr(),
                        cands.len() as c_int,
                        &mut nc,
                        &mut ceb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    let ncu = usize::try_from(nc).unwrap_or(0);
                    let rows = u32::try_from((*sample).nrows)
                        .unwrap_or(0)
                        .min(F2_AUTO_SAMPLE);
                    let mut sum = Vec::with_capacity(ncu);
                    if ncu > 0 && rows > 0 {
                        let hatts: Vec<i16> = cands[..ncu].iter().map(|c| c.hatt).collect();
                        let total = (rows as usize) * ncu;
                        let mut vals = vec![0i64; total];
                        let mut nulls = vec![true; total];
                        let st = sift_f2s3_order_sample_vals_try(
                            heap,
                            sample,
                            hatts.as_ptr(),
                            nc,
                            rows,
                            vals.as_mut_ptr(),
                            nulls.as_mut_ptr(),
                            &mut ceb,
                        );
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &ceb));
                        }
                        for (ci, c) in cands[..ncu].iter().enumerate() {
                            let mut seen = HashSet::new();
                            let mut nn = 0u32;
                            for r in 0..(rows as usize) {
                                let idx = r * ncu + ci;
                                if !nulls[idx] {
                                    nn += 1;
                                    seen.insert(vals[idx]);
                                }
                            }
                            let name_ptr = c.name.as_ptr().cast::<c_char>();
                            let is_entity = c.is_fk || sift_f2rs_ends_in_id(name_ptr);
                            sum.push(F2RsAutoCandSummaryC {
                                hatt: c.hatt,
                                is_time: c.is_time,
                                is_entity,
                                is_fk: c.is_fk,
                                is_unique: c.is_unique,
                                nn,
                                ndv: seen.len() as u32,
                            });
                        }
                    } else {
                        for c in &cands[..ncu] {
                            let name_ptr = c.name.as_ptr().cast::<c_char>();
                            let is_entity = c.is_fk || sift_f2rs_ends_in_id(name_ptr);
                            sum.push(F2RsAutoCandSummaryC {
                                hatt: c.hatt,
                                is_time: c.is_time,
                                is_entity,
                                is_fk: c.is_fk,
                                is_unique: c.is_unique,
                                nn: 0,
                                ndv: 0,
                            });
                        }
                    }
                    let catalog_only = rows < F2_AUTO_MIN_SAMPLE;
                    let mut ent = -1i32;
                    let mut tm = -1i32;
                    sift_f2rs_auto_order_pick(&sum, rows, catalog_only, &mut ent, &mut tm);
                    if catalog_only && (ent < 0 || tm < 0) {
                        deferred = true;
                    } else if ent >= 0 || tm >= 0 {
                        let e_hatt = if ent >= 0 {
                            cands[ent as usize].hatt
                        } else {
                            0
                        };
                        let t_hatt = if tm >= 0 { cands[tm as usize].hatt } else { 0 };
                        let st =
                            sift_f2s3_order_set_picked_try(heap, index, e_hatt, t_hatt, &mut ceb);
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &ceb));
                        }
                    }
                }
                let _ = CStr::from_bytes_with_nul;
                *out = if deferred || paths_pending {
                    SIFT_META_FLAG_AUTO_PENDING
                } else {
                    0
                };
                Ok(())
            })
        })
    }
}
