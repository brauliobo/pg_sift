//! Live C-ABI cutover for `src/col/f2/part/pin_scan.c`.

use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_abi::col::{
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_LE, SIFT_COLOP_LT,
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLTAG_BOOLEAN,
    SIFT_COLTAG_NUMBER, SIFT_COLTAG_UNKNOWN,
};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::tags::SIFT_PARTHDR_VERSION_2_1;

use crate::f2::storage::abi::base::{
    CColDef, CColPred, CGranuleDesc, CPartDesc, CRangeZone, CVariantExcSummary, SEC_DYN_JSONB,
    SEC_TIME_DAYMASK, SEC_VARIANT_EXC, SEC_ZONES, pg_alloc, pg_free, sift_f2d_cache_stats_zone,
    sift_f2d_col_def_store, sift_f2d_col_def_type, sift_f2d_daymask_open_into,
    sift_f2d_dyn_deserialize_in_try, sift_f2d_part_classify_exc_try, sift_f2d_part_granule_dir_try,
    sift_f2d_part_read_sec_kept_try, sift_f2d_part_read_sec_try, sift_f2d_part_section,
    sift_f2d_pin_open_scan_try, sift_f2d_pin_sync_growth, sift_f2d_point_dir_open_try,
    sift_f2d_range_zone_read_try,
};
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPart};
use crate::f2::storage::common::err_from_buf;
use crate::ffi_guard;

const EXC_CLS_LOADED: u8 = 1 << 0;
const EXC_CLS_WIDE_BLOB: u8 = 1 << 1;
const EXC_CLS_SHORT_STR: u8 = 1 << 2;

use crate::f2::storage::abi::consts::SIFT_EXC_CLS_VALID;
const SIFT_EXC_CLS_TAG_MASK: u16 = 1023;
use crate::f2::storage::abi::consts::{SIFT_EXC_CLS_SHORT_STR, SIFT_EXC_CLS_WIDE_BLOB};

use crate::f2::storage::abi::consts::SIFT_SHRED_DEFAULT_TEXT;
const ZONE_SIZE: u64 = 24;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct ExcClassEntry {
    tag_mask: u16,
    flags: u8,
    pad: u8,
}

#[inline]
fn exc_find_idx(ex: &[CVariantExcSummary], g: u32, col: i32) -> Option<usize> {
    ex.binary_search_by(|e| e.granule.cmp(&g).then_with(|| i32::from(e.col).cmp(&col)))
        .ok()
}

#[inline]
fn exc_class_from_flags(cf: u16) -> ExcClassEntry {
    ExcClassEntry {
        tag_mask: cf & SIFT_EXC_CLS_TAG_MASK,
        flags: EXC_CLS_LOADED
            | if (cf & SIFT_EXC_CLS_WIDE_BLOB) != 0 {
                EXC_CLS_WIDE_BLOB
            } else {
                0
            }
            | if (cf & SIFT_EXC_CLS_SHORT_STR) != 0 {
                EXC_CLS_SHORT_STR
            } else {
                0
            },
        pad: 0,
    }
}

unsafe fn pred_short_noncontainer_str(pred: &CColPred) -> bool {
    if pred.op != (SIFT_COLOP_EQ as i32) && pred.op != (SIFT_COLOP_IN as i32) {
        return false;
    }
    if pred.nvals <= 0 || pred.vals.is_null() {
        return false;
    }
    // SAFETY: `pred.vals` holds `pred.nvals` entries.
    let vals = unsafe { slice::from_raw_parts(pred.vals, pred.nvals as usize) };
    for v in vals {
        if v.len >= SIFT_SHRED_DEFAULT_TEXT {
            return false;
        }
        let sp = v.v_bits as usize as *const u8;
        if v.len > 0 && !sp.is_null() {
            // SAFETY: `sp` points to `v.len` readable bytes.
            let b0 = unsafe { *sp };
            if b0 == b'{' || b0 == b'[' {
                return false;
            }
        }
    }
    true
}

unsafe fn class_blocks_pred(
    cls: &ExcClassEntry,
    def: *const CColDef,
    pred: *const CColPred,
) -> bool {
    if def.is_null() || pred.is_null() {
        return true;
    }
    // SAFETY: pointers are valid.
    let pr = unsafe { &*pred };
    if pr.exc_pass {
        return true;
    }
    match pr.op as u32 {
        SIFT_COLOP_EQ | SIFT_COLOP_LT | SIFT_COLOP_LE | SIFT_COLOP_GT | SIFT_COLOP_GE
        | SIFT_COLOP_IN => {}
        _ => return true,
    }
    // SAFETY: reads `def->type` via C accessor.
    let col_type = unsafe { sift_f2d_col_def_type(def.cast::<c_void>()) };
    // SAFETY: reads `def->store` via C accessor.
    let store = unsafe { sift_f2d_col_def_store(def.cast::<c_void>()) };
    if col_type == (SIFT_COLT_BOOL as i32) {
        return (cls.tag_mask & ((1u16 << SIFT_COLTAG_BOOLEAN) | (1u16 << SIFT_COLTAG_UNKNOWN)))
            != 0
            || (cls.flags & EXC_CLS_WIDE_BLOB) != 0;
    }
    if matches!(store as u8, SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8) {
        return (cls.tag_mask & ((1u16 << SIFT_COLTAG_NUMBER) | (1u16 << SIFT_COLTAG_UNKNOWN)))
            != 0
            || (cls.flags & EXC_CLS_WIDE_BLOB) != 0;
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    if store == (SIFT_COLS_STR as i32) && unsafe { pred_short_noncontainer_str(pr) } {
        if (cls.tag_mask
            & ((1u16 << SIFT_COLTAG_UNKNOWN)
                | (1u16 << SIFT_COLTAG_NUMBER)
                | (1u16 << SIFT_COLTAG_BOOLEAN)))
            != 0
        {
            return true;
        }
        if (cls.flags & EXC_CLS_SHORT_STR) != 0 {
            return true;
        }
        return false;
    }
    true
}

unsafe fn pin_keep(pin: *mut CSiftF2PartPin, read_ptr: *mut c_void, len: u64) -> *mut c_void {
    if read_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `pin` points to a valid `SiftF2PartPin`.
    let cx = unsafe { (*pin).cx };
    // SAFETY: copies into `pin->cx` and frees `read_ptr`.
    let kept = unsafe { pg_alloc(cx, (len as usize).max(1), false) };
    if !kept.is_null() && len > 0 {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { ptr::copy_nonoverlapping(read_ptr.cast::<u8>(), kept, len as usize) };
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    unsafe { pg_free(read_ptr) };
    kept.cast::<c_void>()
}

/// # Safety
/// `ex` holds `nex` sorted `SiftVariantExcSummary` entries when `nex > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_exc_has(
    ex: *const CVariantExcSummary,
    nex: c_int,
    g: u32,
    col: c_int,
) -> bool {
    if ex.is_null() || nex <= 0 {
        return false;
    }
    // SAFETY: caller guarantees `ex` holds `nex` entries.
    let slice = unsafe { slice::from_raw_parts(ex, nex as usize) };
    exc_find_idx(slice, g, col).is_some()
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_scan_pin`.
pub unsafe extern "C" fn sift_rs_f2_scan_pin(
    rel: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
    out_pin: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: SIFT_HOST_TRY-guarded `sift_f2_pin_open` + `sift_f2_pin_mark_scan`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_pin_open_scan_try(rel, d, part_id, out_pin, eb)
        })
    }
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_exc_blocks_pred`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_exc_blocks_pred(
    rel: *mut c_void,
    pin: *mut c_void,
    part: *const c_void,
    def: *const CColDef,
    pred: *const CColPred,
    ex: *const CVariantExcSummary,
    nex: c_int,
    g: u32,
    col: c_int,
) -> bool {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(rel, false, |b, eb| {
            sift_rs_f2_exc_blocks_pred(rel, pin, part, def, pred, ex, nex, g, col, b, eb)
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2_exc_blocks_pred(
    rel: *mut c_void,
    pin: *mut c_void,
    part: *const c_void,
    def: *const CColDef,
    pred: *const CColPred,
    ex: *const CVariantExcSummary,
    nex: c_int,
    g: u32,
    col: c_int,
    out_blocks: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if ex.is_null() || nex <= 0 {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { *out_blocks = false };
            return Ok(());
        }
        // SAFETY: `ex` holds `nex` entries.
        let eslice = unsafe { slice::from_raw_parts(ex, nex as usize) };
        let Some(idx) = exc_find_idx(eslice, g, col) else {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { *out_blocks = false };
            return Ok(());
        };
        if part.is_null() {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { *out_blocks = true };
            return Ok(());
        }
        // SAFETY: `part` points to a valid `SiftPart`.
        let hdr = unsafe { (*part.cast::<CSiftPart>()).hdr };
        if hdr.version < SIFT_PARTHDR_VERSION_2_1 {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { *out_blocks = true };
            return Ok(());
        }
        if (eslice[idx].class_flags & SIFT_EXC_CLS_VALID) != 0 {
            let cls = exc_class_from_flags(eslice[idx].class_flags);
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { *out_blocks = class_blocks_pred(&cls, def, pred) };
            return Ok(());
        }
        let pin_p = pin.cast::<CSiftF2PartPin>();
        if !pin_p.is_null() {
            // SAFETY: `pin_p` points to a valid `SiftF2PartPin`.
            let pr = unsafe { &mut *pin_p };
            let pin_exc = pr.exc.cast_const();
            let pin_nexc = pr.nexc;
            if ptr::eq(ex, pin_exc) && (idx as c_int) < pin_nexc {
                let mut cache = pr.exc_class.cast::<ExcClassEntry>();
                if cache.is_null() {
                    let bytes = (pin_nexc.max(1) as usize) * core::mem::size_of::<ExcClassEntry>();
                    // SAFETY: allocates exception classifier cache in `pin->cx`.
                    cache = unsafe { pg_alloc(pr.cx, bytes, true) }.cast::<ExcClassEntry>();
                    pr.exc_class = cache.cast::<c_void>();
                    // SAFETY: notifies pin cache of allocation growth.
                    unsafe { sift_f2d_pin_sync_growth(pin) };
                }
                // SAFETY: `idx < pin_nexc` so `cache[idx]` is in bounds.
                let ent = unsafe { &mut *cache.add(idx) };
                if (ent.flags & EXC_CLS_LOADED) == 0 {
                    let gdir = pr.gdir.cast_const();
                    let mut tm = 0u16;
                    let mut fl = 0u8;
                    crate::guard::host_try(|eb| {
                        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                        unsafe {
                            sift_f2d_part_classify_exc_try(
                                rel, part, gdir, g, col, &mut tm, &mut fl, eb,
                            )
                        }
                    })?;
                    *ent = ExcClassEntry {
                        tag_mask: tm,
                        flags: fl,
                        pad: 0,
                    };
                }
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { *out_blocks = class_blocks_pred(ent, def, pred) };
                return Ok(());
            }
        }
        let mut owned_gdir: *mut CGranuleDesc = ptr::null_mut();
        let gdir = if !pin_p.is_null() {
            // SAFETY: `pin_p` points to a valid `SiftF2PartPin`.
            unsafe { (*pin_p).gdir.cast_const() }
        } else {
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { sift_f2d_part_granule_dir_try(rel, part, &mut owned_gdir, eb) }
            })?;
            owned_gdir.cast_const()
        };
        let mut tm = 0u16;
        let mut fl = 0u8;
        let mut eb = SiftErrBuf::zeroed();
        let st =
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { sift_f2d_part_classify_exc_try(rel, part, gdir, g, col, &mut tm, &mut fl, &mut eb) };
        if !owned_gdir.is_null() {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { pg_free(owned_gdir.cast::<c_void>()) };
        }
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let cls = ExcClassEntry {
            tag_mask: tm,
            flags: fl,
            pad: 0,
        };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *out_blocks = class_blocks_pred(&cls, def, pred) };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_exc_blocks_part_pred`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2_exc_blocks_part_pred(
    rel: *mut c_void,
    part: *const c_void,
    def: *const CColDef,
    pred: *const CColPred,
    ex: *const CVariantExcSummary,
    nex: c_int,
    col: c_int,
    out_blocks: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *out_blocks = false };
        if ex.is_null() || nex <= 0 {
            return Ok(());
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let eslice = unsafe { slice::from_raw_parts(ex, nex as usize) };
        let mut gdir: *mut CGranuleDesc = ptr::null_mut();
        let mut blocked = false;
        let mut res_err: Option<sift_host::SiftError> = None;

        for e in eslice {
            if c_int::from(e.col) != col {
                continue;
            }
            if part.is_null()
                // SAFETY: `part` points to a valid `SiftPart` when non-null.
                || unsafe { (*part.cast::<CSiftPart>()).hdr.version } < SIFT_PARTHDR_VERSION_2_1
            {
                blocked = true;
                break;
            }
            if (e.class_flags & SIFT_EXC_CLS_VALID) != 0 {
                let cls = exc_class_from_flags(e.class_flags);
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                if unsafe { class_blocks_pred(&cls, def, pred) } {
                    blocked = true;
                    break;
                }
                continue;
            }
            // SAFETY: classifies exception lazily with `gdir`.
            let cls = match unsafe { classify_exc_lazy(rel, part, &mut gdir, e.granule, col) } {
                Ok(c) => c,
                Err(err_val) => {
                    res_err = Some(err_val);
                    break;
                }
            };
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            if unsafe { class_blocks_pred(&cls, def, pred) } {
                blocked = true;
                break;
            }
        }
        if !gdir.is_null() {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { pg_free(gdir.cast::<c_void>()) };
        }
        if let Some(e) = res_err {
            return Err(e);
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *out_blocks = blocked };
        Ok(())
    })
}

unsafe fn classify_exc_lazy(
    rel: *mut c_void,
    part: *const c_void,
    gdir: &mut *mut CGranuleDesc,
    granule: u32,
    col: c_int,
) -> Result<ExcClassEntry, sift_host::SiftError> {
    if gdir.is_null() {
        crate::guard::host_try(|eb| {
            // SAFETY: loads granule directory under `SIFT_HOST_TRY`.
            unsafe { sift_f2d_part_granule_dir_try(rel, part, gdir, eb) }
        })?;
    }
    let (mut tm, mut fl) = (0u16, 0u8);
    crate::guard::host_try(|eb| {
        // SAFETY: classifies exception entry under `SIFT_HOST_TRY`.
        unsafe {
            sift_f2d_part_classify_exc_try(rel, part, *gdir, granule, col, &mut tm, &mut fl, eb)
        }
    })?;
    Ok(ExcClassEntry {
        tag_mask: tm,
        flags: fl,
        pad: 0,
    })
}

unsafe fn pin_read_optional_sec(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    tag: u16,
) -> Result<Option<(*const CSiftPart, *mut c_void, u64)>, sift_host::SiftError> {
    // SAFETY: `pin` points to a valid `SiftF2PartPin`.
    let part = unsafe { (*pin).part.cast_const() };
    // SAFETY: checks whether section `tag` is present in `part`.
    if unsafe { sift_f2d_part_section(part.cast::<c_void>(), tag) }.is_null() {
        return Ok(None);
    }
    let (mut buf, mut len) = (ptr::null_mut(), 0u64);
    crate::guard::host_try(|eb| {
        // SAFETY: reads section `tag` under `SIFT_HOST_TRY`.
        unsafe {
            sift_f2d_part_read_sec_try(rel, part.cast::<c_void>(), tag, &mut len, &mut buf, eb)
        }
    })?;
    if buf.is_null() || len == 0 {
        return Ok(None);
    }
    Ok(Some((part, buf, len)))
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_exc_has_wide_blob`.
pub unsafe extern "C" fn sift_rs_f2_exc_has_wide_blob(
    rel: *mut c_void,
    part: *const c_void,
    out_has: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *out_has = false };
        let mut raw: *mut c_void = ptr::null_mut();
        let mut len = 0u64;
        let mut eb = SiftErrBuf::zeroed();
        let st =
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { sift_f2d_part_read_sec_try(rel, part, SEC_VARIANT_EXC, &mut len, &mut raw, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if raw.is_null() || len == 0 {
            return Ok(());
        }
        let nex = (len as usize) / core::mem::size_of::<CVariantExcSummary>();
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let eslice = unsafe { slice::from_raw_parts(raw.cast::<CVariantExcSummary>(), nex) };
        let mut gdir: *mut CGranuleDesc = ptr::null_mut();
        let mut found = false;
        let mut res_err: Option<sift_host::SiftError> = None;

        for e in eslice {
            if (e.class_flags & SIFT_EXC_CLS_VALID) != 0 {
                if (e.class_flags & SIFT_EXC_CLS_WIDE_BLOB) != 0 {
                    found = true;
                    break;
                }
                continue;
            }
            // SAFETY: classifies exception lazily with `gdir`.
            let cls = match unsafe {
                classify_exc_lazy(rel, part, &mut gdir, e.granule, c_int::from(e.col))
            } {
                Ok(c) => c,
                Err(err_val) => {
                    res_err = Some(err_val);
                    break;
                }
            };
            if (cls.flags & EXC_CLS_WIDE_BLOB) != 0 {
                found = true;
                break;
            }
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe {
            pg_free(gdir.cast::<c_void>());
            pg_free(raw);
        }
        if let Some(e) = res_err {
            return Err(e);
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *out_has = found };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_pin_exc`.
pub unsafe extern "C" fn sift_rs_f2_pin_exc(
    rel: *mut c_void,
    pin: *mut c_void,
    nexc_out: *mut c_int,
    out_ptr: *mut *const CVariantExcSummary,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pin_p = pin.cast::<CSiftF2PartPin>();
        // SAFETY: `pin_p` points to a valid `SiftF2PartPin`.
        if !unsafe { (*pin_p).exc_read } {
            // SAFETY: reads optional `SEC_VARIANT_EXC` section from `pin`.
            let (kept, nexc) = if let Some((_part, raw, len)) =
                unsafe { pin_read_optional_sec(rel, pin_p, SEC_VARIANT_EXC)? }
            {
                // SAFETY: copies into `pin->cx` and frees `raw`.
                let k = unsafe { pin_keep(pin_p, raw, len) }.cast::<CVariantExcSummary>();
                let n = if k.is_null() {
                    0
                } else {
                    (len as usize / core::mem::size_of::<CVariantExcSummary>()) as c_int
                };
                (k, n)
            } else {
                (ptr::null_mut(), 0)
            };
            // SAFETY: updates `pin` fields and notifies pin cache.
            unsafe {
                (*pin_p).exc = kept;
                (*pin_p).nexc = nexc;
                (*pin_p).exc_read = true;
                sift_f2d_pin_sync_growth(pin);
            }
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe {
            *nexc_out = (*pin_p).nexc;
            *out_ptr = (*pin_p).exc.cast_const();
        }
        Ok(())
    })
}

pub(crate) unsafe fn pin_zones(
    rel: *mut c_void,
    pin: *mut c_void,
    col: c_int,
) -> Result<*const c_void, sift_host::SiftError> {
    let mut zones = core::ptr::null();
    crate::guard::host_try(|eb| unsafe { sift_rs_f2_pin_zones(rel, pin, col, &mut zones, eb) })?;
    Ok(zones)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_pin_zones`.
pub unsafe extern "C" fn sift_rs_f2_pin_zones(
    rel: *mut c_void,
    pin: *mut c_void,
    leaf: c_int,
    out_ptr: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *out_ptr = ptr::null() };
        let pin_p = pin.cast::<CSiftF2PartPin>();
        // SAFETY: `pin_p` and `pin_p->part` are valid.
        let part = unsafe { (*pin_p).part };
        // SAFETY: `part` points to a valid `SiftPart`.
        let hdr = unsafe { (*part).hdr };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let zs = unsafe { sift_f2d_part_section(part.cast::<c_void>(), SEC_ZONES) };
        let ng = hdr.ngranules;
        let ncols = hdr.ncols;
        if zs.is_null()
            || leaf < 0
            || leaf >= c_int::from(ncols)
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            || unsafe { (*zs).len } != u64::from(ncols) * u64::from(ng) * ZONE_SIZE
        {
            return Ok(());
        }
        // SAFETY: `pin_p` is valid.
        let mut zones = unsafe { (*pin_p).zones };
        if !zones.is_null() {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let z = unsafe { *zones.add(leaf as usize) };
            if !z.is_null() {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe {
                    sift_f2d_cache_stats_zone(true);
                    *out_ptr = z;
                }
                return Ok(());
            }
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { sift_f2d_cache_stats_zone(false) };
        // SAFETY: `pin_p` is valid.
        let cx = unsafe { (*pin_p).cx };
        let mut z: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe {
                sift_f2d_part_read_sec_kept_try(
                    rel,
                    part.cast::<c_void>(),
                    zs,
                    (leaf as u64) * u64::from(ng) * ZONE_SIZE,
                    u64::from(ng) * ZONE_SIZE,
                    cx,
                    &mut z,
                    eb,
                )
            }
        })?;
        if zones.is_null() {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            zones = unsafe {
                pg_alloc(
                    cx,
                    usize::from(ncols) * core::mem::size_of::<*mut c_void>(),
                    true,
                )
            }
            .cast::<*mut c_void>();
            // SAFETY: `pin_p` is writable.
            unsafe { (*pin_p).zones = zones };
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe {
            *zones.add(leaf as usize) = z;
            sift_f2d_pin_sync_growth(pin);
            *out_ptr = z;
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_pin_point`.
pub unsafe extern "C" fn sift_rs_f2_pin_point(
    rel: *mut c_void,
    pin: *mut c_void,
    out_ptr: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pin_p = pin.cast::<CSiftF2PartPin>();
        // SAFETY: `pin_p` points to a valid `SiftF2PartPin`.
        if !unsafe { (*pin_p).point_read } {
            // SAFETY: `pin_p` is valid.
            let (part, cx) = unsafe { ((*pin_p).part.cast::<c_void>(), (*pin_p).cx) };
            let mut p: *mut c_void = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { sift_f2d_point_dir_open_try(rel, part, cx, &mut p, eb) }
            })?;
            // SAFETY: updates `pin` fields and notifies pin cache.
            unsafe {
                (*pin_p).point = p;
                (*pin_p).point_read = true;
                sift_f2d_pin_sync_growth(pin);
            }
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *out_ptr = (*pin_p).point };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_pin_range_zone`.
pub unsafe extern "C" fn sift_rs_f2_pin_range_zone(
    rel: *mut c_void,
    pin: *mut c_void,
    g: u32,
    col: c_int,
    type_oid: u32,
    out_ptr: *mut *const CRangeZone,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pin_p = pin.cast::<CSiftF2PartPin>();
        // SAFETY: `pin_p` points to a valid `SiftF2PartPin`.
        if !unsafe { (*pin_p).range_zones_read } {
            // SAFETY: `pin_p` is valid.
            let part = unsafe { (*pin_p).part.cast::<c_void>() };
            let mut n: c_int = 0;
            let mut raw: *mut c_void = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { sift_f2d_range_zone_read_try(rel, part, &mut n, &mut raw, eb) }
            })?;
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let kept = unsafe {
                pin_keep(
                    pin_p,
                    raw,
                    (n as u64) * (core::mem::size_of::<CRangeZone>() as u64),
                )
            }
            .cast::<CRangeZone>();
            // SAFETY: updates `pin` fields and notifies pin cache.
            unsafe {
                (*pin_p).range_zones = kept.cast_const();
                (*pin_p).nrange_zones = n;
                (*pin_p).range_zones_read = true;
                sift_f2d_pin_sync_growth(pin);
            }
        }
        // SAFETY: `pin_p` is valid.
        let (rz_ptr, n) = unsafe { ((*pin_p).range_zones, (*pin_p).nrange_zones) };
        if rz_ptr.is_null() || n <= 0 {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { *out_ptr = ptr::null() };
            return Ok(());
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let rzs = unsafe { slice::from_raw_parts(rz_ptr, n as usize) };
        let found = rzs
            .binary_search_by(|z| z.granule.cmp(&g).then_with(|| z.col.cmp(&col)))
            .ok()
            .filter(|&i| rzs[i].type_oid == type_oid)
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            .map_or(ptr::null(), |i| unsafe { rz_ptr.add(i) });
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *out_ptr = found };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_pin_dyn`.
pub unsafe extern "C" fn sift_rs_f2_pin_dyn(
    rel: *mut c_void,
    pin: *mut c_void,
    out_ptr: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pin_p = pin.cast::<CSiftF2PartPin>();
        // SAFETY: `pin_p` points to a valid `SiftF2PartPin`.
        if !unsafe { (*pin_p).dyn_read } {
            // SAFETY: reads optional `SEC_DYN_JSONB` section from `pin`.
            let dyn_sec = unsafe { pin_read_optional_sec(rel, pin_p, SEC_DYN_JSONB)? };
            if let Some((_part, buf, len)) = dyn_sec {
                // SAFETY: `pin_p` is valid.
                let cx = unsafe { (*pin_p).cx };
                let mut dp: *mut c_void = ptr::null_mut();
                let res = crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    unsafe { sift_f2d_dyn_deserialize_in_try(cx, buf, len, &mut dp, eb) }
                });
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { pg_free(buf) };
                res?;
                // SAFETY: updates `pin->dyn` and notifies pin cache.
                unsafe {
                    (*pin_p).r#dyn = dp;
                    sift_f2d_pin_sync_growth(pin);
                }
            }
            // SAFETY: `pin_p` is writable.
            unsafe { (*pin_p).dyn_read = true };
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *out_ptr = (*pin_p).r#dyn };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_pin_daymask`.
pub unsafe extern "C" fn sift_rs_f2_pin_daymask(
    rel: *mut c_void,
    pin: *mut c_void,
    out_ptr: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pin_p = pin.cast::<CSiftF2PartPin>();
        // SAFETY: `pin_p` points to a valid `SiftF2PartPin`.
        if !unsafe { (*pin_p).daymask_read } {
            // SAFETY: reads optional `SEC_TIME_DAYMASK` section from `pin`.
            let dm_sec = unsafe { pin_read_optional_sec(rel, pin_p, SEC_TIME_DAYMASK)? };
            if let Some((part, blob, len)) = dm_sec {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let kept = unsafe { pin_keep(pin_p, blob, len) };
                // SAFETY: `pin_p` and `part` are valid.
                let (cx, ng) = unsafe { ((*pin_p).cx, (*part).hdr.ngranules) };
                let mut dm_ptr: *mut c_void = ptr::null_mut();
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { sift_f2d_daymask_open_into(kept, len, ng, cx, &mut dm_ptr) };
                if !dm_ptr.is_null() {
                    // SAFETY: `pin_p` is writable.
                    unsafe { (*pin_p).daymask = dm_ptr };
                }
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe { sift_f2d_pin_sync_growth(pin) };
            }
            // SAFETY: `pin_p` is writable.
            unsafe { (*pin_p).daymask_read = true };
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *out_ptr = (*pin_p).daymask };
        Ok(())
    })
}
