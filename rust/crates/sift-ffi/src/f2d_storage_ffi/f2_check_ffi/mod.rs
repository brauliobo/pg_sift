//! Format 2 key, section, and heap consistency checks (replaces `src/host_pg/f2_check_pg.c`).
//!
//! Preserves `HeapTidTracker`'s two-tier per-block bitmap (`sift_f2_part::f2_check`)
//! and OS memory trimming (`sift_mem_trim_os`) from commit `53bbca638c`.

pub mod blocks;
pub mod chunks;
pub mod heap;
pub mod prims;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::f2_check::{PartKeyChecker, PartKeyErr};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::f2_storage::key_marks::{SiftKeyMarksC, sift_key_marks_open};
use crate::f2d_storage_ffi::abi::{CGranuleDesc, CVariantExcSummary, pg_free};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_root_ffi::sift_rs_f2_check_section_sums;
use crate::f2d_storage_ffi::granule_abi::CGranuleView;
use crate::f2d_storage_ffi::hybrid_ops_ffi::CSiftZone;
use crate::f2d_storage_ffi::marks_ffi::{CKeySpec, sift_f2_part_key_spec};
use crate::f2d_storage_ffi::skip_probe_ffi::sift_rs_skip_check;
use crate::f2d_storage_ffi::tid_ffi::sift_rs_tid_hash_check;
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf};
use crate::f2e_f2agg_ffi::check_aux_api::{
    CSiftAuxPart, CSiftAuxSchema, sift_aux_check, sift_aux_check_absent, sift_aux_checked,
    sift_aux_schema,
};
use crate::ffi_guard;
use crate::guard::{opt_slice, run_ffi};
use crate::kll_wire::sift_kll_sec_find;
use crate::r3_core_ffi::memtrack::sift_mem_trim_os;
use crate::r3_f2_gp_ffi::delvec_ffi::sift_r3_dv_read_stream;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::{sift_part_section, sift_r3_part_read_section};
use crate::r3_f2_gp_ffi::f2_part_ffi::wide::sift_r3_wide_check;
use crate::r3_f2_pc_ffi::{pg_alloc_cur, pg_mcxt_delete, pg_mcxt_reset, pg_rs_call};

use self::chunks::{ChunkCheckState, check_chunks};

const SIFT_PART_F24_COMPACT_VERS: u32 = 1 << 5;
const SIFT_KLL_WHOLE_PART: u32 = u32::MAX;
pub(super) const SIFT_BUDGET_MAINT_MEM: c_int = 2;
pub(super) const HEAP_RECHECK_BATCH: i64 = 8192;

const SEC_SCHEMA: u16 = SiftSectionTag::SecSchema as u16;
const SEC_ZONES: u16 = SiftSectionTag::SecZones as u16;
const SEC_TID_OFFSETS: u16 = SiftSectionTag::SecTidOffsets as u16;
const SEC_KEY_MARKS: u16 = SiftSectionTag::SecKeyMarks as u16;
const SEC_VARIANT_EXC: u16 = SiftSectionTag::SecVariantExc as u16;
const SEC_VERS: u16 = SiftSectionTag::SecVers as u16;
const SEC_SKIP_INDEX: u16 = SiftSectionTag::SecSkipIndex as u16;
const SEC_TID_HASH: u16 = SiftSectionTag::SecTidHash as u16;
const SEC_ROW_PACK: u16 = SiftSectionTag::SecRowPack as u16;
const SEC_DYN_JSONB: u16 = SiftSectionTag::SecDynJsonb as u16;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CPartColIdentity {
    attnum: i16,
    phys_kind: u8,
    phys_hint: u8,
    phys_scale: u8,
    flags: u8,
    path_hash16: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CKllCols {
    n: c_int,
    col: [u16; 32],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CKllSec {
    data: *mut u8,
    len: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CDynStats {
    nrows: u32,
    ngranules: u32,
    n_distinct_keys: u32,
    n_subcols: u32,
    raw_input_bytes: u64,
    subcol_bytes: u64,
    residual_bytes: u64,
    blob_bytes: u64,
    mixed_type_subcols: u32,
    blob_values: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct KeyCheckCounts {
    pub(super) parts: u64,
    pub(super) granules: u64,
    pub(super) rows: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct KeyCheckUnit {
    pub(super) entry: CSiftPartitionEntry,
    pub(super) desc: CSiftPartDesc,
    pub(super) l0: bool,
}

pub(super) use self::prims::{
    sift_f2s3_chk_dyn_stats_try, sift_f2s3_chk_gran_ints_try, sift_f2s3_chk_heap_close,
    sift_f2s3_chk_heap_open_try, sift_f2s3_chk_heap_range_scan_try, sift_f2s3_chk_index_scan_try,
    sift_f2s3_chk_kll_load_try, sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch,
    sift_f2s3_chk_par_env, sift_f2s3_chk_par_run_try, sift_f2s3_chk_part_aux_try,
    sift_f2s3_chk_part_open_try, sift_f2s3_chk_read_gran_try, sift_f2s3_chk_row_pack_try,
    sift_f2s3_chk_store_info_try, sift_f2s3_chk_test_bump,
};

pub(super) struct McxtGuard(pub(super) *mut c_void);

impl Drop for McxtGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: deletes PG MemoryContext created for this scope.
            unsafe { pg_mcxt_delete(self.0) };
        }
    }
}

pub(super) struct HeapCloseGuard {
    pub(super) heap: *mut c_void,
    pub(super) snap: *mut c_void,
    pub(super) moves: *mut c_void,
}

impl Drop for HeapCloseGuard {
    fn drop(&mut self) {
        // SAFETY: closes heap, unregisters snapshot, ends CDI validation, and trims OS memory.
        unsafe { sift_f2s3_chk_heap_close(self.heap, self.snap, self.moves) };
        sift_mem_trim_os();
    }
}

pub(super) unsafe fn create_mcxt(name: &CStr) -> Result<McxtGuard, SiftError> {
    let mut cx = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2s3_chk_mcxt_create_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2s3_chk_mcxt_create_try(name.as_ptr(), &mut cx, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(McxtGuard(cx))
}

unsafe fn read_section_try(
    rel: *mut c_void,
    part: *const CSiftPart,
    tag: u16,
) -> Result<(*mut c_void, u64), SiftError> {
    let mut out = ptr::null_mut();
    let mut len = 0u64;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_read_section` returns `SiftStatus` without longjmping.
    let st =
        unsafe { sift_r3_part_read_section(rel, part.cast(), tag, &mut len, &mut out, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok((out, len))
}

unsafe fn section_of_size(
    rel: *mut c_void,
    part: *const CSiftPart,
    tag: u16,
    size: u64,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `sift_part_section` is non-throwing Rust.
    let e = unsafe { sift_part_section(part.cast(), tag) };
    if e.is_null() {
        return Ok(ptr::null_mut());
    }
    // SAFETY: `e` points to a valid `SiftSecDirEntry` whose `len` is at offset 16.
    let elen = unsafe { (*e.cast::<crate::f2d_storage_ffi::abi::CSecDirEntry>()).len };
    if elen != size {
        return Ok(ptr::null_mut());
    }
    // SAFETY: reads section under `SIFT_HOST_TRY`.
    Ok(unsafe { read_section_try(rel, part, tag)? }.0)
}

fn spec_int_keys(spec: &CSiftPartSpec) -> usize {
    let mut n = 0usize;
    let nsort = usize::try_from(spec.nsort).unwrap_or(0);
    while n < nsort {
        // SAFETY: `spec.sort_cols[n] < spec.ncols`.
        let col = unsafe { *spec.sort_cols.add(n) } as usize;
        // SAFETY: `spec.kinds[col]` is readable.
        if unsafe { *spec.kinds.add(col) } != SIFT_CELL_INT as i32 {
            break;
        }
        n += 1;
    }
    n
}

fn cstr_to_string(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: `p` is a valid NUL-terminated error string from `sift_aux_*`.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

unsafe fn build_part_spec(
    rel: *mut c_void,
    spec: &CSiftPartSpec,
    part: &CSiftPart,
    sort_cols: &mut [u16; SIFT_KEY_ORDER_MAX],
) -> Result<CSiftPartSpec, SiftError> {
    let mut own = *spec;
    let (schema_ptr, schema_len) = unsafe { read_section_try(rel, part, SEC_SCHEMA)? };
    if schema_ptr.is_null() {
        return Err(corrupt_err(format!(
            "Part {}: it has no schema.",
            part.hdr.part_gen
        )));
    }
    let ap = CSiftAuxPart {
        ngranules: 0,
        ncols: part.hdr.ncols,
        dir: ptr::null(),
        km_spec: ptr::null(),
        dict_n: ptr::null(),
        nderived: 0,
        derived_n: [0; 2],
        compact_vers: false,
    };
    // SAFETY: `CSiftAuxSchema` is POD.
    let mut s: CSiftAuxSchema = unsafe { zeroed() };
    // SAFETY: `schema_ptr` holds `schema_len` bytes.
    let err = unsafe { sift_aux_schema(&ap, schema_ptr.cast::<u8>(), schema_len, &mut s) };
    if !err.is_null() {
        let msg = cstr_to_string(err);
        // SAFETY: frees PG-allocated section buffer.
        unsafe { pg_free(schema_ptr) };
        return Err(corrupt_err(format!("Part {}: {msg}.", part.hdr.part_gen)));
    }
    if !s.ids.is_null() {
        let nc = usize::try_from(s.ncols).unwrap_or(0).max(1);
        let kinds = pg_alloc_cur(nc * size_of::<i32>(), false)?.cast::<i32>();
        let hints = pg_alloc_cur(nc, false)?;
        let ids = s.ids.cast::<CPartColIdentity>();
        for c in 0..usize::try_from(s.ncols).unwrap_or(0) {
            // SAFETY: `c < s.ncols`.
            let id = unsafe { *ids.add(c) };
            // SAFETY: `kinds` and `hints` hold `nc` entries.
            unsafe {
                *kinds.add(c) = i32::from(id.phys_kind);
                *hints.add(c) = id.phys_hint;
            }
        }
        own.ncols = s.ncols;
        own.kinds = kinds;
        own.hints = hints;
    }
    if own.ncols != i32::from(part.hdr.ncols) {
        // SAFETY: frees PG-allocated section buffer.
        unsafe { pg_free(schema_ptr) };
        return Err(corrupt_err(format!(
            "Part {}: it has {} columns, and is read with {}.",
            part.hdr.part_gen, part.hdr.ncols, own.ncols
        )));
    }
    let nsort = usize::try_from(s.nsort).unwrap_or(0);
    for k in 0..nsort {
        if i32::from(s.sort_cols[k]) >= own.ncols {
            // SAFETY: frees PG-allocated section buffer.
            unsafe { pg_free(schema_ptr) };
            return Err(corrupt_err(format!(
                "Part {}: it sorts by column {}, and the index has {}.",
                part.hdr.part_gen, s.sort_cols[k], own.ncols
            )));
        }
    }
    own.nsort = s.nsort;
    sort_cols[..nsort].copy_from_slice(&s.sort_cols[..nsort]);
    own.sort_flags[..nsort].copy_from_slice(&s.sort_flags[..nsort]);
    own.sort_cols = sort_cols.as_ptr();
    // SAFETY: frees PG-allocated section buffer.
    unsafe { pg_free(schema_ptr) };
    Ok(own)
}

unsafe fn check_sketches(
    rel: *mut c_void,
    spec: &CSiftPartSpec,
    part: &CSiftPart,
    d: &CSiftPartDesc,
) -> Result<(), SiftError> {
    // SAFETY: `CKllSec` is POD.
    let mut sec: CKllSec = unsafe { zeroed() };
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2s3_chk_kll_load_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2s3_chk_kll_load_try(rel, part, &mut sec, &mut ok, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if !ok || spec.kll.is_null() {
        return Ok(());
    }
    // SAFETY: `spec.kll` points to a valid `SiftF2KllCols`.
    let kll = unsafe { &*spec.kll.cast::<CKllCols>() };
    let nk = usize::try_from(kll.n).unwrap_or(0).min(kll.col.len());
    for &col in &kll.col[..nk] {
        let mut blob = ptr::null();
        let mut blen = 0u32;
        let mut n = 0u64;
        // SAFETY: `sec.data` holds `sec.len` bytes.
        let found = unsafe {
            sift_kll_sec_find(
                sec.data,
                sec.len,
                col,
                SIFT_KLL_WHOLE_PART,
                &mut blob,
                &mut blen,
                &mut n,
            )
        };
        if found && n > d.nrows {
            return Err(corrupt_err(format!(
                "Part {}: the quantile sketch of leaf {col} holds {n} values and the part has {} rows.",
                d.part_gen, d.nrows
            )));
        }
    }
    Ok(())
}

unsafe fn check_dyn_jsonb(rel: *mut c_void, part: &CSiftPart) -> Result<(), SiftError> {
    let (buf, len) = unsafe { read_section_try(rel, part, SEC_DYN_JSONB)? };
    // SAFETY: `CDynStats` is POD.
    let mut dst: CDynStats = unsafe { zeroed() };
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2s3_chk_dyn_stats_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2s3_chk_dyn_stats_try(buf.cast(), len, &mut dst, &mut ok, &mut eb) };
    // SAFETY: frees PG-allocated section buffer.
    unsafe { pg_free(buf) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if !ok {
        return Err(corrupt_err(format!(
            "Part {}: Its dynamic JSONB section of {len} bytes does not decode.",
            part.hdr.part_gen
        )));
    }
    if u64::from(dst.nrows) != part.hdr.nrows || dst.ngranules != part.hdr.ngranules {
        return Err(corrupt_err(format!(
            "Part {}: Its dynamic JSONB section holds {} rows in {} granules and the part {} in {}.",
            part.hdr.part_gen, dst.nrows, dst.ngranules, part.hdr.nrows, part.hdr.ngranules
        )));
    }
    Ok(())
}

unsafe fn check_sections(
    rel: *mut c_void,
    spec: &CSiftPartSpec,
    d: &CSiftPartDesc,
    part: &CSiftPart,
    part_id: u32,
    granule_rows: *const u16,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut dir = ptr::null();
    let mut dict_n = ptr::null();
    // SAFETY: `sift_f2s3_chk_part_aux_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2s3_chk_part_aux_try(rel, part, true, &mut dir, &mut dict_n, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    // SAFETY: `CKeySpec` is POD.
    let mut km: CKeySpec = unsafe { zeroed() };
    // SAFETY: `sift_f2_part_key_spec` is non-throwing Rust.
    let has_km = unsafe { sift_f2_part_key_spec((spec as *const CSiftPartSpec).cast(), &mut km) };
    let ap = CSiftAuxPart {
        ngranules: part.hdr.ngranules,
        ncols: part.hdr.ncols,
        dir: dir.cast(),
        km_spec: if has_km {
            (&raw const km).cast()
        } else {
            ptr::null()
        },
        dict_n,
        nderived: 0,
        derived_n: [0; 2],
        compact_vers: (part.hdr.fmt21_flags & SIFT_PART_F24_COMPACT_VERS) != 0,
    };
    let nsec = usize::from(part.hdr.nsec);
    for i in 0..nsec {
        // SAFETY: `i < nsec` within `part.secdir`.
        let tag = unsafe { (*part.secdir.add(i)).tag };
        if !sift_aux_checked(tag) {
            continue;
        }
        let (sec, len) = unsafe { read_section_try(rel, part, tag)? };
        // SAFETY: `sec` holds `len` bytes.
        let err = unsafe { sift_aux_check(&ap, tag, sec, len) };
        // SAFETY: frees PG-allocated section buffer.
        unsafe { pg_free(sec) };
        if !err.is_null() {
            return Err(corrupt_err(format!(
                "Part {}: section 0x{tag:04x}: {}.",
                d.part_gen,
                cstr_to_string(err)
            )));
        }
    }
    // SAFETY: `sift_part_section` is non-throwing Rust.
    let has_sec = |tag: u16| unsafe {
        !sift_part_section(part as *const CSiftPart as *const c_void, tag).is_null()
    };
    if !has_sec(SEC_VERS) {
        // SAFETY: `ap` is valid.
        let err = unsafe { sift_aux_check_absent(&ap, SEC_VERS) };
        if !err.is_null() {
            return Err(corrupt_err(format!(
                "Part {}: {}.",
                d.part_gen,
                cstr_to_string(err)
            )));
        }
    }
    if has_sec(SEC_SKIP_INDEX) {
        // SAFETY: `sift_rs_skip_check` returns `SiftStatus` without longjmping.
        let st = unsafe { sift_rs_skip_check(rel, (part as *const CSiftPart).cast(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    if d.dv_blk != INVALID_BLOCK_NUMBER {
        let mut dv_len = 0u32;
        let mut dv_out = ptr::null_mut();
        // SAFETY: `sift_r3_dv_read_stream` returns `SiftStatus` without longjmping.
        let st = unsafe {
            sift_r3_dv_read_stream(
                rel,
                (d as *const CSiftPartDesc).cast(),
                granule_rows,
                &mut dv_len,
                &mut dv_out,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    if has_sec(SEC_TID_HASH) {
        // SAFETY: `sift_rs_tid_hash_check` returns `SiftStatus` without longjmping.
        let st = unsafe {
            sift_rs_tid_hash_check(
                rel,
                (part as *const CSiftPart).cast(),
                part.hdr.nrows,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    if has_sec(SEC_ROW_PACK) {
        // SAFETY: `sift_f2s3_chk_row_pack_try` uses `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2s3_chk_row_pack_try(rel, part, part.hdr.nrows, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    if has_sec(SEC_DYN_JSONB) {
        // SAFETY: `rel` and `part` are valid.
        unsafe { check_dyn_jsonb(rel, part)? };
    }
    // SAFETY: `sift_r3_wide_check` returns `SiftStatus` without longjmping.
    let st = unsafe { sift_r3_wide_check(rel, (part as *const CSiftPart).cast(), &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let _ = part_id;
    Ok(())
}

pub(super) unsafe fn check_part_impl(
    rel: *mut c_void,
    current: &CSiftPartSpec,
    e: &CSiftPartitionEntry,
    d: &CSiftPartDesc,
    granules: &mut u64,
    rows: &mut u64,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut part_ptr = ptr::null_mut();
    // SAFETY: `sift_f2s3_chk_part_open_try` uses `SIFT_HOST_TRY`.
    let st =
        unsafe { sift_f2s3_chk_part_open_try(rel, d, e.part_id as u32, &mut part_ptr, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    // SAFETY: `part_ptr` is a newly opened `SiftPart`.
    let part = unsafe { &mut *part_ptr };
    part.read_uncached = true;

    let mut sort_cols = [0u16; SIFT_KEY_ORDER_MAX];
    // SAFETY: `rel`, `current`, `part` are valid.
    let spec = unsafe { build_part_spec(rel, current, part, &mut sort_cols)? };

    let gran_cx = unsafe { create_mcxt(c"sift f2 check granule")? };
    let col_cx = unsafe { create_mcxt(c"sift f2 check column")? };

    let mut read_wide = ptr::null_mut();
    if !unsafe { crate::f2_fsm_manifest_ffi::core_f2_wrap_pg::sift_f2_pg_rel_is_derived(rel) } {
        // SAFETY: `sift_f2s3_chk_store_info_try` uses `SIFT_HOST_TRY`.
        let st =
            unsafe { sift_f2s3_chk_store_info_try(rel, ptr::null_mut(), &mut read_wide, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    let ng = part.hdr.ngranules;
    let nc = u64::from(part.hdr.ncols);
    let zones = unsafe {
        section_of_size(
            rel,
            part,
            SEC_ZONES,
            nc * u64::from(ng) * size_of::<CSiftZone>() as u64,
        )?
    }
    .cast::<CSiftZone>();
    let tid_ends = unsafe {
        section_of_size(
            rel,
            part,
            SEC_TID_OFFSETS,
            u64::from(ng) * size_of::<u32>() as u64,
        )?
    }
    .cast::<u32>();
    // SAFETY: `CKeySpec` and `SiftKeyMarksC` are POD.
    let mut km_spec: CKeySpec = unsafe { zeroed() };
    // SAFETY: `SiftKeyMarksC` is POD.
    let mut marks: SiftKeyMarksC = unsafe { zeroed() };
    let mut has_marks = false;
    // SAFETY: `sift_part_section` is non-throwing Rust.
    if unsafe { !sift_part_section(part_ptr.cast(), SEC_KEY_MARKS).is_null() }
        && unsafe { sift_f2_part_key_spec((&raw const spec).cast(), &mut km_spec) }
    {
        let (blob, blen) = unsafe { read_section_try(rel, part, SEC_KEY_MARKS)? };
        // SAFETY: `sift_key_marks_open` is non-throwing Rust.
        has_marks = unsafe {
            sift_key_marks_open(blob, blen, (&raw const km_spec).cast(), ng, &mut marks).is_null()
        };
    }
    let mut exc = ptr::null();
    let mut nexc = 0u32;
    // SAFETY: `sift_part_section` is non-throwing Rust.
    let ex_ent = unsafe { sift_part_section(part_ptr.cast(), SEC_VARIANT_EXC) };
    if !ex_ent.is_null() {
        // SAFETY: `ex_ent` is a valid `CSecDirEntry`.
        let ex_len = unsafe { (*ex_ent.cast::<crate::f2d_storage_ffi::abi::CSecDirEntry>()).len };
        let stride = size_of::<CVariantExcSummary>() as u64;
        if ex_len % stride == 0 {
            exc = unsafe { section_of_size(rel, part, SEC_VARIANT_EXC, ex_len)? }.cast();
            nexc = (ex_len / stride) as u32;
        }
    }

    let mut cc = ChunkCheckState {
        rel,
        part_gen: part.hdr.part_gen,
        kinds: spec.kinds,
        ngranules: ng,
        zones,
        tid_ends,
        has_marks,
        marks,
        km_spec,
        sort_cols: spec.sort_cols,
        exc,
        nexc,
        exc_at: 0,
        read_wide,
        col_cx: col_cx.0,
    };

    let nint = spec_int_keys(&spec);
    let mut checker = PartKeyChecker::new(d.key_lo, d.key_hi, e.key_lo, e.key_hi);
    let granule_rows = pg_alloc_cur((ng as usize).max(1) * size_of::<u16>(), false)?.cast::<u16>();

    for g in 0..ng {
        // SAFETY: switches into `gran_cx` for this granule and restores/resets after.
        let old = unsafe { sift_f2s3_chk_mcxt_switch(gran_cx.0) };
        let gres = (|| -> Result<u16, SiftError> {
            let want_n = (part.hdr.ncols as usize).max(1);
            let want = pg_alloc_cur(want_n, false)?;
            // SAFETY: fills `want[0..want_n]` with `1` (`true`).
            unsafe { ptr::write_bytes(want, 1, want_n) };
            // SAFETY: `CGranuleDesc` and `CGranuleView` are POD.
            let mut gd: CGranuleDesc = unsafe { zeroed() };
            // SAFETY: `CGranuleView` is POD.
            let mut gv: CGranuleView = unsafe { zeroed() };
            let mut tids = ptr::null_mut();
            // SAFETY: `sift_f2s3_chk_read_gran_try` uses `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_f2s3_chk_read_gran_try(
                    rel,
                    part,
                    g,
                    want.cast::<bool>(),
                    &mut gd,
                    &mut gv,
                    &mut tids,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            // SAFETY: `cc` and `gv` are valid.
            unsafe { check_chunks(&mut cc, &gv, g)? };

            let mut int_ptrs = [ptr::null_mut::<i64>(); SIFT_KEY_ORDER_MAX];
            let mut null_ptrs = [ptr::null_mut::<bool>(); SIFT_KEY_ORDER_MAX];
            for k in 0..nint {
                // SAFETY: `k < nint <= nsort`.
                let col = unsafe { *spec.sort_cols.add(k) } as c_int;
                // SAFETY: `sift_f2s3_chk_gran_ints_try` uses `SIFT_HOST_TRY`.
                let st = unsafe {
                    sift_f2s3_chk_gran_ints_try(
                        &gv,
                        col,
                        c_int::from(gd.nrows),
                        &mut int_ptrs[k],
                        &mut null_ptrs[k],
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
            let nr = usize::from(gd.nrows);
            let mut val_slices = [&[][..]; SIFT_KEY_ORDER_MAX];
            let mut null_slices = [&[][..]; SIFT_KEY_ORDER_MAX];
            for k in 0..nint {
                // SAFETY: `int_ptrs[k]` and `null_ptrs[k]` hold `nr` entries.
                unsafe {
                    val_slices[k] = opt_slice(int_ptrs[k], nr);
                    null_slices[k] = opt_slice(null_ptrs[k], nr);
                }
            }
            // SAFETY: `tids` holds `nr` `u64`s.
            let tids_sl = unsafe { opt_slice(tids, nr) };
            let nsort = usize::try_from(spec.nsort).unwrap_or(0);
            match checker.check_granule(
                nsort,
                &spec.sort_flags[..nsort],
                spec.sort_without_tid,
                &val_slices[..nint],
                &null_slices[..nint],
                tids_sl,
            ) {
                Ok(()) => Ok(gd.nrows),
                Err(PartKeyErr::NotAscending { row }) => Err(corrupt_err(format!(
                    "Part {}: the keys of its rows do not ascend at granule {g} row {row}.",
                    d.part_gen
                ))),
                Err(PartKeyErr::OutOfRange { .. }) => Err(corrupt_err(format!(
                    "Part {}: a row of granule {g} lies outside the key range of its part or of its partition.",
                    d.part_gen
                ))),
            }
        })();
        // SAFETY: restores context and resets per-granule context.
        unsafe {
            sift_f2s3_chk_mcxt_switch(old);
            pg_mcxt_reset(gran_cx.0);
        }
        let nr = gres?;
        // SAFETY: `g < ng` in `granule_rows`.
        unsafe { *granule_rows.add(g as usize) = nr };
        *rows += u64::from(nr);
        *granules += 1;
    }
    let bounds_ok = checker.bounds_exact();
    drop(gran_cx);
    drop(col_cx);
    if !bounds_ok {
        return Err(corrupt_err(format!(
            "Part {}: its key range in the manifest is not that of its least and greatest row.",
            d.part_gen
        )));
    }
    // SAFETY: `rel`, `spec`, `part`, `d` are valid.
    unsafe {
        check_sketches(rel, &spec, part, d)?;
        let st = sift_rs_f2_check_section_sums(rel, part_ptr.cast(), &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        check_sections(rel, &spec, d, part, e.part_id as u32, granule_rows)?;
    }
    Ok(())
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_check_part`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_check_part(
    rel: *mut c_void,
    current: *const CSiftPartSpec,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    granules: *mut u64,
    rows: *mut u64,
) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            run_ffi(eb, || {
                check_part_impl(rel, &*current, &*e, &*d, &mut *granules, &mut *rows)
            })
        });
    }
}
