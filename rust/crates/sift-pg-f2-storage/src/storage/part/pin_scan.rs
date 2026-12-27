//! Live C-ABI cutover for `src/col/f2/part/pin_scan.c`.

use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_BOOL,
    SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER, SIFT_COLTAG_UNKNOWN,
};
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::pg_result_out;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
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

fn pred_short_noncontainer_str(pred: &CColPred) -> bool {
    if pred.op != (SIFT_COL_CMP_EQ as i32) && pred.op != (SIFT_COL_CMP_IN as i32) {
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if def.is_null() || pred.is_null() {
            return true;
        }
        let pr = &*pred;
        if pr.exc_pass {
            return true;
        }
        match pr.op as u32 {
            SIFT_COL_CMP_EQ | SIFT_COL_CMP_LT | SIFT_COL_CMP_LE | SIFT_COL_CMP_GT
            | SIFT_COL_CMP_GE | SIFT_COL_CMP_IN => {}
            _ => return true,
        }
        let col_type = sift_f2d_col_def_type(def.cast::<c_void>());
        let store = sift_f2d_col_def_store(def.cast::<c_void>());
        if col_type == (SIFT_COLT_BOOL as i32) {
            return (cls.tag_mask
                & ((1u16 << SIFT_COLTAG_BOOLEAN) | (1u16 << SIFT_COLTAG_UNKNOWN)))
                != 0
                || (cls.flags & EXC_CLS_WIDE_BLOB) != 0;
        }
        if matches!(store as u8, SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8) {
            return (cls.tag_mask & ((1u16 << SIFT_COLTAG_NUMBER) | (1u16 << SIFT_COLTAG_UNKNOWN)))
                != 0
                || (cls.flags & EXC_CLS_WIDE_BLOB) != 0;
        }
        if store == (SIFT_COLS_STR as i32) && pred_short_noncontainer_str(pr) {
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
}

unsafe fn pin_keep(pin: &mut CSiftF2PartPin, read_ptr: *mut c_void, len: u64) -> *mut c_void {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if read_ptr.is_null() {
            return ptr::null_mut();
        }
        let cx = pin.cx;
        let kept = pg_alloc(cx, (len as usize).max(1), false);
        if !kept.is_null() && len > 0 {
            ptr::copy_nonoverlapping(read_ptr.cast::<u8>(), kept, len as usize);
        }
        pg_free(read_ptr);
        kept.cast::<c_void>()
    }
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
pub unsafe fn sift_rs_f2_scan_pin(
    rel: *mut HostRel,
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
pub unsafe extern "C" fn sift_f2_exc_blocks_pred(
    rel: *mut HostRel,
    pin: *mut c_void,
    part: *const sift_pg_col::host::types::CSiftPart,
    def: *const CColDef,
    pred: *const CColPred,
    ex: *const CVariantExcSummary,
    nex: c_int,
    g: u32,
    col: c_int,
) -> bool {
    unsafe {
        pg_result_out(rel, false, |b| {
            sift_rs_f2_exc_blocks_pred(rel, pin, part, def, pred, ex, nex, g, col, b)
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2_exc_blocks_pred(
    rel: *mut HostRel,
    pin: *mut c_void,
    part: *const sift_pg_col::host::types::CSiftPart,
    def: *const CColDef,
    pred: *const CColPred,
    ex: *const CVariantExcSummary,
    nex: c_int,
    g: u32,
    col: c_int,
    out_blocks: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if ex.is_null() || nex <= 0 {
            *out_blocks = false;
            return Ok(());
        }
        let eslice = slice::from_raw_parts(ex, nex as usize);
        let Some(idx) = exc_find_idx(eslice, g, col) else {
            *out_blocks = false;
            return Ok(());
        };
        if part.is_null() {
            *out_blocks = true;
            return Ok(());
        }
        let hdr = (*part).hdr;
        if hdr.version < SIFT_PARTHDR_VERSION_2_1 {
            *out_blocks = true;
            return Ok(());
        }
        if (eslice[idx].class_flags & SIFT_EXC_CLS_VALID) != 0 {
            let cls = exc_class_from_flags(eslice[idx].class_flags);
            *out_blocks = class_blocks_pred(&cls, def, pred);
            return Ok(());
        }
        let pin_p = pin.cast::<CSiftF2PartPin>();
        if !pin_p.is_null() {
            let pr = &mut *pin_p;
            let pin_exc = pr.exc.cast_const();
            let pin_nexc = pr.nexc;
            if ptr::eq(ex, pin_exc) && (idx as c_int) < pin_nexc {
                let mut cache = pr.exc_class.cast::<ExcClassEntry>();
                if cache.is_null() {
                    let bytes = (pin_nexc.max(1) as usize) * core::mem::size_of::<ExcClassEntry>();
                    cache = pg_alloc(pr.cx, bytes, true).cast::<ExcClassEntry>();
                    pr.exc_class = cache.cast::<c_void>();
                    sift_f2d_pin_sync_growth(pin);
                }
                let ent = &mut *cache.add(idx);
                if (ent.flags & EXC_CLS_LOADED) == 0 {
                    let gdir = pr.gdir.cast_const();
                    let mut tm = 0u16;
                    let fl = sift_pg_base::guard::host_out(0u8, |output, eb| {
                        sift_f2d_part_classify_exc_try(rel, part, gdir, g, col, &mut tm, output, eb)
                    })?;
                    *ent = ExcClassEntry {
                        tag_mask: tm,
                        flags: fl,
                        pad: 0,
                    };
                }
                *out_blocks = class_blocks_pred(ent, def, pred);
                return Ok(());
            }
        }
        let mut owned_gdir = ptr::null_mut();
        let gdir = if !pin_p.is_null() {
            (*pin_p).gdir.cast_const()
        } else {
            host_result!(sift_f2d_part_granule_dir_try(rel, part, &mut owned_gdir))?;
            owned_gdir.cast_const()
        };
        let mut tm = 0u16;
        let mut fl = 0u8;
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_f2d_part_classify_exc_try(rel, part, gdir, g, col, &mut tm, &mut fl, &mut eb);
        if !owned_gdir.is_null() {
            pg_free(owned_gdir.cast::<c_void>());
        }
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let cls = ExcClassEntry {
            tag_mask: tm,
            flags: fl,
            pad: 0,
        };
        *out_blocks = class_blocks_pred(&cls, def, pred);
        Ok(())
    }
}

/// # Safety
/// Caller upholds the pointer contract of `sift_f2_exc_blocks_part_pred`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f2_exc_blocks_part_pred(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    def: *const CColDef,
    pred: *const CColPred,
    ex: *const CVariantExcSummary,
    nex: c_int,
    col: c_int,
    out_blocks: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out_blocks = false;
        if ex.is_null() || nex <= 0 {
            return Ok(());
        }
        let eslice = slice::from_raw_parts(ex, nex as usize);
        let mut gdir = ptr::null_mut();
        let mut blocked = false;
        let mut res_err: Option<sift_host::SiftError> = None;

        for e in eslice {
            if c_int::from(e.col) != col {
                continue;
            }
            if part.is_null() || (*part).hdr.version < SIFT_PARTHDR_VERSION_2_1 {
                blocked = true;
                break;
            }
            if (e.class_flags & SIFT_EXC_CLS_VALID) != 0 {
                let cls = exc_class_from_flags(e.class_flags);
                if class_blocks_pred(&cls, def, pred) {
                    blocked = true;
                    break;
                }
                continue;
            }
            let cls = match classify_exc_lazy(rel, part, &mut gdir, e.granule, col) {
                Ok(c) => c,
                Err(err_val) => {
                    res_err = Some(err_val);
                    break;
                }
            };
            if class_blocks_pred(&cls, def, pred) {
                blocked = true;
                break;
            }
        }
        if !gdir.is_null() {
            pg_free(gdir.cast::<c_void>());
        }
        if let Some(e) = res_err {
            return Err(e);
        }
        *out_blocks = blocked;
        Ok(())
    }
}

unsafe fn classify_exc_lazy(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    gdir: &mut *mut CGranuleDesc,
    granule: u32,
    col: c_int,
) -> Result<ExcClassEntry, sift_host::SiftError> {
    if gdir.is_null() {
        // SAFETY: loads granule directory under `SIFT_HOST_TRY`.
        unsafe { host_result!(sift_f2d_part_granule_dir_try(rel, part, gdir)) }?;
    }

    let (tm, fl) = sift_pg_base::guard::host_out((0u16, 0u8), |(tm, fl), eb| {
        // SAFETY: classifies exception entry under `SIFT_HOST_TRY`.
        unsafe { sift_f2d_part_classify_exc_try(rel, part, *gdir, granule, col, tm, fl, eb) }
    })?;
    Ok(ExcClassEntry {
        tag_mask: tm,
        flags: fl,
        pad: 0,
    })
}

unsafe fn pin_read_optional_sec(
    rel: *mut HostRel,
    pin: &mut CSiftF2PartPin,
    tag: u16,
) -> Result<Option<(*const CSiftPart, *mut c_void, u64)>, sift_host::SiftError> {
    // SAFETY: `pin` points to a valid `SiftF2PartPin`.
    let part = pin.part.cast_const();
    // SAFETY: checks whether section `tag` is present in `part`.
    if unsafe { sift_f2d_part_section(part, tag) }.is_null() {
        return Ok(None);
    }

    let (buf, len) = sift_pg_base::guard::host_out((ptr::null_mut(), 0u64), |(buf, len), eb| {
        // SAFETY: reads section `tag` under `SIFT_HOST_TRY`.
        unsafe { sift_f2d_part_read_sec_try(rel, part, tag, len, buf, eb) }
    })?;
    if buf.is_null() || len == 0 {
        return Ok(None);
    }
    Ok(Some((part, buf, len)))
}

/// # Safety
/// Caller upholds the pointer contract of `sift_f2_exc_has_wide_blob`.
pub unsafe fn sift_rs_f2_exc_has_wide_blob(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out_has: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out_has = false;
        let mut raw = ptr::null_mut();
        let mut len = 0u64;
        let mut eb = SiftErrBuf::zeroed();
        let st =
            sift_f2d_part_read_sec_try(rel, part, SEC_VARIANT_EXC, &mut len, &mut raw, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if raw.is_null() || len == 0 {
            return Ok(());
        }
        let nex = (len as usize) / core::mem::size_of::<CVariantExcSummary>();
        let eslice = slice::from_raw_parts(raw.cast::<CVariantExcSummary>(), nex);
        let mut gdir = ptr::null_mut();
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
            let cls = match classify_exc_lazy(rel, part, &mut gdir, e.granule, c_int::from(e.col)) {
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

        pg_free(gdir.cast::<c_void>());
        pg_free(raw);

        if let Some(e) = res_err {
            return Err(e);
        }
        *out_has = found;
        Ok(())
    }
}

/// # Safety
/// Caller upholds the pointer contract of `sift_f2_pin_exc`.
pub unsafe fn sift_rs_f2_pin_exc(
    rel: *mut HostRel,
    pin: *mut c_void,
    nexc_out: *mut c_int,
    out_ptr: *mut *const CVariantExcSummary,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pin_p = pin.cast::<CSiftF2PartPin>();
        if !(*pin_p).exc_read {
            let (kept, nexc) = if let Some((_part, raw, len)) =
                pin_read_optional_sec(rel, &mut *(pin_p), SEC_VARIANT_EXC)?
            {
                let k = pin_keep(&mut *(pin_p), raw, len).cast::<CVariantExcSummary>();
                let n = if k.is_null() {
                    0
                } else {
                    (len as usize / core::mem::size_of::<CVariantExcSummary>()) as c_int
                };
                (k, n)
            } else {
                (ptr::null_mut(), 0)
            };

            (*pin_p).exc = kept;
            (*pin_p).nexc = nexc;
            (*pin_p).exc_read = true;
            sift_f2d_pin_sync_growth(pin);
        }

        *nexc_out = (*pin_p).nexc;
        *out_ptr = (*pin_p).exc.cast_const();

        Ok(())
    }
}

pub(crate) unsafe fn pin_zones(
    rel: *mut HostRel,
    pin: *mut c_void,
    col: c_int,
) -> Result<*const c_void, sift_host::SiftError> {
    let mut zones = core::ptr::null();
    unsafe { sift_rs_f2_pin_zones(rel, pin, col, &mut zones) }?;
    Ok(zones)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_pin_zones`.
pub unsafe fn sift_rs_f2_pin_zones(
    rel: *mut HostRel,
    pin: *mut c_void,
    leaf: c_int,
    out_ptr: *mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out_ptr = ptr::null();
        let pin_p = pin.cast::<CSiftF2PartPin>();
        let part = (*pin_p).part;
        let hdr = (*part).hdr;
        let zs = sift_f2d_part_section(part, SEC_ZONES);
        let ng = hdr.ngranules;
        let ncols = hdr.ncols;
        if zs.is_null()
            || leaf < 0
            || leaf >= c_int::from(ncols)
            || (*zs).len != u64::from(ncols) * u64::from(ng) * ZONE_SIZE
        {
            return Ok(());
        }
        let mut zones = (*pin_p).zones;
        if !zones.is_null() {
            let z = *zones.add(leaf as usize);
            if !z.is_null() {
                sift_f2d_cache_stats_zone(true);
                *out_ptr = z;

                return Ok(());
            }
        }
        sift_f2d_cache_stats_zone(false);
        let cx = (*pin_p).cx;
        let mut z = ptr::null_mut();

        sift_f2d_part_read_sec_kept_try(
            rel,
            part,
            zs,
            (leaf as u64) * u64::from(ng) * ZONE_SIZE,
            u64::from(ng) * ZONE_SIZE,
            cx,
            &mut z,
        )?;
        if zones.is_null() {
            zones = pg_alloc(
                cx,
                usize::from(ncols) * core::mem::size_of::<*mut c_void>(),
                true,
            )
            .cast::<*mut c_void>();
            (*pin_p).zones = zones;
        }

        *zones.add(leaf as usize) = z;
        sift_f2d_pin_sync_growth(pin);
        *out_ptr = z;

        Ok(())
    }
}

/// # Safety
/// Caller upholds the pointer contract of `sift_f2_pin_point`.
pub unsafe fn sift_rs_f2_pin_point(
    rel: *mut HostRel,
    pin: *mut c_void,
    out_ptr: *mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pin_p = pin.cast::<CSiftF2PartPin>();
        if !(*pin_p).point_read {
            let (part, cx) = ((*pin_p).part.cast::<c_void>(), (*pin_p).cx);
            let p = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                sift_f2d_point_dir_open_try(rel, part.cast(), cx, output, eb)
            })?;

            (*pin_p).point = p;
            (*pin_p).point_read = true;
            sift_f2d_pin_sync_growth(pin);
        }
        *out_ptr = (*pin_p).point;
        Ok(())
    }
}

/// # Safety
/// Caller upholds the pointer contract of `sift_f2_pin_range_zone`.
pub unsafe fn sift_rs_f2_pin_range_zone(
    rel: *mut HostRel,
    pin: *mut c_void,
    g: u32,
    col: c_int,
    type_oid: u32,
    out_ptr: *mut *const CRangeZone,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pin_p = pin.cast::<CSiftF2PartPin>();
        if !(*pin_p).range_zones_read {
            let part = (*pin_p).part.cast::<c_void>();
            let mut n: c_int = 0;
            let mut raw = ptr::null_mut();
            sift_f2d_range_zone_read_try(rel, part, &mut n, &mut raw)?;
            let kept = pin_keep(
                &mut *(pin_p),
                raw,
                (n as u64) * (core::mem::size_of::<CRangeZone>() as u64),
            )
            .cast::<CRangeZone>();

            (*pin_p).range_zones = kept.cast_const();
            (*pin_p).nrange_zones = n;
            (*pin_p).range_zones_read = true;
            sift_f2d_pin_sync_growth(pin);
        }
        let (rz_ptr, n) = ((*pin_p).range_zones, (*pin_p).nrange_zones);
        if rz_ptr.is_null() || n <= 0 {
            *out_ptr = ptr::null();
            return Ok(());
        }
        let rzs = slice::from_raw_parts(rz_ptr, n as usize);
        let found = rzs
            .binary_search_by(|z| z.granule.cmp(&g).then_with(|| z.col.cmp(&col)))
            .ok()
            .filter(|&i| rzs[i].type_oid == type_oid)
            .map_or(ptr::null(), |i| rz_ptr.add(i));
        *out_ptr = found;
        Ok(())
    }
}

/// # Safety
/// Caller upholds the pointer contract of `sift_f2_pin_dyn`.
pub unsafe fn sift_rs_f2_pin_dyn(
    rel: *mut HostRel,
    pin: *mut c_void,
    out_ptr: *mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pin_p = pin.cast::<CSiftF2PartPin>();
        if !(*pin_p).dyn_read {
            let dyn_sec = pin_read_optional_sec(rel, &mut *(pin_p), SEC_DYN_JSONB)?;
            if let Some((_part, buf, len)) = dyn_sec {
                let cx = (*pin_p).cx;
                let mut dp = ptr::null_mut();
                let res = sift_f2d_dyn_deserialize_in_try(cx, buf, len, &mut dp);
                pg_free(buf);
                res?;

                (*pin_p).r#dyn = dp;
                sift_f2d_pin_sync_growth(pin);
            }
            (*pin_p).dyn_read = true;
        }
        *out_ptr = (*pin_p).r#dyn;
        Ok(())
    }
}

/// # Safety
/// Caller upholds the pointer contract of `sift_f2_pin_daymask`.
pub unsafe fn sift_rs_f2_pin_daymask(
    rel: *mut HostRel,
    pin: *mut c_void,
    out_ptr: *mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pin_p = pin.cast::<CSiftF2PartPin>();
        if !(*pin_p).daymask_read {
            let dm_sec = pin_read_optional_sec(rel, &mut *(pin_p), SEC_TIME_DAYMASK)?;
            if let Some((part, blob, len)) = dm_sec {
                let kept = pin_keep(&mut *(pin_p), blob, len);
                let (cx, ng) = ((*pin_p).cx, (*part).hdr.ngranules);
                let mut dm_ptr = ptr::null_mut();
                sift_f2d_daymask_open_into(kept, len, ng, cx, &mut dm_ptr);
                if !dm_ptr.is_null() {
                    (*pin_p).daymask = dm_ptr;
                }
                sift_f2d_pin_sync_growth(pin);
            }
            (*pin_p).daymask_read = true;
        }
        *out_ptr = (*pin_p).daymask;
        Ok(())
    }
}
