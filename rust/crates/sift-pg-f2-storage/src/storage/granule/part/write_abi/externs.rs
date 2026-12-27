//! Split submodule of `write_abi`.

use super::*;
use crate::f2::storage::codec::p1::part_codecs::{
    sift_part_codecs_free, sift_r3_part_codecs_train,
};
pub use crate::f2::storage::granule::core::sift_colin_slice;
pub use crate::f2::storage::granule::enc::f8::sift_cc_policy_tier;
use crate::f2::storage::granule::enc_str::dict::{sift_r3_dict_enc_adopt, sift_r3_dict_enc_build};
use crate::f2::storage::granule::part::read_exports::{
    sift_r3_part_granule_dir, sift_r3_part_read_granule_cols,
};
use crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids;
use crate::f2::storage::granule::put::{
    sift_rs_granule_encode_buf, sift_rs_range_zone_build, sift_rs_range_zone_join,
};
pub use crate::f2::storage::meta::aux_budget::{
    sift_aux_begin, sift_aux_charge, sift_aux_col_stats, sift_aux_marks,
};
pub use crate::f2::storage::meta::key_marks::sift_key_marks_aux_bytes;
use crate::f2::storage::part::agg_totals::sift_rs_part_agg_totals_join;
use crate::f2::storage::part::base::format_exports::{
    sift_r3_part_in_memory, sift_r3_part_write, sift_r3_part_write_version,
};
use crate::f2::storage::part::base::read::sift_r3_part_read_section;
use crate::f2::storage::part::marks::sift_rs_f2_marks_join;
use crate::f2::storage::part::skip_build::sift_rs_skip_build;
use crate::f2::storage::preagg::v2_join::sift_rs_preagg_v2_join;
pub use crate::host::sift_maint_stage;
pub use crate::host::{sift_preagg_decl_dim, sift_preagg_decl_distinct};

// Verified SiftDictEnc accessors.
#[inline]
pub fn dict_enc_n(d: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *d.byte_add(0).cast() }
}
#[inline]
pub fn dict_enc_row_codes_slot(d: *mut c_void) -> *mut *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.byte_add(24).cast() }
}

// Verified SiftPartDesc accessors (sizeof == 312).
#[inline]
pub fn pdesc_part_gen(d: *const CPartDesc) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *d.byte_add(0).cast() }
}
#[inline]
pub fn pdesc_ext_flags_mut(d: *mut CPartDesc) -> *mut u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.byte_add(9).cast() }
}
#[inline]
pub fn pdesc_flags(d: *const CPartDesc) -> u16 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *d.byte_add(10).cast() }
}
#[inline]
pub fn pdesc_key_lo_ptr(d: *const CPartDesc) -> *const u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(80) }
}
#[inline]
pub fn pdesc_key_lo_mut(d: *mut CPartDesc) -> *mut u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(80) }
}
#[inline]
pub fn pdesc_key_hi_ptr(d: *const CPartDesc) -> *const u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(120) }
}
#[inline]
pub fn pdesc_key_hi_mut(d: *mut CPartDesc) -> *mut u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(120) }
}
#[inline]
pub fn pdesc_time_min(d: *const CPartDesc) -> [i64; 2] {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *d.byte_add(160).cast() }
}
#[inline]
pub fn pdesc_time_min_mut(d: *mut CPartDesc) -> *mut i64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.byte_add(160).cast() }
}
#[inline]
pub fn pdesc_time_max(d: *const CPartDesc) -> [i64; 2] {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *d.byte_add(176).cast() }
}
#[inline]
pub fn pdesc_time_max_mut(d: *mut CPartDesc) -> *mut i64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.byte_add(176).cast() }
}

// Verified SiftPart extra header accessors.
#[inline]
pub fn part_granule_rows(p: *const sift_pg_col::host::types::CSiftPart) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.byte_add(52).cast() }
}
#[inline]
pub fn part_min_xid(p: *const sift_pg_col::host::types::CSiftPart) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.byte_add(56).cast() }
}
#[inline]
pub fn part_max_xid(p: *const sift_pg_col::host::types::CSiftPart) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.byte_add(64).cast() }
}

#[inline]
pub(crate) fn sift_r3_gpw_is_testing() -> bool {
    cfg!(feature = "testing")
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_dict_enc_adopt_try(
    col: *const CColIn,
    nv: c_int,
    adopt: *const c_void,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_dict_enc_adopt(col, nv, adopt.cast(), out.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_dict_enc_build_try(
    col: *const CColIn,
    nv: c_int,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: forwards directly to Rust `sift_r3_dict_enc_build`.
    unsafe { sift_r3_dict_enc_build(col, nv, out.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_codecs_train_try(
    rows: *const c_void,
    tier: c_int,
    dicts: *const *mut c_void,
    promos: *const CColPromo,
    adopt: *const CPartDicts,
    out: *mut *mut CPartCodecs,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_codecs_train`.
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            sift_r3_part_codecs_train(rows.cast(), tier, dicts.cast(), promos, adopt, out)
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_codecs_free(pc: *mut CPartCodecs) {
    // SAFETY: forwards directly to Rust `sift_part_codecs_free`.
    unsafe { sift_part_codecs_free(pc) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_agg_totals_join_try(
    rel: *mut sift_abi::HostRel,
    src: *const *mut sift_pg_col::host::types::CSiftPart,
    n: c_int,
    ng: u32,
    len_out: *mut u64,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: forwards directly to Rust `sift_rs_part_agg_totals_join`.
    unsafe { sift_rs_part_agg_totals_join(rel, src, n, ng, len_out, out) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_range_zone_build_try(
    buf: *mut CPartBuf,
    g: u32,
    cnt: c_int,
    gcols: *const CColIn,
    nc: c_int,
    rtypes: *const u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_range_zone_build`.
    unsafe { sift_rs_range_zone_build(buf, g, cnt, gcols, nc, rtypes, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_range_zone_join_try(
    buf: *mut CPartBuf,
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    goff: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_range_zone_join`.
    unsafe { sift_pg_base::guard::run_ffi(err, || sift_rs_range_zone_join(buf, rel, part, goff)) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_preagg_join_try(
    rel: *mut sift_abi::HostRel,
    src: *const *mut sift_pg_col::host::types::CSiftPart,
    n: c_int,
    dir: *const CGranuleDesc,
    decl: *const c_void,
    len_out: *mut u64,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: forwards directly to Rust `sift_rs_preagg_v2_join`.
    unsafe { sift_rs_preagg_v2_join(rel, src, n, dir.cast_mut(), decl, len_out, out) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_marks_join_try(
    rel: *mut sift_abi::HostRel,
    src: *const *mut sift_pg_col::host::types::CSiftPart,
    n: c_int,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    ext_flags: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_f2_marks_join`.
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            sift_rs_f2_marks_join(rel, src, n, secs.cast(), nsec, ext_flags)
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_write_version_try(
    rel: *mut sift_abi::HostRel,
    out: &mut u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_write_version`.
    unsafe { sift_pg_base::guard::run_ffi(err, || sift_r3_part_write_version(rel, 0, out)) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_granule_encode_buf_try(
    buf: *mut CPartBuf,
    gi: *const CGranuleIn,
    out: *mut CGranuleDesc,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_granule_encode_buf`.
    unsafe { sift_rs_granule_encode_buf(buf, gi, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_skip_build_try(
    rows: *const c_void,
    gstart: *const c_int,
    ng: c_int,
    dicts: *const *const c_void,
    promos: *const CColPromo,
    aux: *mut CAuxBudget,
    out_buf: *mut CPartBuf,
    ok: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_skip_build`.
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            sift_rs_skip_build(
                rows,
                gstart,
                ng,
                dicts.cast(),
                promos,
                aux.cast(),
                out_buf,
                ok,
            )
        })
    }
}
pub(crate) use crate::f2::storage::build::core::externs::sift_r3_bs_kll_add_section_try as sift_r3_gpw_kll_add_sec_try;
#[inline]
pub(crate) unsafe fn sift_r3_gpw_part_write_try(
    rel: *mut sift_abi::HostRel,
    pin: &CPartIn,
    out: &mut CPartDesc,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_write`.
    unsafe { sift_pg_base::guard::run_ffi(err, || sift_r3_part_write(rel, pin, out)) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_part_in_memory_try(
    rel: *mut sift_abi::HostRel,
    pin: &CPartIn,
    desc_out: &mut CPartDesc,
    out: &mut *mut sift_pg_col::host::types::CSiftPart,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_in_memory`.
    unsafe { sift_pg_base::guard::run_ffi(err, || sift_r3_part_in_memory(rel, pin, desc_out, out)) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_part_read_section_try(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
    len_out: *mut u64,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_read_section`.
    unsafe { sift_r3_part_read_section(rel, part, tag, len_out, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_part_granule_dir_try(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out: &mut *mut CGranuleDesc,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_granule_dir`.
    unsafe { sift_r3_part_granule_dir(rel, part, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_part_read_tids_try(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    dir: *const CGranuleDesc,
    g: u32,
    out: &mut *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_read_tids`.
    unsafe { sift_r3_part_read_tids(rel, part, dir, g, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_part_read_granule_try(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    gd_out: *mut CGranuleDesc,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_read_granule_cols` with `want = null`.
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            sift_r3_part_read_granule_cols(rel, part, g, core::ptr::null(), gd_out, out)
        })
    }
}

pub use crate::host::{
    sift_r3_gpw_agg_totals_add_try, sift_r3_gpw_agg_totals_begin_try,
    sift_r3_gpw_agg_totals_finish_try, sift_r3_gpw_allow_compact_vers_try,
    sift_r3_gpw_aux_kll_explicit_k, sift_r3_gpw_buf_append_try, sift_r3_gpw_buf_pad8_try,
    sift_r3_gpw_buf_reserve_try, sift_r3_gpw_buf_reset, sift_r3_gpw_buf_zero_try,
    sift_r3_gpw_col_stats_begin_try, sift_r3_gpw_col_stats_finish_try,
    sift_r3_gpw_col_stats_granule_try, sift_r3_gpw_daymask_add_sec_try,
    sift_r3_gpw_daymask_add_try, sift_r3_gpw_daymask_begin_try, sift_r3_gpw_derived_add_try,
    sift_r3_gpw_derived_begin_try, sift_r3_gpw_derived_finish_try,
    sift_r3_gpw_encode_schema_init_try, sift_r3_gpw_f2_granule_rows, sift_r3_gpw_fsst_nsym,
    sift_r3_gpw_granule_tid_end, sift_r3_gpw_indexed_table, sift_r3_gpw_join_fill_fn,
    sift_r3_gpw_key_marks_add_try, sift_r3_gpw_key_marks_begin_try,
    sift_r3_gpw_key_marks_finish_try, sift_r3_gpw_kll_build_sec_try, sift_r3_gpw_meta_minor_try,
    sift_r3_gpw_mstats_begin_try, sift_r3_gpw_mstats_finish_try, sift_r3_gpw_mstats_granule_try,
    sift_r3_gpw_part_zones_time_bounds, sift_r3_gpw_phase_visit, sift_r3_gpw_point_dir_build_try,
    sift_r3_gpw_preagg_add_try, sift_r3_gpw_preagg_begin_for_rows_try,
    sift_r3_gpw_preagg_finish_try, sift_r3_gpw_promo_infer_try, sift_r3_gpw_promo_zone_try,
    sift_r3_gpw_put_str_dict_chunk_try, sift_r3_gpw_range_zone_types_try,
    sift_r3_gpw_row_pack_build_try, sift_r3_gpw_skip_join_try, sift_r3_gpw_tid_hash_add_try,
    sift_r3_gpw_tid_hash_begin_try, sift_r3_gpw_tid_hash_build_try, sift_r3_gpw_tid_hash_end_try,
    sift_r3_gpw_tstride_check, sift_r3_gpw_uniq_filter_sec_try, sift_r3_gpw_vers_maybe_compact_try,
    sift_r3_gpw_xid_to_fxid,
};
