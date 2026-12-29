use crate::f2::storage::abi::base::{CColDef, CColPred, CDictPredCache, CVariantExcSummary};
use crate::f2::storage::abi::granule::CGranulePartDict;
use crate::f2::storage::abi::structs::CSiftF2PartPin;
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::meta::lazy::{SiftLazyFilter, SiftLfOps};
use crate::f2::storage::part::point_dir::{CPointCands, CPointDir};
use crate::f2::storage::part::skip_probe::{CSkipQuery, CSkipReader};
use crate::f2::storage::root::api::{sift_dyn_find_subcol, sift_dyn_part_attno};
use crate::storage::store::op_dispatch_scan::skip_kind_is_bloom;
use crate::storage::store::types_scan::{CSiftDynStats, CSiftPartDict};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftDynPart, SiftDynZone, SiftGranuleView};
use sift_host::SiftError;
#[inline]
unsafe fn sift_dyn_part_stats(p: *const SiftDynPart) -> CSiftDynStats {
    let s = unsafe { crate::f2::storage::root::api::sift_dyn_part_stats(p.cast()) };
    unsafe { ptr::read((&raw const s)) }
}
#[inline]
unsafe fn sift_dyn_subcol_zone(p: *const SiftDynPart, subcol: c_int, g: u32) -> *const SiftDynZone {
    unsafe { crate::f2::storage::root::api::sift_dyn_subcol_zone(p.cast(), subcol, g).cast() }
}
use crate::f2::storage::build::scan::op_dispatch::{
    sift_dict_pred_prepare, sift_fsst_pred_prepare, sift_part_dict_load,
};
use crate::host::sift_cfilt_compile;
use crate::host::sift_granule_filter_compressed_live_ex;
#[inline]
unsafe fn sift_granule_exc_payload(
    v: *const SiftGranuleView,
    col: c_int,
    i: c_int,
    len: *mut u32,
) -> *const c_char {
    unsafe { crate::host::sift_granule_exc_payload(v.cast(), col, i, len) }
}
use crate::host::sift_granule_str_codes;
use crate::host::sift_granule_tags;
pub(super) fn active_filters(
    filter: *mut SiftLazyFilter,
    active: *mut u64,
    granule: u64,
    nrows: u64,
) -> Result<u64, SiftError> {
    unsafe {
        pg_try(move || {
            u64::from(
                crate::f2::storage::meta::lazy::sift_lf_granule(
                    filter,
                    granule as u32,
                    nrows as u32,
                    active,
                )
                .n_active,
            )
        })
    }
}
pub(super) fn filter_compressed(
    view: *const SiftGranuleView,
    filter: *const u8,
    active: *const u64,
    mask: *mut u64,
    recheck: *mut u64,
) -> Result<(c_int, bool), SiftError> {
    unsafe {
        pg_try(move || {
            let mut recheck_needed: bool = false;
            let status: c_int = sift_granule_filter_compressed_live_ex(
                view.cast(),
                filter.cast(),
                active,
                mask,
                recheck,
                &mut recheck_needed,
            );
            (status, recheck_needed)
        })
    }
}
pub(super) fn load_dict(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    col: c_int,
    kind: c_int,
) -> Result<*mut c_void, SiftError> {
    unsafe { pg_try(move || sift_part_dict_load(rel, part, col, kind).cast_mut().cast()) }
}
pub(super) fn prepare_dict(
    pred: *mut c_void,
    part: *mut sift_pg_col::host::types::CSiftPart,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            let dict = &*part.cast::<CSiftPartDict>();
            let cache: *mut c_void =
                sift_dict_pred_prepare(pred.cast(), dict.n, dict.off, dict.bytes).cast();
            cache
        })
    }
}
pub(super) fn prepare_fsst(
    pred: *mut c_void,
    part: *mut sift_pg_col::host::types::CSiftPart,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            let dict = &*part.cast::<CSiftPartDict>();
            let cache = sift_fsst_pred_prepare(dict.fsst, pred);
            cache
        })
    }
}
pub(super) fn open_skip(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || crate::f2::storage::root::trampolines::sift_skip_open(rel, part).cast())
    }
}
pub(super) fn skip_query(
    skip: *mut CSkipReader,
    def: *const CColDef,
    pred: *const CColPred,
    cache: *const CDictPredCache,
    set: *mut u8,
) -> Result<*mut CSkipQuery, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::trampolines::sift_skip_query(
                skip,
                def.cast(),
                pred,
                cache,
                set.cast(),
            )
        })
    }
}
pub(super) fn probe_skip(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    skip: *mut CSkipReader,
    query: *mut sift_abi::handles::Query,
    granule: u64,
    no_nulls: bool,
) -> Result<(c_int, bool), SiftError> {
    unsafe {
        pg_try(move || {
            let mut sk: c_int = 0;
            let status: c_int = crate::f2::storage::root::trampolines::sift_skip_probe_kind(
                rel,
                part,
                skip,
                query.cast(),
                granule as u32,
                no_nulls,
                &mut sk,
            );
            let bloom: bool = skip_kind_is_bloom(sk);
            (status, bloom)
        })
    }
}
pub(super) fn point_dir(
    rel: *mut sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
) -> Result<*mut CPointDir, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::trampolines::sift_f2_pin_point(rel, pin.cast())
                .cast_mut()
                .cast()
        })
    }
}

pub(super) fn point_candidates(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    dir: *const CPointDir,
    schema: *mut sift_abi::handles::SiftColSchema,
    preds: *const CColPred,
    cx: *mut sift_abi::HostMemCtx,
    count: c_int,
    cands_out: *mut CPointCands,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::point_dir::candidates::sift_point_dir_cands(
                rel,
                part,
                dir.cast(),
                schema.cast(),
                preds,
                count,
                cx,
                cands_out,
            )
        })
    }
}
pub(super) fn next_candidate(
    candidates: *const CPointCands,
    granule: u64,
) -> Result<u64, SiftError> {
    unsafe {
        pg_try(move || {
            u64::from(
                crate::f2::storage::part::point_dir::candidates::sift_point_cands_next(
                    candidates,
                    granule as u32,
                ),
            )
        })
    }
}
pub(super) fn candidate_rows(
    candidates: *const CPointCands,
    dst: *mut u8,
    granule: u64,
    limit: c_int,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::point_dir::candidates::sift_point_cands_rows(
                candidates,
                granule as u32,
                dst.cast(),
                limit,
            )
        })
    }
}
pub(super) fn verify_rows(
    candidates: *const CPointCands,
    view: *const SiftGranuleView,
    rows: *mut u16,
    count: c_int,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::point_dir::candidates::sift_point_cands_verify(
                candidates,
                view.cast(),
                rows,
                count,
            )
        })
    }
}
pub(super) fn seed_filter(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    desc: *mut sift_abi::PgTupleDesc,
    preds: *mut c_void,
    filter: *mut c_void,
    count: c_int,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::marks::sift_f2_seed_filter(
                rel,
                part,
                desc.cast(),
                preds.cast(),
                count,
                filter,
            );
        })
    }
}
pub(super) fn pin_dynamic(
    rel: *mut sift_abi::HostRel,
    pin: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || crate::f2::storage::root::trampolines::sift_f2_pin_dyn(rel, pin).cast_mut())
    }
}
pub(super) fn dynamic_stats(
    part: *mut sift_pg_col::host::types::CSiftPart,
    stats: *mut CSiftDynStats,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            *stats = sift_dyn_part_stats(part.cast());
            let attno: c_int = c_int::from(sift_dyn_part_attno(part.cast()));
            attno
        })
    }
}
pub(super) fn find_subcol(
    part: *mut sift_pg_col::host::types::CSiftPart,
    key: *mut u8,
    len: u64,
) -> Result<c_int, SiftError> {
    unsafe { pg_try(move || sift_dyn_find_subcol(part.cast(), key.cast(), len as u32)) }
}
pub(super) fn subcol_zone(
    part: *mut sift_pg_col::host::types::CSiftPart,
    subcol: c_int,
    granule: u64,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || sift_dyn_subcol_zone(part.cast(), subcol, granule as u32).cast_mut())
            .map(|ptr| ptr.cast())
    }
}

pub(super) fn zone_admits(
    rel: *mut sift_abi::HostRel,
    schema: *mut sift_abi::handles::SiftColSchema,
    pin: *mut c_void,
    zone: *mut c_void,
    exc: *mut c_void,
    phys: *mut c_void,
    nexc: c_int,
    granule: u64,
    nrows: u64,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_f2_zone_admits(
                rel,
                schema.cast(),
                pin.cast(),
                zone.cast(),
                granule as u32,
                nrows as u32,
                exc,
                nexc,
                phys.cast(),
            )
        })
    }
}

pub(super) fn blocks_pred(
    rel: *mut sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
    part: *mut sift_pg_col::host::types::CSiftPart,
    def: *const CColDef,
    pred: *const CColPred,
    exc: *const CVariantExcSummary,
    nexc: c_int,
    granule: u64,
    leaf: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::pin_scan::sift_f2_exc_blocks_pred(
                crate::f2::storage::part::pin_scan::SiftF2ExcBlocksPredArgs {
                    rel,
                    pin: pin.cast(),
                    part,
                    def,
                    pred,
                    ex: exc,
                    nex: nexc,
                    g: granule as u32,
                    col: leaf,
                },
            )
        })
    }
}
pub(super) fn pred_row(
    def: *const CColDef,
    pred: *const CColPred,
    set: *mut u8,
    view: *const SiftGranuleView,
    row: c_int,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_f2_pred_row(def.cast(), pred.cast(), set.cast(), view.cast(), row)
                as c_int
        })
    }
}
pub(super) fn refuse_int(
    def: *const CColDef,
    pred: *const CColPred,
    view: *const SiftGranuleView,
    rows: *mut u64,
    count: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_f2_pred_int_refuse(def.cast(), pred.cast(), view.cast(), count, rows)
        })
    }
}
pub(super) fn exc_payload(
    view: *const SiftGranuleView,
    phys: c_int,
    row: c_int,
) -> Result<(*mut c_char, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut len: u32 = 0;
            let payload = sift_granule_exc_payload(view, phys, row, &mut len).cast_mut();
            let length: u64 = u64::from(len);
            (payload, length)
        })
    }
}
pub(super) fn string_codes(
    view: *mut sift_pg_col::host::types::CGranuleView,
    codes: *mut u32,
    nulls: *mut bool,
    dict: *mut *const CGranulePartDict,
    phys: c_int,
) -> Result<bool, SiftError> {
    unsafe { pg_try(move || sift_granule_str_codes(view, phys, codes, nulls, dict.cast())) }
}
pub(super) fn tags(
    view: *mut sift_pg_col::host::types::CGranuleView,
    dst: *mut u8,
    phys: c_int,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let _ = sift_granule_tags(view, phys, dst.cast());
        })
    }
}
pub(super) fn decode_view(
    def: *const CColDef,
    view: *mut sift_pg_col::host::types::CGranuleView,
    rows: *const u16,
    dst: *mut crate::f2::storage::abi::structs::CColView,
    phys: c_int,
    nsparse: c_int,
    nrows: u64,
    want_codes: bool,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            *dst = crate::f2::storage::root::view::sift_f2_decode_view(
                def.cast(),
                view,
                phys,
                nrows as c_int,
                want_codes,
                rows,
                nsparse,
            );
        })
    }
}
pub(super) fn decode_payloads(
    view: *mut sift_pg_col::host::types::CGranuleView,
    dst: *mut u8,
    phys: c_int,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::view::sift_f2_decode_payloads(view, phys, dst.cast());
        })
    }
}
pub(super) fn decode_elems(
    def: *const CColDef,
    view: *mut sift_pg_col::host::types::CGranuleView,
    elems: *const u8,
    dst: *mut u8,
    phys: c_int,
    nelems: c_int,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::view::sift_f2_decode_elem_view(
                def.cast(),
                view,
                phys,
                elems.cast(),
                nelems,
                dst.cast(),
            );
        })
    }
}
pub(super) fn compile_filter(
    filter: *mut u8,
    def: *const CColDef,
    pred: *const CColPred,
) -> Result<bool, SiftError> {
    unsafe { pg_try(move || sift_cfilt_compile(filter.cast(), def.cast(), pred.cast())) }
}
pub(super) fn init_filter(
    filter: *mut SiftLazyFilter,
    ops: *const SiftLfOps,
    arg: *mut c_void,
    init: *const u8,
    count: c_int,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::meta::lazy::sift_lf_init(
                filter,
                ops,
                arg,
                init.cast(),
                count,
                false,
            );
        })
    }
}
pub(super) fn unsupported_column(name: *mut core::ffi::c_char) -> Result<(), SiftError> {
    use crate::f2::storage::tier::policy::{PG_ERROR, POLICY_UNSUPPORTED, pg_ereport};
    let col = if name.is_null() {
        ""
    } else {
        unsafe { core::ffi::CStr::from_ptr(name.cast()) }
            .to_str()
            .unwrap_or("")
    };
    pg_ereport(
        PG_ERROR,
        POLICY_UNSUPPORTED,
        &format!(
            "a part of the table holds column \"{col}\" in a form the aggregate does not read"
        ),
        Some(
            "VACUUM (FREEZE) the table to rewrite its old parts, or run the statement with sift.enable_agg = off.",
        ),
    )
}
pub(super) fn numeric_nan() -> Result<(), SiftError> {
    use crate::f2::storage::tier::policy::{PG_ERROR, POLICY_UNSUPPORTED, pg_ereport};
    pg_ereport(
        PG_ERROR,
        POLICY_UNSUPPORTED,
        "a numeric NaN cannot be aggregated on the stored values",
        Some("Run the statement with sift.enable_agg = off."),
    )
}
pub(super) fn undecidable_qual() -> Result<(), SiftError> {
    use crate::f2::storage::tier::policy::{PG_ERROR, POLICY_UNSUPPORTED, pg_ereport};
    pg_ereport(
        PG_ERROR,
        POLICY_UNSUPPORTED,
        "a qual of the aggregate cannot be decided on the stored values",
        Some("Run the statement with sift.enable_agg = off: the heap decides such a qual."),
    )
}
pub(super) fn wide(
    store: *mut sift_pg_table::types::CSiftF2Store,
    rel: *mut sift_abi::HostRel,
    reference: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    attno: c_int,
    len: u64,
) -> Result<(*mut c_void, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut bytes: u64 = 0;
            let data = crate::storage::store::types::sift_store_wide(
                store.cast(),
                rel,
                reference.cast(),
                cx,
                attno,
                len,
                &mut bytes,
            );
            (data, bytes)
        })
    }
}
pub(super) fn numeric(value: i64, scale: c_int) -> Result<(*mut c_void, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut bytes: u64 = 0;
            let data = crate::storage::store::types::sift_store_numeric(value, scale, &mut bytes);
            (data, bytes)
        })
    }
}
pub(super) fn numeric_exception(
    payload: *mut u8,
    len: u64,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            crate::storage::store::types::sift_store_numeric_exception(payload.cast(), len, cx)
        })
    }
}
