use crate::f2::storage::abi::base::{
    CColDef, CColPred, CColPromo, CDictEnc, CDictPredCache, CExtent, CGranuleDesc, CPartBuf, CPartDesc, CRangeZone,
    CSecDirEntry, CVariantExcSummary,
};
use crate::f2::storage::abi::consts::SIFT_SKIP_MAY_MATCH;

use crate::f2::storage::part::pin_scan::{
    sift_rs_f2_exc_blocks_part_pred, sift_rs_f2_exc_has_wide_blob, sift_rs_f2_pin_daymask, sift_rs_f2_pin_exc,
    sift_rs_f2_pin_point, sift_rs_f2_pin_range_zone, sift_rs_f2_pin_zones, sift_rs_f2_scan_pin,
};
use crate::f2::storage::part::preferred::{sift_rs_part_prefer_extents, sift_rs_part_release_preferred};
use crate::f2::storage::part::sec_comp::section_decoded_size;
use crate::f2::storage::part::skip_build::sift_rs_skip_build;
use crate::f2::storage::part::skip_probe::{
    CSkipQuery, CSkipReader, sift_rs_skip_check, sift_rs_skip_open, sift_rs_skip_probe_kind, sift_rs_skip_query,
};
use crate::f2::storage::part::tid::{
    CTidHashHit, CTidHashMatchFn, CTidHashProbe, sift_rs_tid_hash_find, sift_rs_tid_hash_probe,
};
use crate::f2::storage::part::vis::{sift_rs_part_inserts_visible, sift_rs_part_try_seal};
use crate::storage::part::base::api::section_of;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::*;
use sift_f2_part::tid::TidHashHdr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
pub unsafe extern "C" fn sift_part_prefer_extents(rel: *mut HostRel, ext: *const CExtent, n: c_int) {
    unsafe { pg_result(rel, || sift_rs_part_prefer_extents(&*rel, opt_slice(ext, n.max(0) as usize))) };
}
pub unsafe extern "C" fn sift_part_release_preferred(rel: *mut HostRel) {
    unsafe { pg_result(rel, || sift_rs_part_release_preferred(&*rel)) };
}
pub unsafe fn sift_part_inserts_visible(rel: &HostRel, part: &SiftPart, snap: Option<&sift_abi::HostSnap>) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), false, |out| {
            *out = sift_rs_part_inserts_visible(rel, &*part.as_ptr().cast(), snap)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_part_try_seal(rel: &HostRel, part_id: u32, d: &mut CPartDesc, hc: &mut SiftXidHorizonCache) -> bool {
    unsafe {
        pg_result_out(rel.as_ptr(), false, |out| {
            *out = sift_rs_part_try_seal(rel, part_id, d, Some(hc))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2_scan_pin(rel: *mut HostRel, d: *const CPartDesc, part_id: u32) -> *mut SiftF2PartPin {
    unsafe {
        pg_result_out(rel, ptr::null_mut(), |out| {
            *out = sift_rs_f2_scan_pin(&*rel, &*d, part_id)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_f2_exc_blocks_part_pred(
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    def: Option<&CColDef>,
    pred: &CColPred,
    ex: &[CVariantExcSummary],
    col: c_int,
) -> bool {
    unsafe {
        pg_result_out(rel.as_ptr(), false, |out| {
            *out = sift_rs_f2_exc_blocks_part_pred(rel, Some(part), def, Some(pred), ex, col)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_f2_exc_has_wide_blob(rel: &HostRel, part: &SiftPart) -> bool {
    unsafe {
        pg_result_out(rel.as_ptr(), false, |out| {
            *out = sift_rs_f2_exc_has_wide_blob(rel, &*part.as_ptr().cast())?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2_pin_exc(
    rel: *mut HostRel,
    pin: *mut SiftF2PartPin,
    nexc: *mut c_int,
) -> *const CVariantExcSummary {
    unsafe {
        pg_result_out(rel, ptr::null(), |out| {
            let ex = sift_rs_f2_pin_exc(&*rel, &mut *pin.cast())?;
            *nexc = ex.len() as c_int;
            *out = if ex.is_empty() { ptr::null() } else { ex.as_ptr() };
            Ok(())
        })
    }
}
pub unsafe fn sift_f2_pin_zones(rel: &HostRel, pin: &SiftF2PartPin, leaf: c_int) -> *const SiftZone {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), ptr::null(), |out| {
            *out =
                sift_rs_f2_pin_zones(rel, &mut *pin.as_ptr().cast(), leaf)?.map_or(ptr::null(), |z| z.as_ptr().cast());
            Ok(())
        })
    }
}
pub unsafe fn sift_f2_pin_point<'a>(rel: &HostRel, pin: &'a SiftF2PartPin) -> Option<&'a SiftPointDir> {
    unsafe {
        pg_result_out(rel.as_ptr(), ptr::null(), |out| {
            *out = sift_rs_f2_pin_point(rel, &mut *pin.as_ptr().cast())?.map_or(ptr::null(), ptr::from_ref);
            Ok(())
        })
        .as_ref()
    }
}
pub unsafe extern "C" fn sift_f2_pin_range_zone(
    rel: *mut HostRel,
    pin: *mut SiftF2PartPin,
    g: u32,
    col: c_int,
    type_oid: u32,
) -> *const CRangeZone {
    unsafe {
        pg_result_out(rel, ptr::null(), |out| {
            *out = sift_rs_f2_pin_range_zone(&*rel, &mut *pin.cast(), g, col, type_oid)?
                .map_or(ptr::null(), ptr::from_ref);
            Ok(())
        })
    }
}
pub unsafe fn sift_f2_pin_daymask<'a>(rel: &HostRel, pin: &'a SiftF2PartPin) -> Option<&'a SiftDaymask> {
    unsafe {
        pg_result_out(rel.as_ptr(), ptr::null(), |out| {
            *out = sift_rs_f2_pin_daymask(rel, &mut *pin.as_ptr().cast())?.map_or(ptr::null(), ptr::from_ref);
            Ok(())
        })
        .as_ref()
    }
}
pub unsafe fn sift_part_decoded_size(rel: &HostRel, part: &SiftPart, sec: &CSecDirEntry) -> u64 {
    unsafe {
        pg_result_out(rel.as_ptr(), 0u64, |out| {
            *out = section_decoded_size(
                rel,
                section_of(crate::storage::part::base::api::open_part(part.as_ptr().cast())?, (*sec).tag)?,
            )?;
            Ok(())
        })
    }
}
pub unsafe fn sift_tid_hash_find(
    rel: &HostRel,
    part: &SiftPart,
    nrows: u64,
    tid: u64,
    cached: &mut TidHashHdr,
) -> Result<Vec<CTidHashHit>, sift_host::SiftError> {
    unsafe {
        let found = sift_rs_tid_hash_find(
            rel,
            crate::storage::part::base::api::open_part(part.as_ptr().cast())?,
            nrows,
            tid,
            Some(cached),
        )?;
        Ok(found.to_vec())
    }
}
#[derive(Debug)]
pub struct SiftTidHashProbeArgs<'a> {
    pub rel: &'a HostRel,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub dir: *const CGranuleDesc,
    pub nrows: u64,
    pub tid: u64,
    pub probe: *mut CTidHashProbe,
    pub match_fn: CTidHashMatchFn,
    pub arg: *mut c_void,
}
pub unsafe fn sift_tid_hash_probe(
    SiftTidHashProbeArgs { rel, part, dir, nrows, tid, probe, match_fn, arg }: SiftTidHashProbeArgs<'_>,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel.as_ptr(), || {
            let part = crate::storage::part::base::api::open_part(part)?;
            let dir = sift_pg_base::guard::opt_slice(dir, part.ngranules() as usize);
            sift_rs_tid_hash_probe(rel, part, dir, nrows, tid, &mut *probe, |g, r| match_fn(arg, g, r))
        });
    }
}
pub unsafe extern "C" fn sift_skip_build(
    rows: *const SiftRows,
    gstart: *const c_int,
    ng: c_int,
    dicts: *const *const CDictEnc,
    promos: *const CColPromo,
    aux: *const SiftAuxBudget,
    out_buf: *mut CPartBuf,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            let Some(rows) = rows.cast::<crate::storage::abi::structs::CSiftRows>().as_ref() else { return Ok(()) };
            let ncols = rows.ncols as usize;
            *out = sift_rs_skip_build(
                rows,
                sift_pg_base::guard::opt_slice(gstart, ng.max(0) as usize + 1),
                sift_pg_base::guard::opt_slice(dicts.cast(), ncols),
                sift_pg_base::guard::opt_slice(promos.cast(), ncols),
                aux.cast::<crate::storage::meta::aux_budget::SiftAuxBudget>().as_ref(),
                &mut *out_buf,
            )?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_skip_open(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> *mut CSkipReader {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, ptr::null_mut(), |out| {
            let found = sift_rs_skip_open(sift_pg_col::host::types::PartReader::borrow(&*rel, part)?)?;
            *out = found.map_or(ptr::null_mut(), |r| r.into_raw());
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_skip_check(rel: *mut HostRel, part: *const sift_pg_col::host::types::CSiftPart) {
    unsafe { pg_result(rel, || sift_rs_skip_check(sift_pg_col::host::types::PartReader::borrow(&*rel, part)?)) };
}
pub unsafe extern "C" fn sift_skip_query(
    r: *const CSkipReader,
    def: *const sift_abi::ffi::CSiftColDef,
    p: *const CColPred,
    dict: *const CDictPredCache,
    ps: *mut SiftPredSet,
) -> *mut CSkipQuery {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let (Some(reader), Some(def), Some(pred)) =
                (r.as_ref(), def.cast::<sift_pg_base::abi::sift_types::SiftColDef>().as_ref(), p.as_ref())
            else {
                return Ok(());
            };
            *out = sift_rs_skip_query(
                reader,
                def,
                pred,
                dict.cast::<crate::storage::abi::base::CDictPredCache>().as_ref(),
                ps.as_ref(),
            )?
            .map_or(ptr::null_mut(), |q| q.into_raw());
            Ok(())
        })
    }
}
pub unsafe fn sift_skip_probe_kind(
    rel: &HostRel,
    part: &SiftPart,
    r: &mut CSkipReader,
    q: &CSkipQuery,
    g: u32,
    no_nulls: bool,
    kind_out: Option<&mut c_int>,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), SIFT_SKIP_MAY_MATCH, |out| {
            let mut dummy = 0;
            *out = sift_rs_skip_probe_kind(
                sift_pg_col::host::types::PartReader::borrow(rel, part.as_ptr().cast())?,
                r,
                q,
                g,
                no_nulls,
                kind_out.unwrap_or(&mut dummy),
            )?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_skip_probe(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    r: *mut CSkipReader,
    q: *const CSkipQuery,
    g: u32,
    no_nulls: bool,
) -> c_int {
    unsafe { sift_skip_probe_kind(&*rel, &*part.cast(), &mut *r, &*q, g, no_nulls, None) }
}
