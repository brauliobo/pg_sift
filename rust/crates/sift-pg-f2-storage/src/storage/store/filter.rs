use crate::f2::storage::abi::base::{CColDef, CColPred, CDictPredCache};
use crate::f2::storage::abi::granule::CGranulePartDict;
use crate::f2::storage::abi::structs::{CColView, CSiftF2PartPin};
use crate::f2::storage::build::scan::op_dispatch::sift_dict_pred_prepare;
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::meta::lazy::{SiftLazyFilter, SiftLfOps};
use crate::f2::storage::part::point_dir::{CPointCands, CPointDir};
use crate::f2::storage::part::skip_probe::{CSkipQuery, CSkipReader};
use crate::f2::storage::root::api::{sift_dyn_find_subcol, sift_dyn_part_attno};
use crate::host::{
    sift_cfilt_compile, sift_granule_exc_payload, sift_granule_filter_compressed_live_ex, sift_granule_str_codes,
    sift_granule_tags,
};
use crate::storage::store::op_dispatch_scan::skip_kind_is_bloom;
use crate::storage::store::types_scan::{CSiftDynStats, CSiftPartDict};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::SiftGranuleView;
use sift_host::SiftError;
pub(super) unsafe fn active_filters(
    filter: *mut SiftLazyFilter,
    active: *mut u64,
    granule: u32,
    nrows: u32,
) -> Result<u64, SiftError> {
    // SAFETY: caller supplies live `filter` and writable `active` bitmask for `nrows`.
    unsafe {
        pg_try(move || {
            u64::from(crate::f2::storage::meta::lazy::sift_lf_granule(filter, granule, nrows, active).n_active)
        })
    }
}
pub(super) unsafe fn filter_compressed(
    view: *const SiftGranuleView,
    filter: *const u8,
    active: *const u64,
    mask: *mut u64,
    recheck: *mut u64,
) -> Result<(c_int, bool), SiftError> {
    // SAFETY: caller supplies live granule `view`, compiled `filter`, and row bitmasks.
    unsafe {
        pg_try(move || {
            let mut recheck_needed = false;
            let status = sift_granule_filter_compressed_live_ex(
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
pub(super) unsafe fn prepare_dict(pred: *const c_void, dict: &CSiftPartDict) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller supplies a live predicate and `dict` with valid dictionary arrays.
    unsafe { pg_try(move || sift_dict_pred_prepare(pred.cast(), dict.n, dict.off, dict.bytes).cast()) }
}
pub(super) unsafe fn prepare_fsst(pred: *const c_void, dict: &CSiftPartDict) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller supplies a live predicate and `dict` with a valid FSST table.
    unsafe {
        pg_try(move || {
            sift_pg_col::gran::tramps::gran_result_out(None, core::ptr::null_mut(), |out| {
                *out = crate::storage::granule::filter::fsst::fsst_pred_prepare_impl(dict.fsst, &*pred.cast())?.cast();
                Ok(())
            })
        })
    }
}
pub(super) unsafe fn open_skip(
    rel: &HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `rel` is open and caller guarantees `part` is a live `CSiftPart`.
    unsafe { pg_try(move || crate::f2::storage::root::trampolines::sift_skip_open(rel.as_ptr(), part).cast()) }
}
pub(super) unsafe fn skip_query(
    skip: *mut CSkipReader,
    def: *const CColDef,
    pred: *const CColPred,
    cache: *const CDictPredCache,
    set: *mut u8,
) -> Result<*mut CSkipQuery, SiftError> {
    // SAFETY: caller supplies live skip reader, column definition, predicate, and predicate set.
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::trampolines::sift_skip_query(skip, def.cast(), pred, cache, set.cast())
        })
    }
}
pub(super) unsafe fn probe_skip(
    rel: &HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    skip: *mut CSkipReader,
    query: *mut sift_pg_sys::pg::Query,
    granule: u32,
    no_nulls: bool,
) -> Result<(c_int, bool), SiftError> {
    // SAFETY: `rel` is open and caller supplies live `part`, `skip`, and `query`.
    unsafe {
        pg_try(move || {
            let mut sk = 0;
            let status = crate::f2::storage::root::trampolines::sift_skip_probe_kind(
                rel,
                part,
                skip,
                query.cast(),
                granule,
                no_nulls,
                &mut sk,
            );
            (status, skip_kind_is_bloom(sk))
        })
    }
}
pub(super) unsafe fn point_dir(rel: &HostRel, pin: *mut CSiftF2PartPin) -> Result<*mut CPointDir, SiftError> {
    // SAFETY: `rel` is open and caller supplies a live `pin`.
    unsafe {
        pg_try(move || crate::f2::storage::root::trampolines::sift_f2_pin_point(rel, pin.cast()).cast_mut().cast())
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn point_candidates(
    rel: &HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    dir: *const CPointDir,
    schema: *mut sift_abi::handles::SiftColSchema,
    preds: *const CColPred,
    cx: *mut sift_abi::HostMemCtx,
    count: c_int,
    cands_out: *mut CPointCands,
) -> Result<bool, SiftError> {
    // SAFETY: `rel` is open and caller supplies live part/directory/schema/predicates/context pointers.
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
pub(super) unsafe fn next_candidate(candidates: *const CPointCands, granule: u32) -> Result<u64, SiftError> {
    // SAFETY: caller supplies a live `CPointCands`.
    unsafe {
        pg_try(move || {
            u64::from(crate::f2::storage::part::point_dir::candidates::sift_point_cands_next(candidates, granule))
        })
    }
}
pub(super) unsafe fn candidate_rows(
    candidates: *const CPointCands,
    dst: &mut [u16],
    granule: u32,
) -> Result<c_int, SiftError> {
    let (ptr, len) = (dst.as_mut_ptr(), dst.len() as c_int);
    // SAFETY: caller supplies a live `CPointCands` and writable `dst` row slice.
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::point_dir::candidates::sift_point_cands_rows(candidates, granule, ptr, len)
        })
    }
}
pub(super) unsafe fn verify_rows(
    candidates: *const CPointCands,
    view: *const SiftGranuleView,
    rows: &mut [u16],
) -> Result<c_int, SiftError> {
    let (ptr, len) = (rows.as_mut_ptr(), rows.len() as c_int);
    // SAFETY: caller supplies live `candidates` and `view`; `rows` is writable for `rows.len()` entries.
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::point_dir::candidates::sift_point_cands_verify(candidates, view.cast(), ptr, len)
        })
    }
}
pub(super) unsafe fn seed_filter(
    rel: &HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    desc: *mut sift_abi::PgTupleDesc,
    preds: *mut c_void,
    filter: *mut c_void,
    count: c_int,
) -> Result<(), SiftError> {
    // SAFETY: `rel` is open and caller supplies live part, descriptor, predicates, and filter pointers.
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::marks::sift_f2_seed_filter(rel, part, desc.cast(), preds.cast(), count, filter);
        })
    }
}
pub(super) unsafe fn pin_dynamic(rel: &HostRel, pin: *mut c_void) -> Result<*mut c_void, SiftError> {
    // SAFETY: `rel` is open and caller supplies a live `pin`.
    unsafe { pg_try(move || crate::f2::storage::root::trampolines::sift_f2_pin_dyn(rel, pin).cast_mut()) }
}
pub(super) unsafe fn dynamic_stats(part: &sift_abi::handles::SiftDynPart) -> Result<(i16, CSiftDynStats), SiftError> {
    // SAFETY: caller supplies a live dynamic part pointer.
    unsafe {
        pg_try(move || {
            let s = crate::f2::storage::root::api::sift_dyn_part_stats(part.as_ptr());
            (sift_dyn_part_attno(part.as_ptr().cast()), s)
        })
    }
}
pub(super) unsafe fn find_subcol(part: &sift_abi::handles::SiftDynPart, key: &[u8]) -> Result<c_int, SiftError> {
    // SAFETY: caller supplies a live dynamic part pointer and readable `key` bytes.
    unsafe { pg_try(move || sift_dyn_find_subcol(part.as_ptr(), key.as_ptr().cast(), key.len() as u32)) }
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn zone_admits(
    rel: &HostRel,
    schema: *mut sift_abi::handles::SiftColSchema,
    pin: *mut c_void,
    zone: *mut c_void,
    exc: *mut c_void,
    phys: *mut c_void,
    nexc: c_int,
    granule: u32,
    nrows: u32,
) -> Result<bool, SiftError> {
    // SAFETY: `rel` is open and caller supplies live schema, pin, zone, and exception pointers.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::host::sift_f2_zone_admits(
                rel.as_ptr(),
                schema.cast(),
                pin.cast(),
                zone.cast(),
                granule,
                nrows,
                exc,
                nexc,
                phys.cast(),
            )
        })?
    }
}
pub(super) unsafe fn pred_row(
    def: *const CColDef,
    pred: *const CColPred,
    set: *mut u8,
    view: *const SiftGranuleView,
    row: c_int,
) -> Result<c_int, SiftError> {
    // SAFETY: caller supplies live column definition, predicate, set, and view pointers.
    unsafe {
        Ok(sift_pg_base::pg::pg_try_call(move || {
            crate::host::sift_f2_pred_row(def.cast(), pred.cast(), set.cast(), view.cast(), row)
        })?? as c_int)
    }
}
pub(super) unsafe fn refuse_int(
    def: *const CColDef,
    pred: *const CColPred,
    view: *const SiftGranuleView,
    rows: *mut u64,
    count: c_int,
) -> Result<bool, SiftError> {
    // SAFETY: caller supplies live definition, predicate, view, and writable row bitmask.
    unsafe { pg_try(move || crate::host::sift_f2_pred_int_refuse(def.cast(), pred.cast(), view.cast(), count, rows)) }
}
pub(super) unsafe fn exc_payload(
    view: *const SiftGranuleView,
    phys: c_int,
    row: c_int,
) -> Result<(*mut c_char, u64), SiftError> {
    // SAFETY: caller supplies a live granule `view`.
    unsafe {
        pg_try(move || {
            let mut len = 0u32;
            let payload = sift_granule_exc_payload(view.cast(), phys, row, &mut len).cast_mut();
            (payload, u64::from(len))
        })
    }
}
pub(super) unsafe fn string_codes(
    view: *mut sift_pg_col::host::types::CGranuleView,
    codes: *mut u32,
    nulls: *mut bool,
    dict: *mut *const CGranulePartDict,
    phys: c_int,
) -> Result<bool, SiftError> {
    // SAFETY: caller supplies live granule `view` and output arrays sized for the granule.
    unsafe { pg_try(move || sift_granule_str_codes(view, phys, codes, nulls, dict.cast())) }
}
pub(super) unsafe fn tags(
    view: *mut sift_pg_col::host::types::CGranuleView,
    dst: *mut u8,
    phys: c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller supplies live granule `view` and writable `dst` sized for the granule.
    unsafe {
        pg_try(move || {
            let _ = sift_granule_tags(view, phys, dst.cast());
        })
    }
}
pub(super) unsafe fn decode_view(
    def: *const CColDef,
    view: *mut sift_pg_col::host::types::CGranuleView,
    rows: &[u16],
    phys: c_int,
    nrows: u32,
    want_codes: bool,
) -> Result<CColView, SiftError> {
    let row_ptr = if rows.is_empty() { ptr::null() } else { rows.as_ptr() };
    // SAFETY: caller supplies live column definition and granule `view`.
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::view::sift_f2_decode_view(
                def.cast(),
                view,
                phys,
                nrows as c_int,
                want_codes,
                row_ptr,
                rows.len() as c_int,
            )
        })
    }
}
pub(super) unsafe fn decode_elems(
    def: *const CColDef,
    view: *mut sift_pg_col::host::types::CGranuleView,
    elems: *const u8,
    dst: *mut u8,
    phys: c_int,
    nelems: c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller supplies live definition, view, element list, and destination `CColView`.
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
pub(super) unsafe fn compile_filter(
    filter: *mut u8,
    def: *const CColDef,
    pred: *const CColPred,
) -> Result<bool, SiftError> {
    // SAFETY: caller supplies writable `filter` and live `def`/`pred`.
    unsafe { pg_try(move || sift_cfilt_compile(filter.cast(), def.cast(), pred.cast())) }
}
pub(super) unsafe fn init_filter(
    filter: *mut SiftLazyFilter,
    ops: *const SiftLfOps,
    arg: *mut c_void,
    init: *const u8,
    count: c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller supplies live `filter`, `ops`, and `count` conjunct descriptors.
    unsafe {
        pg_try(move || {
            crate::f2::storage::meta::lazy::sift_lf_init(filter, ops, arg, init.cast(), count, false);
        })
    }
}
pub(super) fn unsupported_column(col: &str) -> Result<(), SiftError> {
    use crate::f2::storage::tier::policy::{PG_ERROR, POLICY_UNSUPPORTED, pg_ereport};
    pg_ereport(
        PG_ERROR,
        POLICY_UNSUPPORTED,
        &format!("a part of the table holds column \"{col}\" in a form the aggregate does not read"),
        Some("VACUUM (FREEZE) the table to rewrite its old parts, or run the statement with sift.enable_agg = off."),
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
pub(super) unsafe fn wide(
    store: *mut sift_pg_table::types::CSiftF2Store,
    rel: &HostRel,
    reference: *const c_char,
    cx: *mut sift_abi::HostMemCtx,
    attno: c_int,
    len: u64,
) -> Result<(*mut c_void, u64), SiftError> {
    // SAFETY: `rel` is open and caller supplies live `store`, `reference` bytes, and memory context.
    unsafe {
        pg_try(move || {
            let mut bytes = 0u64;
            let data = crate::storage::store::types::sift_store_wide(
                store.cast(),
                rel.as_ptr(),
                reference,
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
    // SAFETY: scalar `value` and `scale` require no pointer preconditions.
    unsafe {
        pg_try(move || {
            let mut bytes = 0u64;
            let data = crate::storage::store::types::sift_store_numeric(value, scale, &mut bytes);
            (data, bytes)
        })
    }
}
pub(super) fn numeric_exception(payload: &[u8], cx: sift_pg_base::pg::McxtRef<'_>) -> Result<*mut c_void, SiftError> {
    // SAFETY: `payload` is readable for `payload.len()` bytes and caller supplies a live memory context.
    unsafe {
        pg_try(move || {
            crate::storage::store::types::sift_store_numeric_exception(
                payload.as_ptr().cast(),
                payload.len() as u64,
                cx.as_ptr(),
            )
        })
    }
}
