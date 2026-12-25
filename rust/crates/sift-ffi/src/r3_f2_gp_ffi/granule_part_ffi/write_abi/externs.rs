//! Split submodule of `write_abi`.

use super::*;
pub use crate::f2_storage::aux_budget::{
    sift_aux_begin, sift_aux_charge, sift_aux_col_stats, sift_aux_marks,
};
pub use crate::f2_storage::key_marks::sift_key_marks_aux_bytes;
pub use crate::f2c_preagg_derived_ffi::preagg_decl::{
    sift_preagg_decl_dim, sift_preagg_decl_distinct,
};
pub use crate::f2d_storage_ffi::granule_core_ffi::sift_colin_slice;
use crate::f2d_storage_ffi::granule_put_ffi::{
    sift_rs_granule_encode_buf, sift_rs_range_zone_build, sift_rs_range_zone_join,
};
use crate::f2d_storage_ffi::marks_ffi::sift_rs_f2_marks_join;
use crate::f2d_storage_ffi::part_agg_totals_ffi::sift_rs_part_agg_totals_join;
use crate::f2d_storage_ffi::skip_build_ffi::sift_rs_skip_build;
pub use crate::maint_pg_ffi::runtime::sift_maint_stage;
use crate::r3_col_ffi::kll_f2::sift_rs_f2_kll_add_section;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::{
    sift_r3_part_in_memory, sift_r3_part_write, sift_r3_part_write_version,
};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_section;
pub use crate::r3_f2_gp_ffi::granule_enc_ffi::f8::sift_cc_policy_tier;
use crate::r3_f2_gp_ffi::granule_enc_str_ffi::dict::{
    sift_r3_dict_enc_adopt, sift_r3_dict_enc_build,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::{
    sift_r3_part_granule_dir, sift_r3_part_read_granule_cols,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::read_tids::sift_r3_part_read_tids;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::part_codecs::{
    sift_part_codecs_free, sift_r3_part_codecs_train,
};
use crate::r3_f2_pc_ffi::preagg_v2_join::sift_rs_preagg_v2_join;

#[inline]
pub fn rows_defaults_len(r: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(296).cast() }
}
#[inline]
pub fn rows_defaults_stamp(r: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(304).cast() }
}
#[inline]
pub fn rows_admission(r: *const c_void) -> *const CPartAdmission {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *r.cast::<u8>().add(312).cast() }
}

// Verified SiftDictEnc accessors.
#[inline]
pub fn dict_enc_n(d: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *d.cast::<u8>().add(0).cast() }
}
#[inline]
pub fn dict_enc_row_codes_slot(d: *mut c_void) -> *mut *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(24).cast() }
}

// Verified SiftPartDesc accessors (sizeof == 312).
#[inline]
pub fn pdesc_part_gen(d: *const CPartDesc) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *d.cast::<u8>().add(0).cast() }
}
#[inline]
pub fn pdesc_ext_flags_mut(d: *mut CPartDesc) -> *mut u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(9).cast() }
}
#[inline]
pub fn pdesc_flags(d: *const CPartDesc) -> u16 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *d.cast::<u8>().add(10).cast() }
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
    unsafe { *d.cast::<u8>().add(160).cast() }
}
#[inline]
pub fn pdesc_time_min_mut(d: *mut CPartDesc) -> *mut i64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(160).cast() }
}
#[inline]
pub fn pdesc_time_max(d: *const CPartDesc) -> [i64; 2] {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *d.cast::<u8>().add(176).cast() }
}
#[inline]
pub fn pdesc_time_max_mut(d: *mut CPartDesc) -> *mut i64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(176).cast() }
}

// Verified SiftPart extra header accessors.
#[inline]
pub fn part_granule_rows(p: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(52).cast() }
}
#[inline]
pub fn part_min_xid(p: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(56).cast() }
}
#[inline]
pub fn part_max_xid(p: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(64).cast() }
}

// Verified SiftGranuleDesc field accessors.
#[inline]
pub fn gd_data_off_mut(gd: *mut CGranuleDesc) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { gd.cast::<u8>().add(0).cast() }
}
#[inline]
pub fn gd_flags_mut(gd: *mut CGranuleDesc) -> *mut u16 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { gd.cast::<u8>().add(14).cast() }
}
#[inline]
pub fn gd_single_cmin_mut(gd: *mut CGranuleDesc) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { gd.cast::<u8>().add(20).cast() }
}
#[inline]
pub fn gd_min_xid_mut(gd: *mut CGranuleDesc) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { gd.cast::<u8>().add(24).cast() }
}
#[inline]
pub fn gd_max_xid_mut(gd: *mut CGranuleDesc) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { gd.cast::<u8>().add(32).cast() }
}
#[inline]
pub fn gd_tid_min(gd: *const CGranuleDesc) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *gd.cast::<u8>().add(40).cast() }
}
#[inline]
pub fn gd_tid_max(gd: *const CGranuleDesc) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *gd.cast::<u8>().add(48).cast() }
}
#[inline]
pub fn gd_row_base_mut(gd: *mut CGranuleDesc) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { gd.cast::<u8>().add(56).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_gpw_is_testing() -> bool {
    cfg!(feature = "testing")
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_dict_enc_adopt_try(
    col: *const CColIn,
    nv: c_int,
    adopt: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_dict_enc_adopt`.
    unsafe { sift_r3_dict_enc_adopt(col.cast(), nv, adopt.cast(), out.cast(), err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_dict_enc_build_try(
    col: *const CColIn,
    nv: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_dict_enc_build`.
    unsafe { sift_r3_dict_enc_build(col.cast(), nv, out.cast(), err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_codecs_train_try(
    rows: *const c_void,
    tier: c_int,
    dicts: *const *mut c_void,
    promos: *const CColPromo,
    adopt: *const CPartDicts,
    out: *mut *mut CPartCodecs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_codecs_train`.
    unsafe {
        sift_r3_part_codecs_train(
            rows.cast(),
            tier,
            dicts.cast(),
            promos.cast(),
            adopt.cast(),
            out.cast(),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_codecs_free(pc: *mut CPartCodecs) {
    // SAFETY: forwards directly to Rust `sift_part_codecs_free`.
    unsafe { sift_part_codecs_free(pc.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_agg_totals_join_try(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    ng: u32,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_part_agg_totals_join`.
    unsafe { sift_rs_part_agg_totals_join(rel, src, n, ng, len_out, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_range_zone_build_try(
    buf: *mut CPartBuf,
    g: u32,
    cnt: c_int,
    gcols: *const CColIn,
    nc: c_int,
    rtypes: *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_range_zone_build`.
    unsafe { sift_rs_range_zone_build(buf.cast(), g, cnt, gcols.cast(), nc, rtypes, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_range_zone_join_try(
    buf: *mut CPartBuf,
    rel: *mut c_void,
    part: *const c_void,
    goff: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_range_zone_join`.
    unsafe { sift_rs_range_zone_join(buf.cast(), rel, part, goff, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_preagg_join_try(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    dir: *const CGranuleDesc,
    decl: *const c_void,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_preagg_v2_join`.
    unsafe { sift_rs_preagg_v2_join(rel, src, n, dir.cast_mut().cast(), decl, len_out, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_marks_join_try(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    ext_flags: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_f2_marks_join`.
    unsafe { sift_rs_f2_marks_join(rel, src, n, secs.cast(), nsec, ext_flags, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_write_version_try(
    rel: *mut c_void,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_write_version`.
    unsafe { sift_r3_part_write_version(rel, 0, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_granule_encode_buf_try(
    buf: *mut CPartBuf,
    gi: *const CGranuleIn,
    out: *mut CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_granule_encode_buf`.
    unsafe { sift_rs_granule_encode_buf(buf.cast(), gi.cast(), out.cast(), err) }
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
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_skip_build`.
    unsafe {
        sift_rs_skip_build(
            rows,
            gstart,
            ng,
            dicts.cast(),
            promos.cast(),
            aux.cast(),
            out_buf.cast(),
            ok,
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_kll_add_sec_try(
    kll: *mut c_void,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_f2_kll_add_section`.
    unsafe { sift_rs_f2_kll_add_section(kll.cast(), secs.cast(), nsec, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_part_write_try(
    rel: *mut c_void,
    pin: *const CPartIn,
    out: *mut CPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_write`.
    unsafe { sift_r3_part_write(rel, pin, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_part_in_memory_try(
    rel: *mut c_void,
    pin: *const CPartIn,
    desc_out: *mut CPartDesc,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_in_memory`.
    unsafe { sift_r3_part_in_memory(rel, pin, desc_out, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_part_read_section_try(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_read_section`.
    unsafe { sift_r3_part_read_section(rel, part, tag, len_out, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_part_granule_dir_try(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut *mut CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_granule_dir`.
    unsafe { sift_r3_part_granule_dir(rel, part, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_part_read_tids_try(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    g: u32,
    out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_read_tids`.
    unsafe { sift_r3_part_read_tids(rel, part, dir, g, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gpw_part_read_granule_try(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
    gd_out: *mut CGranuleDesc,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_read_granule_cols` with `want = null`.
    unsafe { sift_r3_part_read_granule_cols(rel, part, g, core::ptr::null(), gd_out, out, err) }
}

unsafe extern "C" {
    pub fn sift_r3_gpw_f2_granule_rows() -> c_int;
    pub fn sift_r3_gpw_granule_tid_end(rec: *const c_char) -> u32;
    pub fn sift_r3_gpw_part_zones_time_bounds(
        zones: *const CZone,
        ng: c_int,
        stride: c_int,
        step: c_int,
        time_cols: *const c_int,
        tmin: *mut i64,
        tmax: *mut i64,
    ) -> u32;
    pub fn sift_r3_gpw_aux_kll_explicit_k(aux: *const CAuxBudget, k: u16) -> u16;
    pub fn sift_r3_gpw_tstride_check(pts: *const c_char, len: u64, ng: u32) -> *const c_char;

    // Host-safe C hooks in src/col/granule/part/write_pg.c
    pub fn sift_r3_gpw_xid_to_fxid(xid: u32) -> u64;
    pub fn sift_r3_gpw_fsst_nsym(fsst: *const c_void) -> u32;
    pub fn sift_r3_gpw_phase_visit(which: c_int);
    pub fn sift_r3_gpw_indexed_table(rel: *mut c_void, ncol_ids: c_int) -> bool;
    pub fn sift_r3_gpw_join_fill_fn() -> unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char);

    pub fn sift_r3_gpw_buf_append_try(
        b: *mut CPartBuf,
        data: *const c_void,
        len: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_buf_pad8_try(b: *mut CPartBuf, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_gpw_buf_zero_try(b: *mut CPartBuf, len: u64, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub fn sift_r3_gpw_buf_reserve_try(
        b: *mut CPartBuf,
        cap: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_buf_reset(b: *mut CPartBuf);

    pub fn sift_r3_gpw_put_str_dict_chunk_try(
        sec: *mut CPartBuf,
        d: *const c_void,
        from: u32,
        cnt: u32,
        pol: *const CCcPolicy,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_promo_infer_try(
        col: *const CColIn,
        nrows: c_int,
        dict: *const c_void,
        out: *mut CColPromo,
        matched: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_promo_zone_try(
        promo: *const CColPromo,
        col: *const CColIn,
        cnt: c_int,
        z: *mut CZone,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_r3_gpw_col_stats_begin_try(
        nc: u16,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_col_stats_granule_try(
        cs: *mut c_void,
        c: c_int,
        col: *const CColIn,
        nv: c_int,
        nnull: u32,
        cref: *const c_void,
        dict: *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_col_stats_finish_try(
        cs: *mut c_void,
        nc: c_int,
        dicts: *const *mut c_void,
        ng: c_int,
        len_out: *mut u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_mstats_begin_try(
        nc: u16,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_mstats_granule_try(
        ms: *mut c_void,
        gcols: *const CColIn,
        nc: c_int,
        cnt: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_mstats_finish_try(
        ms: *mut c_void,
        dicts: *const *mut c_void,
        nc: c_int,
        ng: u32,
        nrows: u64,
        len_out: *mut u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_agg_totals_begin_try(
        nc: c_int,
        cols: *const CColIn,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_agg_totals_add_try(
        at: *mut c_void,
        g: u32,
        cnt: c_int,
        nc: c_int,
        gcols: *const CColIn,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_agg_totals_finish_try(
        at: *mut c_void,
        ng: u32,
        len_out: *mut u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_range_zone_types_try(
        rel: *mut c_void,
        rows: *const c_void,
        out: *mut *const u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_r3_gpw_derived_begin_try(
        rel: *mut c_void,
        nc: c_int,
        rows: *const c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_derived_add_try(
        dl: *mut c_void,
        g: c_int,
        gcols: *const CColIn,
        cnt: c_int,
        dicts: *const *const c_void,
        gran_len: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_derived_finish_try(
        dl: *mut c_void,
        ng: c_int,
        len_out: *mut u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_preagg_begin_for_rows_try(
        rel: *mut c_void,
        rows: *const c_void,
        dicts: *const *const c_void,
        gstart: *const c_int,
        ng: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_preagg_add_try(
        pa: *mut c_void,
        g: c_int,
        gcols: *const CColIn,
        cnt: c_int,
        dicts: *const *const c_void,
        gran_len: u64,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_preagg_finish_try(
        pa: *mut c_void,
        len_out: *mut u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_r3_gpw_key_marks_begin_try(
        cols: *const CColIn,
        sc: *const u16,
        sf: *const u8,
        ns: c_int,
        rel: *mut c_void,
        in_mem: bool,
        tcol0: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_key_marks_add_try(
        m: *mut c_void,
        gcols: *const CColIn,
        cnt: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_key_marks_finish_try(
        m: *mut c_void,
        cap_bytes: u64,
        ng: c_int,
        len_out: *mut u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_r3_gpw_daymask_begin_try(
        rel: *mut c_void,
        tcol0: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_daymask_add_try(
        dm: *mut c_void,
        col: *const CColIn,
        cnt: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_daymask_add_sec_try(
        dm: *mut *mut c_void,
        secs: *mut CSecInput,
        nsec: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_r3_gpw_meta_minor_try(
        rel: *mut c_void,
        out: *mut u16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_allow_compact_vers_try(
        rel: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_vers_maybe_compact_try(
        allow: bool,
        vers: *mut CPartBuf,
        fmt21_flags: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_r3_gpw_skip_join_try(
        rel: *mut c_void,
        src: *const *mut c_void,
        n: c_int,
        aux: *mut CAuxBudget,
        out_buf: *mut CPartBuf,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_point_dir_build_try(
        rows: *const c_void,
        gstart: *const c_int,
        ng: c_int,
        gdata_len: u64,
        data_out: *mut *const c_void,
        len_out: *mut u64,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_row_pack_build_try(
        rows: *const c_void,
        gdata_len: u64,
        data_out: *mut *const c_void,
        len_out: *mut u64,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_tid_hash_build_try(
        rows: *const c_void,
        level: u16,
        gstart: *const c_int,
        ng: c_int,
        has_rpack: bool,
        len_out: *mut u64,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_tid_hash_begin_try(
        b: *mut CTidHashBuild,
        nrows: u64,
        ng: u32,
        len_out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_tid_hash_add_try(
        b: *mut CTidHashBuild,
        tids: *const u64,
        nrows: u16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_tid_hash_end_try(
        b: *mut CTidHashBuild,
        dir: *const CGranuleDesc,
        ng: u32,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_kll_build_sec_try(
        cx: *mut c_void,
        rows: *const c_void,
        seed: u64,
        aux: *mut CAuxBudget,
        secs: *mut CSecInput,
        nsec: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_uniq_filter_sec_try(
        rel: *mut c_void,
        rows: *const c_void,
        cx: *mut c_void,
        secs: *mut CSecInput,
        nsec: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gpw_encode_schema_init_try(
        sb: *mut CStringInfoData,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
