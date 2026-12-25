//! PG host hook `extern "C"` declarations and direct Rust re-exports for `r3_f1_bm_ffi::seg`.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

const ACCESS_SHARE_LOCK: c_int = 1;

use crate::r3_f1_bm_ffi::seg::{SiftColSegmentC, SiftLiveAuditC, SiftLiveUnitC};

pub use crate::flip2_f1::chunk_dec::sift_rs_cchunk_decode as sift_r3_cchunk_decode;
pub use crate::flip2_f1::unit_read::sift_rs_cunit_chunk as sift_r3_cunit_chunk;
pub use crate::r3_f1_bm_ffi::seg::dict_ffi::{
    sift_rs_cseg_dict as sift_r3_cseg_dict, sift_rs_cseg_dict_get as sift_r3_cseg_dict_get,
    sift_rs_seg_dict_look as sift_r3_seg_dict_look,
};
pub use crate::r3_f1_bm_ffi::seg::gorder_core_ffi::{
    sift_rs_cseg_gorder_chunk as sift_r3_cseg_gorder_chunk,
    sift_rs_cseg_gorder_group_at as sift_r3_cseg_gorder_group_at,
    sift_rs_cseg_gorder_ngroups as sift_r3_cseg_gorder_ngroups,
    sift_rs_cseg_gorder_range as sift_r3_cseg_gorder_range,
    sift_rs_cseg_gorder_slot as sift_r3_cseg_gorder_slot,
    sift_rs_seg_gord_grp_read as sift_r3_seg_gord_grp_read,
    sift_rs_seg_gord_probe_ok as sift_r3_seg_gord_probe_ok,
};
pub use crate::r3_f1_bm_ffi::seg::gorder_scan::{
    sift_rs_seg_gord_addrs as sift_r3_seg_gord_addrs,
    sift_rs_seg_gord_seek as sift_r3_seg_gord_seek,
};
pub use crate::r3_f1_bm_ffi::seg::pagg::{
    sift_rs_cseg_agg as sift_r3_cseg_agg, sift_rs_cseg_cube as sift_r3_cseg_cube,
    sift_rs_cseg_ecube as sift_r3_cseg_ecube, sift_rs_cseg_xcube as sift_r3_cseg_xcube,
    sift_rs_seg_pagg_header as sift_r3_seg_pagg_header,
    sift_rs_seg_unit_blob as sift_r3_seg_unit_blob,
};
pub use crate::r3_f1_bm_ffi::seg::pagg_super_ffi::{
    sift_rs_cseg_super_agg as sift_r3_cseg_super_agg,
    sift_rs_cseg_super_range as sift_r3_cseg_super_range,
    sift_rs_cseg_unit_pagemasks as sift_r3_cseg_unit_pagemasks,
};
pub use crate::r3_f1_bm_ffi::seg::points::{
    sift_rs_seg_point_list_count as sift_r3_seg_point_list_count,
    sift_rs_seg_point_list_read as sift_r3_seg_point_list_read,
    sift_rs_seg_tid_slot_read as sift_r3_seg_tid_slot_read,
};
pub use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{
    sift_rs_cseg_live as sift_r3_cseg_live, sift_rs_cseg_unit as sift_r3_cseg_unit,
    sift_rs_cseg_unit_fill as sift_r3_cseg_unit_fill,
    sift_rs_cseg_unit_head as sift_r3_cseg_unit_head, sift_rs_seg_read as sift_r3_seg_read,
    sift_rs_seg_read_stream as sift_r3_seg_read_stream, sift_rs_unit_dirty as sift_r3_unit_dirty,
};
pub use crate::r3_f1_bm_ffi::seg::seg_points_read::sift_rs_seg_points_read as sift_r3_seg_points_read;
pub use crate::r3_f1_ct_ffi::ks_run::{
    sift_rs_ks_close as sift_r3_keystore_close, sift_rs_ks_string as sift_r3_keystore_string,
};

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

    pub fn sift_r3_sr_point(seg: *mut SiftColSegmentC);
    pub fn sift_r3_seg_note_corrupt_rel(seg: *const SiftColSegmentC);
    pub fn sift_r3_f1bm_colz_decompress(
        alg: u8,
        what: *const c_char,
        src: *const u8,
        slen: usize,
        dst: *mut u8,
        dlen: usize,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_live_audit(
        seg: *mut SiftColSegmentC,
        units: *const SiftLiveUnitC,
        nunits: u32,
        a: *mut SiftLiveAuditC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_live_repair(
        seg: *mut SiftColSegmentC,
        units: *const SiftLiveUnitC,
        nunits: u32,
        a: *mut SiftLiveAuditC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_live_corrupt_report(
        seg: *mut SiftColSegmentC,
        detail: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_colk_zone_range(
        min: *const i64,
        max: *const i64,
        n: u32,
        lo: i64,
        hi: i64,
        out: *mut u64,
    );
    pub fn sift_r3_colk_zone_notnull(nnull: *const u32, nvals: *const u32, n: u32, keep: *mut u64);
    pub fn sift_r3_colk_zone_set(set: *const [u64; 4], n: u32, fold: *const u64, keep: *mut u64);
    pub fn sift_r3_make_stringinfo(
        out: *mut *mut crate::am_table_ffi::f1_gorder::StringInfoDataC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Preserves `SIFT_DAMAGE_INDEX(seg->index, ...)` quarantine semantics when a
/// direct Rust call into `r3_f1_bm_ffi::seg` returns `ErrCorruptIndex`.
///
/// # Safety
/// `seg` must be null or a valid `SiftColSegment` pointer.
#[inline]
pub(crate) unsafe fn seg_direct_status(seg: *const c_void, st: SiftStatus) -> SiftStatus {
    if st == SiftStatus::ErrCorruptIndex {
        // SAFETY: `seg` is null or valid `SiftColSegment`; sets `sift_ffi_top->rel` if unset.
        unsafe { sift_r3_seg_note_corrupt_rel(seg.cast()) };
    }
    st
}

/// Direct Rust call replacing former `seg/pg_hooks.c` bounce.
///
/// # Safety
/// `seg` must be a valid `SiftColSegment` pointer.
#[inline]
pub unsafe fn sift_r3_cseg_unit_of_sb(seg: *const SiftColSegmentC, sb: u32) -> u32 {
    // SAFETY: caller upholds `sift_cseg_unit_of_sb` contract.
    unsafe { super::seg_core::sift_cseg_unit_of_sb(seg, sb) }
}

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
        crate::r3_f1_ct_ffi::ks_run::sift_rs_ks_open_epoch(
            oid,
            ACCESS_SHARE_LOCK,
            u64::from(epoch),
            out,
            err,
        )
    }
}

/// # Safety
/// Caller upholds `seg`, `fan`, `count`, `keyed`, and `err` pointer contracts.
#[inline]
pub unsafe fn sift_r3_cseg_super_meta(
    seg: *mut SiftColSegmentC,
    fan: *mut u32,
    count: *mut u32,
    keyed: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use super::pagg_super_ffi::{
        sift_rs_cseg_super_count, sift_rs_cseg_super_fan, sift_rs_cseg_super_keyed,
    };
    // SAFETY: caller guarantees valid `seg` and non-null output pointers.
    unsafe {
        let st = sift_rs_cseg_super_fan(seg, fan, err);
        if st != SiftStatus::Ok {
            return st;
        }
        if *fan == 0 {
            *count = 0;
            *keyed = false;
            return SiftStatus::Ok;
        }
        let st = sift_rs_cseg_super_count(seg, count, err);
        if st != SiftStatus::Ok {
            return st;
        }
        sift_rs_cseg_super_keyed(seg, keyed, err)
    }
}

/// # Safety
/// Caller upholds `seg`, `len`, `out`, and `err` pointer contracts.
#[inline]
pub unsafe fn sift_r3_cseg_super_blob(
    seg: *mut SiftColSegmentC,
    k: u32,
    which: c_int,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use super::pagg_super_ffi::{
        sift_rs_cseg_super_cube, sift_rs_cseg_super_days, sift_rs_cseg_super_extra,
        sift_rs_cseg_super_rollup, sift_rs_cseg_super_sets,
    };
    // SAFETY: caller guarantees valid `seg` and non-null output pointers.
    unsafe {
        match which {
            0 => sift_rs_cseg_super_cube(seg, k, len, out, err),
            1 => sift_rs_cseg_super_extra(seg, k, len, out, err),
            2 => sift_rs_cseg_super_rollup(seg, k, len, out, err),
            3 => sift_rs_cseg_super_days(seg, k, len, out, err),
            _ => sift_rs_cseg_super_sets(seg, k, len, out, err),
        }
    }
}

/// # Safety
/// Caller upholds `seg`, `has_rollup`, `has_sets`, `dset_mask`, and `err` pointer contracts.
#[inline]
pub unsafe fn sift_r3_cseg_super_flags(
    seg: *mut SiftColSegmentC,
    k: u32,
    has_rollup: *mut bool,
    has_sets: *mut bool,
    dset_mask: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use super::pagg_super_ffi::{
        sift_rs_cseg_super_dset_mask, sift_rs_cseg_super_has_rollup, sift_rs_cseg_super_has_sets,
    };
    // SAFETY: caller guarantees valid `seg` and non-null output pointers.
    unsafe {
        let st = sift_rs_cseg_super_has_rollup(seg, k, has_rollup, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let st = sift_rs_cseg_super_has_sets(seg, k, has_sets, err);
        if st != SiftStatus::Ok {
            return st;
        }
        sift_rs_cseg_super_dset_mask(seg, k, dset_mask, err)
    }
}
