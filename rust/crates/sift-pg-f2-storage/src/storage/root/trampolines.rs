use crate::f2::storage::abi::base::{
    CColDef, CColPred, CColPromo, CDictEnc, CDictPredCache, CExtent, CGranuleDesc, CPackedSlot,
    CPartBuf, CPartDesc, CRangeZone, CSecDirEntry, CVariantExcSummary,
};
use crate::f2::storage::abi::consts::SIFT_SKIP_MAY_MATCH;
use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::part::granule_state::{
    sift_rs_granule_state_ensure_compat, sift_rs_granule_state_read,
    sift_rs_granule_state_serialize_cols,
};
use crate::f2::storage::part::packed::sift_rs_pack_read;
use crate::f2::storage::part::pin_scan::{
    SiftRsF2ExcBlocksPartPredArgs, sift_rs_f2_exc_blocks_part_pred, sift_rs_f2_exc_has_wide_blob,
    sift_rs_f2_pin_daymask, sift_rs_f2_pin_dyn, sift_rs_f2_pin_exc, sift_rs_f2_pin_point,
    sift_rs_f2_pin_range_zone, sift_rs_f2_pin_zones, sift_rs_f2_scan_pin,
};
use crate::f2::storage::part::preferred::{
    sift_rs_part_prefer_extents, sift_rs_part_release_preferred,
};
use crate::f2::storage::part::sec_comp::sift_rs_part_decoded_size;
use crate::f2::storage::part::skip_build::{SiftRsSkipBuildArgs, sift_rs_skip_build};
use crate::f2::storage::part::skip_probe::{
    CSkipQuery, CSkipReader, SiftRsSkipProbeKindArgs, sift_rs_skip_check, sift_rs_skip_open,
    sift_rs_skip_probe_kind, sift_rs_skip_query,
};
use crate::f2::storage::part::tid::{
    CTidHashHit, CTidHashMatchFn, CTidHashProbe, SiftRsTidHashProbeArgs, sift_rs_tid_hash_find,
    sift_rs_tid_hash_probe,
};
use crate::f2::storage::part::vis::{sift_rs_part_inserts_visible, sift_rs_part_try_seal};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::*;
use sift_f2_part::granule_state::{GranuleColDigest, GranuleState};
use sift_f2_part::tid::TidHashHdr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
pub unsafe fn sift_granule_state_serialize_cols(
    entries: *const GranuleState,
    count: u32,
    cols: *const GranuleColDigest,
    col_count: u32,
    hdr_flags: u16,
    len_out: *mut u64,
) -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            sift_rs_granule_state_serialize_cols(
                entries, count, cols, col_count, hdr_flags, len_out, out,
            )
        })
    }
}
pub unsafe fn sift_granule_state_serialize(
    entries: *const GranuleState,
    count: u32,
    hdr_flags: u16,
    len_out: *mut u64,
) -> *mut c_void {
    unsafe { sift_granule_state_serialize_cols(entries, count, ptr::null(), 0, hdr_flags, len_out) }
}
pub unsafe fn sift_granule_state_read(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> *mut c_void {
    unsafe {
        pg_result_out(rel, ptr::null_mut(), |out| {
            sift_rs_granule_state_read(rel, part, out)
        })
    }
}
pub unsafe fn sift_granule_state_ensure_compat(rel: *mut HostRel) {
    unsafe { pg_result(rel, || sift_rs_granule_state_ensure_compat(rel)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pack_read(
    rel: *mut HostRel,
    slot: *const CPackedSlot,
    bytes: *const c_char,
    len: *mut u32,
) -> *mut c_char {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, ptr::null_mut(), |out| {
            sift_rs_pack_read(slot, bytes, len, out)
        })
    }
}
pub unsafe extern "C" fn sift_part_prefer_extents(
    rel: *mut HostRel,
    ext: *const CExtent,
    n: c_int,
) {
    unsafe { pg_result(rel, || sift_rs_part_prefer_extents(rel, ext, n)) };
}
pub unsafe extern "C" fn sift_part_release_preferred(rel: *mut HostRel) {
    unsafe { pg_result(rel, || sift_rs_part_release_preferred(rel)) };
}
pub unsafe extern "C" fn sift_part_inserts_visible(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    snap: *const sift_abi::HostSnap,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, false, |out| {
            sift_rs_part_inserts_visible(rel, part, snap, out)
        })
    }
}
pub unsafe extern "C" fn sift_part_try_seal(
    rel: *mut HostRel,
    part_id: u32,
    d: *mut CPartDesc,
    hc: *mut SiftXidHorizonCache,
) -> bool {
    unsafe {
        pg_result_out(rel, false, |out| {
            sift_rs_part_try_seal(rel, part_id, d, hc.cast(), out)
        })
    }
}
pub unsafe extern "C" fn sift_f2_scan_pin(
    rel: *mut HostRel,
    d: *const CPartDesc,
    part_id: u32,
) -> *mut SiftF2PartPin {
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            sift_rs_f2_scan_pin(rel, d, part_id, core::ptr::from_mut(out).cast(), eb)
        })
    }
}
pub unsafe fn sift_f2_exc_blocks_part_pred(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    def: *const CColDef,
    pred: *const CColPred,
    ex: *const CVariantExcSummary,
    nex: c_int,
    col: c_int,
) -> bool {
    unsafe {
        pg_result_out(rel, false, |out| {
            sift_rs_f2_exc_blocks_part_pred(SiftRsF2ExcBlocksPartPredArgs {
                rel,
                part,
                def,
                pred,
                ex: opt_slice(ex, nex as usize),
                nex,
                col,
                out_blocks: out,
            })
        })
    }
}
pub unsafe fn sift_f2_exc_has_wide_blob(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> bool {
    unsafe {
        pg_result_out(rel, false, |out| {
            sift_rs_f2_exc_has_wide_blob(rel, part, out)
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
            sift_rs_f2_pin_exc(rel, pin.cast(), nexc, out)
        })
    }
}
pub unsafe extern "C" fn sift_f2_pin_zones(
    rel: *mut HostRel,
    pin: *mut SiftF2PartPin,
    leaf: c_int,
) -> *const SiftZone {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, ptr::null(), |out| {
            sift_rs_f2_pin_zones(rel, pin.cast(), leaf, core::ptr::from_mut(out).cast())
        })
    }
}
pub unsafe extern "C" fn sift_f2_pin_point(
    rel: *mut HostRel,
    pin: *mut SiftF2PartPin,
) -> *const SiftPointDir {
    unsafe {
        pg_result_out(rel, ptr::null(), |out| {
            sift_rs_f2_pin_point(rel, pin.cast(), core::ptr::from_mut(out).cast())
        })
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
            sift_rs_f2_pin_range_zone(rel, pin.cast(), g, col, type_oid, out)
        })
    }
}
pub unsafe fn sift_f2_pin_dyn(rel: *mut HostRel, pin: *mut c_void) -> *const c_void {
    unsafe {
        pg_result_out(rel, ptr::null(), |out| {
            sift_rs_f2_pin_dyn(rel, pin.cast(), out)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_daymask(
    rel: *mut HostRel,
    pin: *mut SiftF2PartPin,
) -> *const SiftDaymask {
    unsafe {
        pg_result_out(rel, ptr::null(), |out| {
            sift_rs_f2_pin_daymask(rel, pin.cast(), core::ptr::from_mut(out).cast())
        })
    }
}
pub unsafe fn sift_part_decoded_size(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
) -> u64 {
    unsafe {
        pg_result_out(rel, 0u64, |out| {
            sift_rs_part_decoded_size(rel, part, &*sec, out)
        })
    }
}
pub unsafe fn sift_tid_hash_find(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    nrows: u64,
    tid: u64,
    cached: *mut TidHashHdr,
    hits: *mut *mut CTidHashHit,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, 0, |out| {
            sift_rs_tid_hash_find(rel, part, nrows, tid, cached, hits, out)
        })
    }
}
#[derive(Debug)]
pub struct SiftTidHashProbeArgs {
    pub rel: *mut HostRel,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub dir: *const CGranuleDesc,
    pub nrows: u64,
    pub tid: u64,
    pub probe: *mut CTidHashProbe,
    pub match_fn: CTidHashMatchFn,
    pub arg: *mut c_void,
}
pub unsafe fn sift_tid_hash_probe(
    SiftTidHashProbeArgs {
        rel,
        part,
        dir,
        nrows,
        tid,
        probe,
        match_fn,
        arg,
    }: SiftTidHashProbeArgs,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_tid_hash_probe(SiftRsTidHashProbeArgs {
                rel,
                part,
                dir,
                nrows,
                tid,
                probe,
                match_fn,
                arg,
            })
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
            sift_rs_skip_build(SiftRsSkipBuildArgs {
                rows: rows.cast(),
                gstart,
                ng_in: ng,
                dicts: dicts.cast(),
                promos: promos.cast(),
                aux: aux.cast(),
                out: out_buf,
                built_out: out,
            })
        })
    }
}
pub unsafe extern "C" fn sift_skip_open(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> *mut CSkipReader {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, ptr::null_mut(), |out| {
            sift_rs_skip_open(rel, part, out)
        })
    }
}
pub unsafe extern "C" fn sift_skip_check(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) {
    unsafe { pg_result(rel, || sift_rs_skip_check(rel, part)) };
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
            sift_rs_skip_query(r.cast(), def.cast(), p, dict.cast(), ps.cast(), out)
        })
    }
}
pub unsafe fn sift_skip_probe_kind(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    r: *mut CSkipReader,
    q: *const CSkipQuery,
    g: u32,
    no_nulls: bool,
    kind_out: *mut c_int,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, SIFT_SKIP_MAY_MATCH, |out| {
            sift_rs_skip_probe_kind(SiftRsSkipProbeKindArgs {
                rel,
                part,
                r,
                q,
                g,
                no_nulls,
                kind_out,
                verdict_out: out,
            })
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
    unsafe { sift_skip_probe_kind(rel, part, r, q, g, no_nulls, ptr::null_mut()) }
}
