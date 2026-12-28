use crate::common::opt_slice;
use crate::guard::opt_slice_mut;
use crate::guard::run_ffi;
use crate::win::frame::with_win_func_flags;
use crate::win::stream_abi::{CSiftWinFrame, CSiftWindowSpec};
use core::ffi::{CStr, c_char, c_int};
use core::slice;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::unnest::plan::{WinOrdItem, par_distinct_direct_slots, sort_win_ord};
use sift_agg_exec::win::frame_math::{
    FrameDesc, spill_compare_fixed_rows, validate_rolling_frame, win_func_kind_by_name,
    win_func_result_oid, win_spec_order_free,
};
use sift_agg_two::cohort::{XdimKeysMatchArgs, remap_coverage_masks, xdim_keys_match};
pub unsafe fn sift_rs_win_func_kind_by_name(name: *const c_char, kind_out: *mut u32) -> bool {
    unsafe {
        if name.is_null() {
            return false;
        }
        let bytes = CStr::from_ptr(name).to_bytes();
        let Some(k) = win_func_kind_by_name(bytes) else {
            return false;
        };
        sift_pg_base::guard::write_opt(kind_out, k);
        true
    }
}
pub fn sift_rs_win_func_result_oid(kind: u32, arg_oid: u32) -> u32 {
    win_func_result_oid(kind, arg_oid)
}
pub unsafe fn sift_rs_win_order_free(spec: *const CSiftWindowSpec) -> bool {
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
    .unwrap_or(false)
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
#[derive(Debug)]
pub struct SiftRsWinSpillCmpFixedArgs {
    pub a: *const u8,
    pub alen: u32,
    pub ak0: u64,
    pub b: *const u8,
    pub blen: u32,
    pub bk0: u64,
    pub n_ord: c_int,
    pub is_float: *const bool,
    pub desc: *const bool,
}
pub unsafe fn sift_rs_win_spill_cmp_fixed(
    SiftRsWinSpillCmpFixedArgs {
        a,
        alen,
        ak0,
        b,
        blen,
        bk0,
        n_ord,
        is_float,
        desc,
    }: SiftRsWinSpillCmpFixedArgs,
) -> c_int {
    if n_ord <= 0 || a.is_null() || b.is_null() || is_float.is_null() || desc.is_null() {
        return i32::from(ak0 > bk0) - i32::from(ak0 < bk0);
    }
    let n = n_ord as usize;
    let (sa, sb, sf, sd) = unsafe {
        (
            slice::from_raw_parts(a, alen as usize),
            slice::from_raw_parts(b, blen as usize),
            slice::from_raw_parts(is_float, n),
            slice::from_raw_parts(desc, n),
        )
    };
    spill_compare_fixed_rows(sa, ak0, sb, bk0, sf, sd)
}
pub unsafe fn sift_rs_topn_sort_win_ord(items: *mut WinOrdItem, n: c_int) -> SiftStatus {
    unsafe {
        run_ffi(core::ptr::null_mut::<SiftErrBuf>(), || {
            sort_win_ord(opt_slice_mut(items, usize::try_from(n).unwrap_or(0)));
            Ok(())
        })
    }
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
#[derive(Debug)]
pub struct SiftRsTwoXdimKeysMatchArgs {
    pub x_mode: u32,
    pub y_mode: u32,
    pub x_nkeys: c_int,
    pub y_nkeys: c_int,
    pub x_null_safe: u32,
    pub y_null_safe: u32,
    pub keeps_fact: bool,
    pub require_plain_attr: bool,
    pub x_kx: *const c_int,
    pub y_kx: *const c_int,
    pub x_fsrc: *const u32,
    pub y_fsrc: *const u32,
    pub x_fatt: *const c_int,
    pub y_fatt: *const c_int,
    pub x_ftype: *const u32,
    pub y_ftype: *const u32,
}
pub unsafe fn sift_rs_two_xdim_keys_match(
    SiftRsTwoXdimKeysMatchArgs {
        x_mode,
        y_mode,
        x_nkeys,
        y_nkeys,
        x_null_safe,
        y_null_safe,
        keeps_fact,
        require_plain_attr,
        x_kx,
        y_kx,
        x_fsrc,
        y_fsrc,
        x_fatt,
        y_fatt,
        x_ftype,
        y_ftype,
    }: SiftRsTwoXdimKeysMatchArgs,
) -> bool {
    if x_nkeys != y_nkeys || x_nkeys < 0 {
        return false;
    }
    let n = x_nkeys as usize;
    if n == 0 {
        return x_mode == y_mode && x_null_safe == y_null_safe;
    }
    if x_kx.is_null()
        || y_kx.is_null()
        || x_fsrc.is_null()
        || y_fsrc.is_null()
        || x_fatt.is_null()
        || y_fatt.is_null()
        || x_ftype.is_null()
        || y_ftype.is_null()
    {
        return false;
    }
    unsafe {
        xdim_keys_match(XdimKeysMatchArgs {
            x_mode,
            y_mode,
            x_null_safe,
            y_null_safe,
            keeps_fact,
            require_plain_attr,
            x_kx: opt_slice(x_kx, n),
            y_kx: opt_slice(y_kx, n),
            x_fsrc: opt_slice(x_fsrc, n),
            y_fsrc: opt_slice(y_fsrc, n),
            x_fatt: opt_slice(x_fatt, n),
            y_fatt: opt_slice(y_fatt, n),
            x_ftype: opt_slice(x_ftype, n),
            y_ftype: opt_slice(y_ftype, n),
        })
    }
}
pub unsafe fn sift_rs_two_remap_cov_masks(
    entries: *mut CSiftTwoGranCov,
    nentries: c_int,
    stream_pos: &[c_int],
    ncohort: c_int,
    nstream: c_int,
    all_mask_out: *mut u32,
    partial_out: *mut bool,
) -> SiftStatus {
    unsafe {
        run_ffi(core::ptr::null_mut::<SiftErrBuf>(), || {
            if nstream <= 0 || nstream > 32 || stream_pos.is_empty() || ncohort <= 0 {
                return Ok(());
            }
            let pos = stream_pos;
            let ents = if entries.is_null() || nentries <= 0 {
                &mut [][..]
            } else {
                slice::from_raw_parts_mut(entries, nentries as usize)
            };
            let mut masks: Vec<u32> = ents.iter().map(|e| e.arm_mask).collect();
            let (all_mask, partial) = remap_coverage_masks(&mut masks, pos, nstream as usize);
            for (ent, m) in ents.iter_mut().zip(masks) {
                ent.arm_mask = m;
            }
            sift_pg_base::guard::write_opt(all_mask_out, all_mask);
            sift_pg_base::guard::write_opt(partial_out, partial);
            Ok(())
        })
    }
}
#[derive(Debug)]
pub struct SiftRsParDistinctDirectSlotsArgs {
    pub lo: i64,
    pub hi: i64,
    pub has_null: bool,
    pub state_cap: u64,
    pub key_head_words: u64,
    pub nsum: u32,
    pub nmm: u32,
    pub direct_n_out: *mut u32,
}
pub unsafe fn sift_rs_par_distinct_direct_slots(
    SiftRsParDistinctDirectSlotsArgs {
        lo,
        hi,
        has_null,
        state_cap,
        key_head_words,
        nsum,
        nmm,
        direct_n_out,
    }: SiftRsParDistinctDirectSlotsArgs,
) -> bool {
    let Some(n) = par_distinct_direct_slots(lo, hi, has_null, state_cap, key_head_words, nsum, nmm)
    else {
        return false;
    };
    unsafe { sift_pg_base::guard::write_opt(direct_n_out, n) };
    true
}
