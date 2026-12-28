use crate::f2::scope::store::over::core::to_span_bounds as to_span;
use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::state::{alloc_copy_min1, opt_slice};
use core::ffi::c_void;
use core::slice;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::over_exec::{
    SlabBoundsMeetsSpanArgs, collect_added_months, compute_live_dv_sig, count_cached_slab_matches,
    filter_added_granule_members, find_member_run, live_granule_rows, select_key_runs,
    slab_bounds_meets_span, slab_meas_null_code, slab_path_tags_exact, slab_row_in_span,
    span_meets_scaled,
};
pub(crate) unsafe fn sift_rs_f2b_rowset_run_of(
    members: *const i64,
    nrows: u32,
    run_first: &[u32],
    nruns: u32,
    member: i64,
) -> u32 {
    if nruns == 0 || members.is_null() || run_first.is_empty() {
        return u32::MAX;
    }
    let (ms, rf) = unsafe { (opt_slice(members, nrows as usize), run_first) };
    find_member_run(ms, rf, member).unwrap_or(u32::MAX)
}
pub(crate) struct SiftRsF2bKeyRunsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) key_val: &'a0 [i64],
    pub(crate) key_off: *const u32,
    pub(crate) nkeys: u32,
    pub(crate) key_run: &'a1 [u32],
    pub(crate) members: &'a2 [i64],
    pub(crate) run_first: *const u32,
    pub(crate) nruns: u32,
    pub(crate) pair_changed: &'a3 [i64],
    pub(crate) key: i64,
    pub(crate) owns_cb: unsafe fn(*mut c_void, i64, i64, *mut bool, *mut SiftErrBuf) -> SiftStatus,
    pub(crate) owns_arg: *mut c_void,
    pub(crate) runs_out: &'a4 mut *mut u32,
    pub(crate) n_out: *mut u32,
}
pub(crate) unsafe fn sift_rs_f2b_key_runs(
    SiftRsF2bKeyRunsArgs {
        key_val,
        key_off,
        nkeys,
        key_run,
        members,
        run_first,
        nruns,
        pair_changed,
        key,
        owns_cb,
        owns_arg,
        runs_out,
        n_out,
    }: SiftRsF2bKeyRunsArgs<'_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    let runs = unsafe {
        let kv = key_val;
        let ko = if key_off.is_null() || nkeys == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(key_off, (nkeys as usize) + 1)
        };
        let kr = key_run;
        let ms = members;
        let rf = if run_first.is_null() || nruns == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(run_first, (nruns as usize) + 1)
        };
        let pc = pair_changed;
        select_key_runs(kv, ko, kr, ms, rf, pc, key, |m| {
            let mut owns = false;
            let mut eb = SiftErrBuf::default();
            let st = owns_cb(owns_arg, m, key, &mut owns, &mut eb);
            crate::scope::store::status_to_err(st, &eb)?;
            Ok::<_, sift_host::SiftError>(owns)
        })?
    };
    let buf = alloc_copy_min1(&runs)?;
    unsafe {
        *runs_out = buf;
        *n_out = runs.len() as u32;
    }
    Ok(())
}
pub(crate) struct SiftRsF2bAddedMonthsArgs<'a0, 'a1> {
    pub(crate) runs: *const u32,
    pub(crate) nruns_sel: u32,
    pub(crate) run_first: *const u32,
    pub(crate) nruns_total: u32,
    pub(crate) time: *const i64,
    pub(crate) time_null: *const u8,
    pub(crate) nrows: u32,
    pub(crate) months_out: &'a0 mut *mut i32,
    pub(crate) n_out: &'a1 mut u32,
}
pub(crate) unsafe fn sift_rs_f2b_added_months(
    SiftRsF2bAddedMonthsArgs {
        runs,
        nruns_sel,
        run_first,
        nruns_total,
        time,
        time_null,
        nrows,
        months_out,
        n_out,
    }: SiftRsF2bAddedMonthsArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    let months = if time.is_null() || time_null.is_null() || nruns_sel == 0 {
        Vec::new()
    } else {
        unsafe {
            let rs = opt_slice(runs, nruns_sel as usize);
            let rf = slice::from_raw_parts(run_first, (nruns_total as usize) + 1);
            let ts = opt_slice(time, nrows as usize);
            let tn = opt_slice(time_null, nrows as usize);
            collect_added_months(rs, rf, ts, tn)
        }
    };
    let buf = alloc_copy_min1(&months)?;
    *months_out = buf;
    *n_out = months.len() as u32;
    Ok(())
}
pub(crate) unsafe fn sift_rs_f2b_live_granule_rows(
    nrows: u32,
    gone: &[u16],

    live_out: *mut u16,
) -> u32 {
    unsafe {
        let g = gone;
        let live = live_granule_rows(nrows, g);
        sift_pg_base::guard::write_slice(live_out, live.as_ref());
        live.len() as u32
    }
}
pub(crate) fn sift_rs_f2b_span_meets_scaled(
    span: CSiftScopeSpan,
    time_min: i64,
    time_max: i64,
    unit: i64,
) -> bool {
    span_meets_scaled(to_span(span), time_min, time_max, unit)
}
pub(crate) fn sift_rs_f2b_slab_meas_null(is_null: bool, has_tag: bool, tag: u8) -> u8 {
    slab_meas_null_code(is_null, has_tag.then_some(tag))
}
pub(crate) unsafe fn sift_rs_f2b_slab_path_exact(
    tags: *const u8,
    nrows: u32,
    span: CSiftScopeSpan,
    time_unit: i64,
    time_vals: *const i64,
    time_null: *const bool,
) -> bool {
    if tags.is_null() || nrows == 0 {
        return true;
    }
    unsafe {
        let n = nrows as usize;
        let ts = slice::from_raw_parts(tags, n);
        let tv = if time_vals.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(time_vals, n))
        };
        let tn = if time_null.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(time_null, n))
        };
        slab_path_tags_exact(ts, to_span(span), time_unit, tv, tn)
    }
}
pub(crate) unsafe fn sift_rs_f2b_cached_slab_count(
    nrows: u32,
    span: CSiftScopeSpan,
    has_time: bool,
    time_min: i64,
    time_max: i64,
    time: *const i64,
    time_null: *const u8,
) -> u64 {
    let (ts, tn) = unsafe {
        if has_time && nrows > 0 && !time.is_null() && !time_null.is_null() {
            (
                slice::from_raw_parts(time, nrows as usize),
                slice::from_raw_parts(time_null, nrows as usize),
            )
        } else {
            (&[][..], &[][..])
        }
    };
    count_cached_slab_matches(nrows, to_span(span), has_time, time_min, time_max, ts, tn)
}
#[derive(Copy, Clone, Debug, Default)]
pub struct DvSigStampFfi {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub lsn: u64,
    pub count: u64,
    pub pages: u32,
    pub pad: u32,
}
pub(crate) fn sift_rs_f2b_live_dv_sig(stamps: &[DvSigStampFfi]) -> u64 {
    let tuples: Vec<(u64, u64, u64, u64, u32)> = stamps
        .iter()
        .map(|s| (s.part_gen, s.dv_gen, s.lsn, s.count, s.pages))
        .collect();
    compute_live_dv_sig(&tuples)
}
pub(crate) struct SiftRsF2bSlabBoundsMeetsSpanArgs {
    pub(crate) span: CSiftScopeSpan,
    pub(crate) time_leaf: i32,
    pub(crate) time_unit: i64,
    pub(crate) time_col0: i16,
    pub(crate) time_col1: i16,
    pub(crate) l0_flags: u32,
    pub(crate) has_time0_flag: u32,
    pub(crate) has_time1_flag: u32,
    pub(crate) time_min0: i64,
    pub(crate) time_max0: i64,
    pub(crate) time_min1: i64,
    pub(crate) time_max1: i64,
}
pub(crate) fn sift_rs_f2b_slab_bounds_meets_span(
    SiftRsF2bSlabBoundsMeetsSpanArgs {
        span,
        time_leaf,
        time_unit,
        time_col0,
        time_col1,
        l0_flags,
        has_time0_flag,
        has_time1_flag,
        time_min0,
        time_max0,
        time_min1,
        time_max1,
    }: SiftRsF2bSlabBoundsMeetsSpanArgs,
) -> bool {
    slab_bounds_meets_span(SlabBoundsMeetsSpanArgs {
        span: to_span(span),
        time_leaf,
        time_unit,
        time_cols: [time_col0, time_col1],
        l0_flags,
        has_time_flags: [has_time0_flag, has_time1_flag],
        time_min: [time_min0, time_min1],
        time_max: [time_max0, time_max1],
    })
}
pub(crate) fn sift_rs_f2b_slab_row_in_span(
    span: CSiftScopeSpan,
    has_time_leaf: bool,
    time_isnull: bool,
    raw_time: i64,
    time_unit: i64,
) -> bool {
    slab_row_in_span(
        to_span(span),
        has_time_leaf,
        time_isnull,
        raw_time,
        time_unit,
    )
}
pub(crate) struct SiftRsF2bFilterAddedGranuleArgs<'a0, 'a1, 'a2> {
    pub(crate) members: &'a0 [i64],
    pub(crate) member_null: &'a1 [u8],
    pub(crate) excluded: *const u8,
    pub(crate) live: *const u16,
    pub(crate) nrows: u32,
    pub(crate) filter_keys: bool,
    pub(crate) owns_cb:
        Option<unsafe fn(*mut c_void, i64, *mut bool, *mut SiftErrBuf) -> SiftStatus>,
    pub(crate) owns_arg: *mut c_void,
    pub(crate) members_out: *mut i64,
    pub(crate) rows_out: *mut u16,
    pub(crate) n_out: &'a2 mut u32,
}
pub(crate) unsafe fn sift_rs_f2b_filter_added_granule(
    SiftRsF2bFilterAddedGranuleArgs {
        members,
        member_null,
        excluded,
        live,
        nrows,
        filter_keys,
        owns_cb,
        owns_arg,
        members_out,
        rows_out,
        n_out,
    }: SiftRsF2bFilterAddedGranuleArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nr = nrows as usize;
        let (ms, mn, ex, lv) = (
            members,
            member_null,
            if excluded.is_null() {
                None
            } else {
                Some(opt_slice(excluded, nr))
            },
            if live.is_null() {
                None
            } else {
                Some(opt_slice(live, nr))
            },
        );
        let (out_m, out_r) = filter_added_granule_members(ms, mn, ex, lv, filter_keys, |m| {
            if let Some(cb) = owns_cb {
                let mut ok = false;
                let mut eb = SiftErrBuf::default();
                let st = cb(owns_arg, m, &mut ok, &mut eb);
                crate::scope::store::status_to_err(st, &eb)?;
                Ok::<_, sift_host::SiftError>(ok)
            } else {
                Ok(true)
            }
        })?;
        if !out_m.is_empty() {
            sift_pg_base::guard::write_slice(members_out, out_m.as_ref());
            sift_pg_base::guard::write_slice(rows_out, out_r.as_ref());
        }
        *n_out = out_m.len() as u32;
        Ok(())
    }
}
