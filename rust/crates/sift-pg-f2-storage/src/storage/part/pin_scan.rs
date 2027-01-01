use crate::c::CAbiHost;
use crate::f2::storage::abi::base::{
    CColDef, CColPred, CGranuleDesc, CPartDesc, CRangeZone, CVariantExcSummary, SEC_DYN_JSONB, SEC_TIME_DAYMASK,
    SEC_VARIANT_EXC, SEC_ZONES, pg_alloc, pg_free, sift_f2d_cache_stats_zone, sift_f2d_col_def_store,
    sift_f2d_col_def_type, sift_f2d_daymask_open_into, sift_f2d_part_classify_exc_try, sift_f2d_part_granule_dir_try,
    sift_f2d_part_read_sec_try, sift_f2d_part_section, sift_f2d_pin_open_scan_try, sift_f2d_pin_sync_growth,
    sift_f2d_range_zone_read_try,
};
use crate::f2::storage::abi::granule::CZone;
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPart};
use crate::f2::storage::part::base::api::section_of;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COLS_F4,
    SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER,
    SIFT_COLTAG_UNKNOWN,
};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::tags::SIFT_PARTHDR_VERSION_2_1;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned};
use sift_shred::dyn_jsonb::DynPart;
const EXC_CLS_LOADED: u8 = 1 << 0;
const EXC_CLS_WIDE_BLOB: u8 = 1 << 1;
const EXC_CLS_SHORT_STR: u8 = 1 << 2;
use crate::f2::storage::abi::consts::SIFT_EXC_CLS_VALID;
const SIFT_EXC_CLS_TAG_MASK: u16 = 1023;
use crate::f2::storage::abi::consts::{SIFT_EXC_CLS_SHORT_STR, SIFT_EXC_CLS_WIDE_BLOB, SIFT_SHRED_DEFAULT_TEXT};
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
    ex.binary_search_by(|e| e.granule.cmp(&g).then_with(|| i32::from(e.col).cmp(&col))).ok()
}
#[inline]
fn exc_class_from_flags(cf: u16) -> ExcClassEntry {
    ExcClassEntry {
        tag_mask: cf & SIFT_EXC_CLS_TAG_MASK,
        flags: EXC_CLS_LOADED
            | if (cf & SIFT_EXC_CLS_WIDE_BLOB) != 0 { EXC_CLS_WIDE_BLOB } else { 0 }
            | if (cf & SIFT_EXC_CLS_SHORT_STR) != 0 { EXC_CLS_SHORT_STR } else { 0 },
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
    let vals = unsafe { sift_pg_base::guard::opt_slice(pred.vals, pred.nvals.max(0) as usize) };
    for v in vals {
        if v.len >= SIFT_SHRED_DEFAULT_TEXT {
            return false;
        }
        let sp = core::ptr::with_exposed_provenance::<u8>(v.v_bits as usize);
        if v.len > 0 && !sp.is_null() {
            let b0 = unsafe { *sp };
            if b0 == b'{' || b0 == b'[' {
                return false;
            }
        }
    }
    true
}
fn class_blocks_pred(cls: &ExcClassEntry, def: Option<&CColDef>, pred: Option<&CColPred>) -> bool {
    let (Some(def), Some(pr)) = (def, pred) else {
        return true;
    };
    if pr.exc_pass {
        return true;
    }
    match pr.op as u32 {
        SIFT_COL_CMP_EQ | SIFT_COL_CMP_LT | SIFT_COL_CMP_LE | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE | SIFT_COL_CMP_IN => {}
        _ => return true,
    }
    let (col_type, store) = unsafe {
        (sift_f2d_col_def_type(ptr::from_ref(def).cast()), sift_f2d_col_def_store(ptr::from_ref(def).cast()))
    };
    if col_type == (SIFT_COLT_BOOL as i32) {
        return (cls.tag_mask & ((1u16 << SIFT_COLTAG_BOOLEAN) | (1u16 << SIFT_COLTAG_UNKNOWN))) != 0
            || (cls.flags & EXC_CLS_WIDE_BLOB) != 0;
    }
    if matches!(store as u8, SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8) {
        return (cls.tag_mask & ((1u16 << SIFT_COLTAG_NUMBER) | (1u16 << SIFT_COLTAG_UNKNOWN))) != 0
            || (cls.flags & EXC_CLS_WIDE_BLOB) != 0;
    }
    if store == (SIFT_COLS_STR as i32) && pred_short_noncontainer_str(pr) {
        if (cls.tag_mask
            & ((1u16 << SIFT_COLTAG_UNKNOWN) | (1u16 << SIFT_COLTAG_NUMBER) | (1u16 << SIFT_COLTAG_BOOLEAN)))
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
unsafe fn pin_keep(pin: &mut CSiftF2PartPin, read_ptr: *mut u8, len: u64) -> *mut u8 {
    unsafe {
        if read_ptr.is_null() {
            return ptr::null_mut();
        }
        let cx = pin.cx;
        let kept = pg_alloc(cx.as_ref(), (len as usize).max(1), false);
        if !kept.is_null() && len > 0 {
            sift_pg_base::guard::copy_opt(read_ptr.cast::<u8>(), kept, len as usize);
        }
        pg_free(read_ptr);
        kept.cast()
    }
}
pub unsafe extern "C" fn sift_f2_exc_has(ex: *const CVariantExcSummary, nex: c_int, g: u32, col: c_int) -> bool {
    if ex.is_null() || nex <= 0 {
        return false;
    }
    let slice = unsafe { sift_pg_base::guard::opt_slice(ex, nex.max(0) as usize) };
    exc_find_idx(slice, g, col).is_some()
}
pub unsafe fn sift_rs_f2_scan_pin(
    rel: &HostRel,
    d: *const CPartDesc,
    part_id: u32,
    out_pin: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out_pin = ptr::null_mut();
            *out_pin = sift_f2d_pin_open_scan_try(rel, d, part_id)?;
            Ok(())
        })
    }
}
#[derive(Debug)]
pub struct SiftF2ExcBlocksPredArgs {
    pub rel: *mut HostRel,
    pub pin: *mut sift_abi::handles::SiftF2PartPin,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub def: *const CColDef,
    pub pred: *const CColPred,
    pub ex: *const CVariantExcSummary,
    pub nex: c_int,
    pub g: u32,
    pub col: c_int,
}
pub unsafe fn sift_f2_exc_blocks_pred(
    SiftF2ExcBlocksPredArgs { rel, pin, part, def, pred, ex, nex, g, col }: SiftF2ExcBlocksPredArgs,
) -> bool {
    unsafe {
        pg_result_out(rel, false, |b| {
            *b = sift_rs_f2_exc_blocks_pred(
                &*rel,
                pin.cast::<CSiftF2PartPin>().as_mut(),
                part.as_ref(),
                def.as_ref(),
                pred.as_ref(),
                sift_pg_base::guard::opt_slice(ex, nex.max(0) as usize),
                g,
                col,
            )?;
            Ok(())
        })
    }
}

pub unsafe fn sift_rs_f2_exc_blocks_pred(
    rel: &HostRel,
    pin: Option<&mut CSiftF2PartPin>,
    part: Option<&sift_pg_col::host::types::CSiftPart>,
    def: Option<&CColDef>,
    pred: Option<&CColPred>,
    ex: &[CVariantExcSummary],
    g: u32,
    col: c_int,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if ex.is_empty() {
            return Ok(false);
        }
        let Some(idx) = exc_find_idx(ex, g, col) else {
            return Ok(false);
        };
        let Some(part_ref) = part else {
            return Ok(true);
        };
        let part = ptr::from_ref(part_ref);
        if part_ref.hdr().version < SIFT_PARTHDR_VERSION_2_1 {
            return Ok(true);
        }
        if (ex[idx].class_flags & SIFT_EXC_CLS_VALID) != 0 {
            let cls = exc_class_from_flags(ex[idx].class_flags);
            return Ok(class_blocks_pred(&cls, def, pred));
        }
        if let Some(pr) = pin {
            let gdir = pr.gdir.cast_const();
            let pin_exc = pr.exc.cast_const();
            let pin_nexc = pr.nexc;
            if ptr::eq(ex.as_ptr(), pin_exc) && (idx as c_int) < pin_nexc {
                let mut cache = pr.exc_class.cast::<ExcClassEntry>();
                if cache.is_null() {
                    let bytes = (pin_nexc.max(1) as usize) * core::mem::size_of::<ExcClassEntry>();
                    cache = pg_alloc(pr.cx.as_ref(), bytes, true).cast::<ExcClassEntry>();
                    pr.exc_class = cache.cast();
                    sift_f2d_pin_sync_growth(ptr::from_mut(pr).cast());
                }
                let ent = &mut sift_pg_base::guard::opt_slice_mut(cache, pin_nexc as usize)[idx];
                if (ent.flags & EXC_CLS_LOADED) == 0 {
                    let (tm, fl) = sift_f2d_part_classify_exc_try(rel, part, gdir, g, col)?;
                    *ent = ExcClassEntry { tag_mask: tm, flags: fl, pad: 0 };
                }
                return Ok(class_blocks_pred(ent, def, pred));
            }
            let (tm, fl) = sift_f2d_part_classify_exc_try(rel, part, gdir, g, col)?;
            let cls = ExcClassEntry { tag_mask: tm, flags: fl, pad: 0 };
            return Ok(class_blocks_pred(&cls, def, pred));
        }
        let owned_gdir = sift_f2d_part_granule_dir_try(rel, part)?;
        let cls_res = sift_f2d_part_classify_exc_try(rel, part, owned_gdir.cast_const(), g, col);
        if !owned_gdir.is_null() {
            pg_free(owned_gdir.cast::<u8>());
        }
        let (tm, fl) = cls_res?;
        let cls = ExcClassEntry { tag_mask: tm, flags: fl, pad: 0 };
        Ok(class_blocks_pred(&cls, def, pred))
    }
}

pub unsafe fn sift_rs_f2_exc_blocks_part_pred(
    rel: &HostRel,
    part: Option<&sift_pg_col::host::types::CSiftPart>,
    def: Option<&CColDef>,
    pred: Option<&CColPred>,
    ex: &[CVariantExcSummary],
    col: c_int,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if ex.is_empty() {
            return Ok(false);
        }
        let mut gdir = ptr::null_mut();
        let mut blocked = false;
        let mut res_err: Option<sift_host::SiftError> = None;
        for e in ex {
            if c_int::from(e.col) != col {
                continue;
            }
            let Some(part_ref) = part else {
                blocked = true;
                break;
            };
            if part_ref.hdr().version < SIFT_PARTHDR_VERSION_2_1 {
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
            let cls = match classify_exc_lazy(rel, part_ref, &mut gdir, e.granule, col) {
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
            pg_free(gdir.cast::<u8>());
        }
        if let Some(e) = res_err {
            return Err(e);
        }
        Ok(blocked)
    }
}
unsafe fn classify_exc_lazy(
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    gdir: &mut *mut CGranuleDesc,
    granule: u32,
    col: c_int,
) -> Result<ExcClassEntry, sift_host::SiftError> {
    let part = ptr::from_ref(part);
    if gdir.is_null() {
        *gdir = unsafe { sift_f2d_part_granule_dir_try(rel, part)? };
    }
    let (tm, fl) = unsafe { sift_f2d_part_classify_exc_try(rel, part, *gdir, granule, col)? };
    Ok(ExcClassEntry { tag_mask: tm, flags: fl, pad: 0 })
}
unsafe fn pin_read_optional_sec(
    rel: &HostRel,
    pin: &mut CSiftF2PartPin,
    tag: u16,
) -> Result<Option<(*const CSiftPart, *mut u8, u64)>, sift_host::SiftError> {
    let part = pin.part.cast_const();
    if unsafe { sift_f2d_part_section(part, tag) }.is_null() {
        return Ok(None);
    }
    let (buf, len) = sift_pg_base::guard::host_out((ptr::null_mut(), 0u64), |(buf, len), eb| unsafe {
        sift_f2d_part_read_sec_try(rel.as_ptr(), part, tag, len, buf, eb)
    })?;
    if buf.is_null() || len == 0 {
        return Ok(None);
    }
    Ok(Some((part, buf.cast(), len)))
}
pub unsafe fn sift_rs_f2_exc_has_wide_blob(
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut raw = ptr::null_mut();
        let mut len = 0u64;
        sift_pg_base::host_result!(sift_f2d_part_read_sec_try(
            rel.as_ptr(),
            ptr::from_ref(part),
            SEC_VARIANT_EXC,
            &mut len,
            &mut raw
        ))?;
        if raw.is_null() || len == 0 {
            return Ok(false);
        }
        let nex = (len as usize) / core::mem::size_of::<CVariantExcSummary>();
        let eslice = {
            let ptr: *const CVariantExcSummary = raw.cast();
            sift_pg_base::guard::opt_slice(ptr, nex)
        };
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
        pg_free(gdir.cast::<u8>());
        pg_free(raw);
        if let Some(e) = res_err {
            return Err(e);
        }
        Ok(found)
    }
}
pub unsafe fn sift_rs_f2_pin_exc<'a>(
    rel: &HostRel,
    state: &'a mut CSiftF2PartPin,
) -> Result<&'a [CVariantExcSummary], sift_host::SiftError> {
    unsafe {
        if !state.exc_read {
            let (kept, nexc) = if let Some((_part, raw, len)) = pin_read_optional_sec(rel, state, SEC_VARIANT_EXC)? {
                let k = pin_keep(state, raw, len).cast::<CVariantExcSummary>();
                let n =
                    if k.is_null() { 0 } else { (len as usize / core::mem::size_of::<CVariantExcSummary>()) as c_int };
                (k, n)
            } else {
                (ptr::null_mut(), 0)
            };
            state.exc = kept;
            state.nexc = nexc;
            state.exc_read = true;
            sift_f2d_pin_sync_growth(ptr::from_mut(state).cast());
        }
        Ok(sift_pg_base::guard::opt_slice(state.exc.cast_const(), state.nexc.max(0) as usize))
    }
}
pub unsafe fn sift_rs_f2_pin_zones<'a>(
    rel: &HostRel,
    state: &'a mut CSiftF2PartPin,
    leaf: c_int,
) -> Result<Option<&'a [CZone]>, sift_host::SiftError> {
    unsafe {
        let part = state.part;
        let hdr = (&*part).hdr();
        let zs = sift_f2d_part_section(part, SEC_ZONES);
        let ng = hdr.ngranules;
        let ncols = hdr.ncols;
        if zs.is_null()
            || leaf < 0
            || leaf >= c_int::from(ncols)
            || (&*zs).len != u64::from(ncols) * u64::from(ng) * ZONE_SIZE
        {
            return Ok(None);
        }
        let mut zones = state.zones.cast::<*mut CZone>();
        if !zones.is_null() {
            let z = sift_pg_base::guard::opt_slice(zones, ncols as usize)[leaf as usize];
            if !z.is_null() {
                sift_f2d_cache_stats_zone(true);
                return Ok(Some(sift_pg_base::guard::opt_slice(z, ng as usize)));
            }
        }
        sift_f2d_cache_stats_zone(false);
        let cx = state.cx;
        let size = u64::from(ng) * ZONE_SIZE;
        let z = section_of(part, zs)?.read_kept(rel, leaf as u64 * size, size as usize, cx.as_ref())?.cast::<CZone>();
        if zones.is_null() {
            zones =
                pg_alloc(cx.as_ref(), usize::from(ncols) * core::mem::size_of::<usize>(), true).cast::<*mut CZone>();
            state.zones = zones.cast();
        }
        sift_pg_base::guard::opt_slice_mut(zones, ncols as usize)[leaf as usize] = z;
        sift_f2d_pin_sync_growth(ptr::from_mut(state).cast());
        if z.is_null() {
            return Ok(None);
        }
        Ok(Some(sift_pg_base::guard::opt_slice(z, ng as usize)))
    }
}
pub unsafe fn sift_rs_f2_pin_point<'a>(
    rel: &HostRel,
    state: &'a mut CSiftF2PartPin,
) -> Result<Option<&'a sift_abi::handles::SiftPointDir>, sift_host::SiftError> {
    unsafe {
        if !state.point_read {
            let (part, cx) = (state.part.cast::<u8>(), state.cx);
            let mut pd = ptr::null_mut();
            crate::f2::storage::part::point_dir::sift_rs_point_dir_open(rel, part.cast(), cx, &mut pd)?;
            state.point = pd.cast();
            state.point_read = true;
            sift_f2d_pin_sync_growth(ptr::from_mut(state).cast());
        }
        Ok(state.point.cast::<sift_abi::handles::SiftPointDir>().as_ref())
    }
}
pub unsafe fn sift_rs_f2_pin_range_zone<'a>(
    rel: &HostRel,
    state: &'a mut CSiftF2PartPin,
    g: u32,
    col: c_int,
    type_oid: u32,
) -> Result<Option<&'a CRangeZone>, sift_host::SiftError> {
    unsafe {
        if !state.range_zones_read {
            let part = crate::storage::part::base::api::open_part(state.part.cast())?;
            if let Some(zones) = sift_f2d_range_zone_read_try(rel, part)? {
                let len = core::mem::size_of_val(&*zones);
                state.nrange_zones = zones.len() as c_int;
                state.range_zones = pin_keep(state, zones.into_raw().cast(), len as u64).cast();
            }
            state.range_zones_read = true;
            sift_f2d_pin_sync_growth(ptr::from_mut(state).cast());
        }
        let (rz_ptr, n) = (state.range_zones, state.nrange_zones);
        if rz_ptr.is_null() || n <= 0 {
            return Ok(None);
        }
        let rzs = sift_pg_base::guard::opt_slice(rz_ptr, n.max(0) as usize);
        Ok(rzs
            .binary_search_by(|z| z.granule.cmp(&g).then_with(|| i32::from(z.col).cmp(&col)))
            .ok()
            .filter(|&i| rzs[i].type_oid == type_oid)
            .map(|i| &rzs[i]))
    }
}
/// The dynamic columns of a pinned part, read once. `None` when it has none or they do not decode.
///
/// # Safety
/// `pin` is a pinned part of `rel` that stays pinned for `'a`.
pub unsafe fn pin_dyn_part<'a>(
    rel: &HostRel,
    state: &'a mut CSiftF2PartPin,
) -> Result<Option<&'a DynPart>, sift_host::SiftError> {
    unsafe {
        if !state.dyn_read {
            if let Some((_, buf, len)) = pin_read_optional_sec(rel, state, SEC_DYN_JSONB)? {
                let part = DynPart::deserialize_with_host(sift_pg_base::guard::opt_slice(buf, len as usize), &CAbiHost);
                pg_free(buf);
                if let Ok(part) = part {
                    state.r#dyn = McxtRef::from_raw(state.cx).own(part)?.as_opaque();
                    sift_f2d_pin_sync_growth(ptr::from_mut(state).cast());
                }
            }
            state.dyn_read = true;
        }
        let part = state.r#dyn;
        if part.is_null() {
            return Ok(None);
        }
        Ok(PgOwned::<DynPart>::from_opaque(part)?.into_mut().map(|part| &*part))
    }
}
pub unsafe fn sift_rs_f2_pin_daymask<'a>(
    rel: &HostRel,
    state: &'a mut CSiftF2PartPin,
) -> Result<Option<&'a sift_abi::handles::SiftDaymask>, sift_host::SiftError> {
    unsafe {
        if !state.daymask_read {
            let dm_sec = pin_read_optional_sec(rel, state, SEC_TIME_DAYMASK)?;
            if let Some((part, blob, len)) = dm_sec {
                let kept = pin_keep(state, blob, len);
                let (cx, ng) = (state.cx, crate::f2::storage::granule::part::part_ngranules(&*part));
                let mut dm_ptr = ptr::null_mut();
                sift_f2d_daymask_open_into(kept.cast(), len, ng, cx, &mut dm_ptr);
                if !dm_ptr.is_null() {
                    state.daymask = dm_ptr;
                }
                sift_f2d_pin_sync_growth(ptr::from_mut(state).cast());
            }
            state.daymask_read = true;
        }
        Ok(state.daymask.cast::<sift_abi::handles::SiftDaymask>().as_ref())
    }
}
