use crate::win::frame::with_win_func_flags;
use crate::win::stream_abi::{CSiftWinFrame, CSiftWindowSpec};
use core::ffi::{CStr, c_int};
use sift_agg_exec::unnest::plan::{WinOrdItem, sort_win_ord};
use sift_agg_exec::win::frame_math::{
    FrameDesc, spill_compare_fixed_rows, validate_rolling_frame, win_func_kind_by_name, win_func_result_oid,
    win_spec_order_free,
};
use sift_agg_two::cohort::remap_coverage_masks;
pub fn sift_rs_win_func_kind_by_name(name: &CStr) -> Option<u32> {
    win_func_kind_by_name(name.to_bytes())
}
pub fn sift_rs_win_func_result_oid(kind: u32, arg_oid: u32) -> u32 {
    win_func_result_oid(kind, arg_oid)
}
pub fn sift_rs_win_order_free(spec: &CSiftWindowSpec) -> bool {
    unsafe {
        with_win_func_flags(
            spec,
            |fs| fs.range_frame,
            |sp, kinds, ranges| {
                let fr = FrameDesc {
                    mode: sp.frame.mode,
                    start_kind: sp.frame.start_kind,
                    end_kind: sp.frame.end_kind,
                    exclude: sp.frame.exclude,
                    start_off: sp.frame.start_off,
                    end_off: sp.frame.end_off,
                };
                win_spec_order_free(sp.has_frame, fr, kinds, ranges)
            },
        )
    }
}
pub unsafe fn sift_rs_win_validate_rolling_frame(
    fr: *const CSiftWinFrame,
    limit: i32,
    start_out: *mut i32,
    end_out: *mut i32,
) -> bool {
    unsafe {
        if fr.is_null() {
            return false;
        }
        let f = *fr;
        let desc = FrameDesc {
            mode: f.mode,
            start_kind: f.start_kind,
            end_kind: f.end_kind,
            exclude: f.exclude,
            start_off: f.start_off,
            end_off: f.end_off,
        };
        let Some((s, e)) = validate_rolling_frame(desc, limit) else {
            return false;
        };
        sift_pg_base::guard::write_opt(start_out, s);
        sift_pg_base::guard::write_opt(end_out, e);
        true
    }
}
pub unsafe fn sift_rs_win_spill_cmp_fixed(
    a: *const u8,
    alen: u32,
    ak0: u64,
    b: *const u8,
    blen: u32,
    bk0: u64,
    n_ord: c_int,
    is_float: *const bool,
    desc: *const bool,
) -> c_int {
    if n_ord <= 0 || a.is_null() || b.is_null() || is_float.is_null() || desc.is_null() {
        return i32::from(ak0 > bk0) - i32::from(ak0 < bk0);
    }
    let n = n_ord as usize;
    let (sa, sb, sf, sd) = unsafe {
        (
            crate::guard::opt_slice(a, alen as usize),
            crate::guard::opt_slice(b, blen as usize),
            crate::guard::opt_slice(is_float, n),
            crate::guard::opt_slice(desc, n),
        )
    };
    spill_compare_fixed_rows(sa, ak0, sb, bk0, sf, sd)
}
pub fn sift_rs_topn_sort_win_ord(items: &mut [WinOrdItem]) {
    sort_win_ord(items);
}
/// C-ABI mirror of `SiftTwoGranCov` (`src/agg/two/ffi.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoGranCov {
    pub part_gen: u64,
    pub granule: u32,
    pub arm_mask: u32,
    pub whole_granule: bool,
    pub nmonths: u32,
    pub day_lo: *mut i32,
    pub day_hi: *mut i32,
}
const _: () = {
    assert!(core::mem::size_of::<CSiftTwoGranCov>() == 40);
};
pub fn sift_rs_two_remap_cov_masks(
    entries: &mut [CSiftTwoGranCov],
    stream_pos: &[c_int],
    ncohort: c_int,
    nstream: c_int,
) -> Option<(u32, bool)> {
    if nstream <= 0 || nstream > 32 || stream_pos.is_empty() || ncohort <= 0 {
        return None;
    }
    let mut masks: Vec<u32> = entries.iter().map(|e| e.arm_mask).collect();
    let (all_mask, partial) = remap_coverage_masks(&mut masks, stream_pos, nstream as usize);
    for (ent, m) in entries.iter_mut().zip(masks) {
        ent.arm_mask = m;
    }
    Some((all_mask, partial))
}
