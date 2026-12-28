use super::maint::*;
use crate::abi::bm::{SIFT_SEG_SCOPE, SiftMemTrackerC, sift_r3_mem_init_sub};
use crate::core::batch::sift_cbatch_create;
use crate::core::unit_read::{sift_cunit_parse, sift_rs_cunit_keys};
use crate::core::{SIFT_COL_UNIT_MAX_ROWS, SIFT_COLZ_OVERFLOW, SiftCUnitViewC, SiftColBatchC};
use crate::seg::core::{
    cseg_close_impl, cseg_live_impl, cseg_unit_impl, cseg_unit_view_impl, unit_dirty_impl,
};
use crate::seg::zone_prune::zone_arrays_impl;
use crate::seg::{SiftColSegmentC, seg_corrupt};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
/* ---------- FFI entrypoints ---------- */
pub unsafe fn sift_rs_cseg_decode_unit(
    seg: *mut SiftColSegmentC,
    u: u32,
    dst: *mut SiftColBatchC,
    want: *const bool,
    freeze: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        decode_unit_impl(DecodeUnitImplArgs {
            seg,
            u,
            dst,
            want,
            rows: ptr::null(),
            m: 0,
            freeze,
            arg,
        })
    }
}
unsafe fn mark_dead_and_check(
    seg: *mut SiftColSegmentC,
    r: &super::SiftColSBRefC,
    dead: &[u64],
) -> Result<(), SiftError> {
    unsafe {
        let sbidx = r.id - (*(*seg).hdr).sb_lo;
        sift_pg_base::host_result!(sift_r3_mark_dirty_clear(
            seg,
            sbidx,
            dead.as_ptr(),
            dead.len() as i32
        ))?;
        crate::pg::error::check_interrupts()
    }
}
unsafe fn walk_live_key_units(
    seg: *mut SiftColSegmentC,
    keys: *const u64,
    n: u32,
    idx: *const c_void,
    mut on_unit: impl FnMut(u32, &[u32], &[u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let cap = (n.min(SIFT_COL_UNIT_MAX_ROWS) as usize).max(1);
        let mut rows = vec![0u32; cap];
        let mut at = vec![0u64; cap];
        let mut live = vec![0u64; crate::seg::net::col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
        let kslice = if n == 0 {
            &[][..]
        } else {
            core::slice::from_raw_parts(keys, n as usize)
        };
        let nsb = (*seg).nsb;
        for u in 0..nsb {
            let mut v = SiftCUnitViewC::default();
            let nl = unit_live_rows(UnitLiveRowsArgs {
                seg,
                u,
                keys: kslice,
                idx,
                rows: rows.as_mut_ptr(),
                at: at.as_mut_ptr(),
                live: live.as_mut_ptr(),
                v: &mut v,
            })?;
            if nl == 0 {
                continue;
            }
            on_unit(u, &rows[..nl as usize], &at[..nl as usize])?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_stale_ovf(
    seg: *mut SiftColSegmentC,
    out: &mut bool,
) -> Result<(), SiftError> {
    let stale = unsafe {
        crate::scope::floor_sample::with_switched_mcxt(c"sift_col stale overflow", |cx| {
            let s = &*seg;
            let live = sift_cbatch_create(cx, s.schema);
            let (ncols, mut stale) = ((*s.schema).ncols as usize, false);
            for u in 0..s.nsb {
                if stale {
                    break;
                }
                let mut decoded = false;
                for c in 0..ncols {
                    if stale {
                        break;
                    }
                    let z = &*zone_arrays_impl(seg, c as i32)?;
                    if !z.any_ovf
                        || (*z.flags.add(u as usize) & SIFT_COLZ_OVERFLOW) == 0
                        || !unit_dirty_impl(seg, u)?
                    {
                        continue;
                    }
                    if !decoded {
                        decode_unit_impl(DecodeUnitImplArgs {
                            seg,
                            u,
                            dst: live,
                            want: ptr::null(),
                            rows: ptr::null(),
                            m: 0,
                            freeze: ptr::null(),
                            arg: ptr::null_mut(),
                        })?;
                        decoded = true;
                    }
                    let col = &*(*live).col.add(c);
                    stale = !vals_have_ovf(col.ovf, col.n);
                }
            }
            Ok(stale)
        })?
    };
    *out = stale;
    Ok(())
}
pub(crate) unsafe fn sift_rs_cseg_reap_overflow(
    seg: *mut SiftColSegmentC,
    dead_fn: *const c_void,
    arg: *mut c_void,
    out: &mut i64,
) -> Result<(), SiftError> {
    let removed = unsafe {
        crate::scope::floor_sample::with_switched_mcxt(c"sift_col reap overflow", |cx| {
            let mut mt = SiftMemTrackerC::default();
            let budget =
                crate::c::sift_host_mem_budget_bytes(sift_alloc::BudgetClass::MaintMem as u8, 1, 1);
            sift_pg_base::host_result!(sift_r3_mem_init_sub(
                &mut mt,
                c"col_orphan_sweep".as_ptr(),
                cx,
                budget
            ))?;
            let s = &*seg;
            let b = sift_cbatch_create(cx, s.schema);
            let ncols = (*s.schema).ncols as usize;
            let mut live = vec![0u64; crate::seg::net::col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
            let mut gone = vec![0u64; SIFT_COL_UNIT_MAX_ROWS as usize];
            let mut removed = 0i64;
            for u in 0..s.nsb {
                let r = &*s.sbdir.add(u as usize);
                let mut flagged = false;
                for c in 0..ncols {
                    let z = &*zone_arrays_impl(seg, c as i32)?;
                    flagged |= z.any_ovf && (*z.flags.add(u as usize) & SIFT_COLZ_OVERFLOW) != 0;
                }
                if !flagged {
                    continue;
                }
                decode_unit_impl(DecodeUnitImplArgs {
                    seg,
                    u,
                    dst: b,
                    want: ptr::null(),
                    rows: ptr::null(),
                    m: 0,
                    freeze: ptr::null(),
                    arg: ptr::null_mut(),
                })?;
                crate::leaf::segment_callbacks::mem_assert_within(&mut mt)?;
                cseg_live_impl(seg, u, live.as_mut_ptr())?;
                let br = &*b;
                let mut j = 0u32;
                let mut nd = 0usize;
                for i in 0..r.nrows {
                    if !bit_test(live.as_ptr(), i) {
                        continue;
                    }
                    if batch_row_ovf(br, j) {
                        let key = *br.keys.add(j as usize);
                        let is_dead = sift_r3_call_dead_cb(dead_fn, arg, key)?;
                        if is_dead {
                            gone[nd] = r.rank_base + u64::from(i);
                            nd += 1;
                        }
                    }
                    j += 1;
                }
                if nd == 0 {
                    continue;
                }
                mark_dead_and_check(seg, r, &gone[..nd])?;
                removed += nd as i64;
            }
            cseg_close_impl(seg)?;
            Ok(removed)
        })?
    };
    *out = removed;
    let _ = SIFT_BUDGET_MAINT_MEM;
    Ok(())
}
pub unsafe fn sift_rs_cseg_bulkdelete(
    seg: *mut SiftColSegmentC,
    cb: *const c_void,
    cbstate: *mut c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    out: *mut i64,
) -> Result<(), SiftError> {
    unsafe {
        let s = &*seg;
        let scope = (s.entry.flags & SIFT_SEG_SCOPE) != 0;
        let mut dead = vec![0u64; SIFT_COL_UNIT_MAX_ROWS as usize];
        let mut keys = vec![0u64; SIFT_COL_UNIT_MAX_ROWS as usize];
        let mut live = vec![0u64; crate::seg::net::col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
        let (mut removed, mut kept_tuples) = (0i64, 0i64);
        for u in 0..s.nsb {
            let r = &*s.sbdir.add(u as usize);
            let mut len = 0u32;
            let rec = cseg_unit_impl(seg, u, &mut len)?;
            let mut v = SiftCUnitViewC::default();
            if !sift_cunit_parse(rec, len, s.schema, &mut v) || v.nrows != r.nrows {
                return Err(seg_corrupt(format!(
                    "Unit {u} (SB {}) does not parse.",
                    r.id
                )));
            }
            host_result!(sift_rs_cunit_keys(&v, r.id, keys.as_mut_ptr()))?;
            cseg_live_impl(seg, u, live.as_mut_ptr())?;
            let mut nd = 0usize;
            for i in 0..r.nrows {
                if ((live[(i / 64) as usize] >> (i % 64)) & 1) == 0 {
                    continue;
                }
                let is_dead = sift_r3_call_dead_cb(cb, cbstate, keys[i as usize])?;
                if is_dead {
                    dead[nd] = r.rank_base + u64::from(i);
                    nd += 1;
                } else if !scope {
                    kept_tuples += 1;
                }
            }
            if nd == 0 {
                continue;
            }
            mark_dead_and_check(seg, r, &dead[..nd])?;
            removed += nd as i64;
        }
        cseg_close_impl(seg)?;
        sift_r3_bulkdelete_stats_add(stats.cast(), kept_tuples, if scope { 0 } else { removed });
        *out = removed;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_clear_rows(
    seg: *mut SiftColSegmentC,
    u: u32,
    rows: *const u32,
    n: u32,
    out: &mut i64,
) -> Result<(), SiftError> {
    unsafe {
        let s = &*seg;
        let r = &*s.sbdir.add(u as usize);
        let mut live = vec![0u64; crate::seg::net::col_nwords(r.nrows).max(8)];
        let mut dead: Vec<u64> = Vec::with_capacity(n as usize);
        cseg_live_impl(seg, u, live.as_mut_ptr())?;
        for &row in sift_pg_base::guard::opt_slice(rows, n as usize) {
            if ((live[(row / 64) as usize] >> (row % 64)) & 1) != 0 {
                dead.push(r.rank_base + u64::from(row));
            }
        }
        if !dead.is_empty() {
            let sbidx = r.id - (*s.hdr).sb_lo;
            sift_pg_base::host_result!(sift_r3_mark_dirty_clear(
                seg,
                sbidx,
                dead.as_ptr(),
                dead.len() as i32
            ))?;
        }
        *out = dead.len() as i64;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_row_keys(
    seg: *mut SiftColSegmentC,
    u: u32,
    rows: *const u32,
    nrows: u32,
    out: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let mut v = SiftCUnitViewC::default();
        if !cseg_unit_view_impl(seg, u, &mut v)? {
            let id = (*(*seg).sbdir.add(u as usize)).id;
            return Err(seg_corrupt(format!("Unit {u} (SB {id}) does not parse.")));
        }
        let sb = if v.keyed {
            0
        } else {
            (*(*seg).sbdir.add(u as usize)).id
        };
        host_result!(sift_r3_cunit_row_keys(&v, sb, rows, nrows, out))
    }
}
pub unsafe fn sift_rs_cseg_find_live(
    seg: *mut SiftColSegmentC,
    keys: *const u64,
    n: u32,
    idx: *const c_void,
    fn_ptr: *const c_void,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            walk_live_key_units(seg, keys, n, idx, |u, rows, at| {
                sift_r3_call_found_cb(
                    fn_ptr,
                    u,
                    rows.as_ptr(),
                    at.as_ptr(),
                    rows.len() as u32,
                    arg,
                )?;
                sift_pg_base::pg::check_interrupts()
            })
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_cseg_clear_keys(
    seg: *mut SiftColSegmentC,
    keys: *const u64,
    n: u32,
    out: &mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cap = (n.min(SIFT_COL_UNIT_MAX_ROWS) as usize).max(1);
        let mut dead = vec![0u64; cap];
        let (s, mut removed) = (&*seg, 0i64);
        walk_live_key_units(seg, keys, n, ptr::null(), |u, rows, _at| {
            let r = &*s.sbdir.add(u as usize);
            for (i, &row) in rows.iter().enumerate() {
                dead[i] = r.rank_base + u64::from(row);
            }
            mark_dead_and_check(seg, r, &dead[..rows.len()])?;
            removed += rows.len() as i64;
            Ok(())
        })?;
        cseg_close_impl(seg)?;
        *out = removed;
        Ok(())
    }
}
