//! Thin C-ABI shims for PG lookup scan/probe helpers (`src/host_pg/f2_lookup_pg*.c`)
//! backed by `#![forbid(unsafe_code)]` `sift_f2_part::lookup_dict`.

use core::ffi::c_int;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::lookup_dict::{
    BtreePrefixScore, btree_last_distinct_key, collect_granule_prefetch_fks, lookup_hdr_attrs_mask,
    score_lookup_btree,
};

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// Collects run-length deduplicated FKs to prefetch (`sift_derived_cache_prefetch_entities`).
///
/// # Safety
/// `fks` and `out_fks` hold `nrows` `i64`s; optional slices hold `nrows` items when non-null.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_collect_prefetch_fks(
    fks: *const i64,
    fk_nulls: *const bool,
    has_flag: bool,
    flag_nulls: *const bool,
    flag_tags: *const u8,
    selected: *const bool,
    nrows: c_int,
    out_fks: *mut i64,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nr = usize::try_from(nrows).unwrap_or(0);
        // SAFETY: input/output arrays match `nr`.
        let (fsl, fnl, fl_nl, fl_tg, sel, dst) = unsafe {
            (
                opt_slice(fks, nr),
                (!fk_nulls.is_null()).then(|| opt_slice(fk_nulls, nr)),
                (!flag_nulls.is_null()).then(|| opt_slice(flag_nulls, nr)),
                (!flag_tags.is_null()).then(|| opt_slice(flag_tags, nr)),
                (!selected.is_null()).then(|| opt_slice(selected, nr)),
                opt_slice_mut(out_fks, nr),
            )
        };
        let collected = collect_granule_prefetch_fks(fsl, fnl, has_flag, fl_nl, fl_tg, sel);
        let cnt = collected.len().min(dst.len());
        dst[..cnt].copy_from_slice(&collected[..cnt]);
        // SAFETY: `out_n` is writable.
        unsafe { out_n.write(cnt as c_int) };
        Ok(())
    })
}

/// Finds `last_key` index across `keys[0..n)` (`eval_lookup_btree` in `f2_lookup_pg_probe.c`).
///
/// # Safety
/// `keys` holds `n` readable `i8`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_btree_last_key(keys: *const i8, n: c_int) -> c_int {
    let len = usize::try_from(n).unwrap_or(0);
    // SAFETY: `keys` holds `len` readable `i8`s.
    btree_last_distinct_key(unsafe { opt_slice(keys, len) })
}

/// Validates and scores a btree lookup candidate (`eval_lookup_btree` in `f2_lookup_pg_probe.c`).
///
/// # Safety
/// `out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lookup_btree_score(
    mask: u32,
    want: u32,
    is_unique: bool,
    is_partial: bool,
    nconst: c_int,
    nind: c_int,
    out: *mut BtreePrefixScore,
) -> bool {
    let res = score_lookup_btree(mask, want, is_unique, is_partial, nconst, nind);
    // SAFETY: `out` is writable.
    unsafe { *out = res };
    res.ok
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_lookup_hdr_attrs_mask(
    lk_attr: i16,
    key0: i16,
    key1: i16,
    n_out: u16,
    out0: i16,
    out1: i16,
) -> u64 {
    lookup_hdr_attrs_mask(lk_attr, key0, key1, n_out, out0, out1)
}
