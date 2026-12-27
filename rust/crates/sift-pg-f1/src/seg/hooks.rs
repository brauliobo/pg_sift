use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::abi::consts::ACCESS_SHARE_LOCK;

use crate::seg::SiftColSegmentC;

pub(crate) use crate::core::chunk_dec::sift_rs_cchunk_decode as sift_r3_cchunk_decode;
pub(crate) use crate::core::unit_read::sift_rs_cunit_chunk as sift_r3_cunit_chunk;
pub(crate) use crate::ks::run::{
    sift_rs_ks_close as sift_r3_keystore_close, sift_rs_ks_string as sift_r3_keystore_string,
};
pub(crate) use crate::seg::core_exports::sift_rs_cseg_unit as sift_r3_cseg_unit;
pub(crate) use crate::seg::core_exports::sift_rs_cseg_unit_fill as sift_r3_cseg_unit_fill;
pub(crate) use crate::seg::core_exports::sift_rs_cseg_unit_head as sift_r3_cseg_unit_head;
pub(crate) use crate::seg::core_exports::sift_rs_seg_read as sift_r3_seg_read;
pub(crate) use crate::seg::core_exports::sift_rs_seg_read_stream as sift_r3_seg_read_stream;
pub(crate) use crate::seg::core_exports::sift_rs_unit_dirty as sift_r3_unit_dirty;
pub(crate) use crate::seg::dict_exports::{
    sift_rs_cseg_dict as sift_r3_cseg_dict, sift_rs_cseg_dict_get as sift_r3_cseg_dict_get,
    sift_rs_seg_dict_look as sift_r3_seg_dict_look,
};
pub(crate) use crate::seg::gorder::core_exports::sift_rs_cseg_gorder_chunk as sift_r3_cseg_gorder_chunk;
pub(crate) use crate::seg::gorder::core_exports::sift_rs_cseg_gorder_ngroups as sift_r3_cseg_gorder_ngroups;
pub(crate) use crate::seg::gorder::core_exports::sift_rs_cseg_gorder_range as sift_r3_cseg_gorder_range;
pub(crate) use crate::seg::gorder::core_exports::sift_rs_cseg_gorder_slot as sift_r3_cseg_gorder_slot;
pub(crate) use crate::seg::gorder::core_exports::sift_rs_seg_gord_grp_read as sift_r3_seg_gord_grp_read;
pub(crate) use crate::seg::gorder::core_exports::sift_rs_seg_gord_probe_ok as sift_r3_seg_gord_probe_ok;
pub(crate) use crate::seg::gorder::scan::sift_rs_seg_gord_addrs as sift_r3_seg_gord_addrs;
pub(crate) use crate::seg::gorder::scan::sift_rs_seg_gord_seek as sift_r3_seg_gord_seek;
pub(crate) use crate::seg::pagg::{
    sift_rs_cseg_agg as sift_r3_cseg_agg, sift_rs_cseg_cube as sift_r3_cseg_cube,
    sift_rs_cseg_ecube as sift_r3_cseg_ecube, sift_rs_cseg_xcube as sift_r3_cseg_xcube,
    sift_rs_seg_pagg_header as sift_r3_seg_pagg_header,
    sift_rs_seg_unit_blob as sift_r3_seg_unit_blob,
};
pub(crate) use crate::seg::pagg_super_exports::{
    sift_rs_cseg_super_agg as sift_r3_cseg_super_agg,
    sift_rs_cseg_super_range as sift_r3_cseg_super_range,
    sift_rs_cseg_unit_pagemasks as sift_r3_cseg_unit_pagemasks,
};
pub(crate) use crate::seg::points::{
    sift_rs_seg_point_list_count as sift_r3_seg_point_list_count,
    sift_rs_seg_point_list_read as sift_r3_seg_point_list_read,
    sift_rs_seg_tid_slot_read as sift_r3_seg_tid_slot_read,
};
pub(crate) use crate::seg::points_read::sift_rs_seg_points_read as sift_r3_seg_points_read;

/// Typed alias for `sift_r3_f1bm_colz_decompress`.
///
/// # Safety
/// Caller upholds `sift_r3_f1bm_colz_decompress` invariants.
#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_colz_decompress(
    alg: u8,
    what: *const c_char,
    src: *const u8,
    slen: usize,
    dst: *mut u8,
    dlen: usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_f1bm_colz_decompress(alg, what, src, slen, dst, dlen, ok_out, err) }
}

unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub static mut sift_test_seg_flip_at: u64;
    #[cfg(feature = "testing")]
    pub static mut sift_cseg_dict_blocks: u64;
    #[cfg(feature = "testing")]
    pub static mut sift_col_gorder_decoded: i64;

    pub fn sift_r3_seg_note_corrupt_rel(seg: *const SiftColSegmentC);
}

pub(crate) use crate::leaf::segment_callbacks::{
    sift_r3_colk_zone_notnull, sift_r3_colk_zone_range, sift_r3_colk_zone_set,
    sift_r3_f1bm_colz_decompress, sift_r3_live_audit, sift_r3_live_corrupt_report,
    sift_r3_live_repair, sift_r3_make_stringinfo, sift_r3_sr_point,
};

/// Preserves `SIFT_DAMAGE_INDEX(seg->index, ...)` quarantine semantics when a
/// segment operation returns `ErrCorruptIndex`.
///
/// # Safety
/// `seg` must be null or a valid `SiftColSegment` pointer.
#[inline]
pub(crate) unsafe fn seg_direct_status(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    st: SiftStatus,
) -> SiftStatus {
    if st == SiftStatus::ErrCorruptIndex {
        // SAFETY: `seg` is null or valid `SiftColSegment`; sets `sift_ffi_top->rel` if unset.
        unsafe { sift_r3_seg_note_corrupt_rel(seg) };
    }
    st
}

pub(crate) use crate::seg::core::sift_cseg_unit_of_sb as sift_r3_cseg_unit_of_sb;

/// # Safety
/// Caller upholds `sift_rs_ks_open_epoch` pointer contracts.
#[inline]
pub unsafe fn sift_r3_keystore_open_epoch(
    oid: u32,
    epoch: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards validated out/err pointers directly to Rust keystore opener.
    unsafe {
        crate::ks::run::sift_rs_ks_open_epoch(oid, ACCESS_SHARE_LOCK, u64::from(epoch), out, err)
    }
}

/// # Safety
/// Caller upholds `seg`, `fan`, `count`, `keyed`, and `err` pointer contracts.
#[inline]
pub unsafe fn sift_r3_cseg_super_meta(
    seg: *mut SiftColSegmentC,
    fan: &mut u32,
    count: &mut u32,
    keyed: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use super::pagg_super_exports::{
        sift_rs_cseg_super_count, sift_rs_cseg_super_fan, sift_rs_cseg_super_keyed,
    };
    // SAFETY: caller guarantees valid `seg` and non-null output pointers.
    unsafe {
        crate::try_status!(sift_rs_cseg_super_fan(seg, fan, err));
        if *fan == 0 {
            *count = 0;
            *keyed = false;
            return SiftStatus::Ok;
        }
        crate::guard::run_ffi(err, || {
            sift_rs_cseg_super_count(seg, count)?;
            sift_rs_cseg_super_keyed(seg, keyed)
        })
    }
}

/// # Safety
/// Caller upholds `seg`, `len`, `out`, and `err` pointer contracts.
#[inline]
pub unsafe fn sift_r3_cseg_super_blob(
    seg: *mut SiftColSegmentC,
    k: u32,
    which: c_int,
    len: &mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use super::pagg_super_exports::{
        sift_rs_cseg_super_cube, sift_rs_cseg_super_days, sift_rs_cseg_super_extra,
        sift_rs_cseg_super_rollup, sift_rs_cseg_super_sets,
    };
    // SAFETY: caller guarantees valid `seg` and non-null output pointers.
    unsafe {
        match which {
            0 => sift_rs_cseg_super_cube(seg, k, len, out, err),
            1 => sift_rs_cseg_super_extra(seg, k, len, out, err),
            2 => crate::guard::run_ffi(err, || sift_rs_cseg_super_rollup(seg, k, len, out)),
            3 => crate::guard::run_ffi(err, || sift_rs_cseg_super_days(seg, k, len, out)),
            _ => crate::guard::run_ffi(err, || sift_rs_cseg_super_sets(seg, k, len, out)),
        }
    }
}

/// # Safety
/// Caller upholds `seg`, `has_rollup`, `has_sets`, `dset_mask`, and `err` pointer contracts.
#[inline]
pub unsafe fn sift_r3_cseg_super_flags(
    seg: *mut SiftColSegmentC,
    k: u32,
    has_rollup: &mut bool,
    has_sets: &mut bool,
    dset_mask: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use super::pagg_super_exports::{
        sift_rs_cseg_super_dset_mask, sift_rs_cseg_super_has_rollup, sift_rs_cseg_super_has_sets,
    };
    // SAFETY: caller guarantees valid `seg` and non-null output pointers.
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_cseg_super_has_rollup(seg, k, has_rollup)?;
            sift_rs_cseg_super_has_sets(seg, k, has_sets)?;
            sift_rs_cseg_super_dset_mask(seg, k, dset_mask)
        })
    }
}
