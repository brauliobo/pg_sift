use crate::f2::storage::abi::base::{CColDef, CColPred, CDictPredCache};
use crate::f2::storage::abi::structs::{
    CColView, CSiftColSchema, CSiftF2PartPin, CSiftF2Store, CSiftPart, CSiftPartDesc,
};
use crate::f2::storage::build::scan::op_dispatch::sift_dict_pred_prepare;
use crate::f2::storage::build::scan::types::{CSiftCfiltPred, CSiftPointCands};
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::part::point_dir::CPointDir;
use crate::f2::storage::part::skip_probe::{CSkipQuery, CSkipReader};
use crate::host::{sift_cfilt_compile, sift_granule_exc_payload, sift_granule_str_codes, sift_granule_tags};
use crate::storage::store::op_dispatch_scan::skip_kind_is_bloom;
use crate::storage::store::types_scan::{CSiftGranuleDict, CSiftPartDict};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_f2_part::prune::SiftVariantExcSummary;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_col::host::types::CGranuleView;
pub(super) unsafe fn prepare_dict(pred: &CColPred, dict: &CSiftPartDict) -> Result<*mut c_void, SiftError> {
    let pred = ptr::from_ref(pred);
    // SAFETY: caller supplies a live predicate and `dict` with valid dictionary arrays.
    unsafe { pg_try(move || sift_dict_pred_prepare(pred.cast(), dict.n, dict.off, dict.bytes).cast()) }
}
pub(super) unsafe fn prepare_fsst(pred: &CColPred, dict: &CSiftPartDict) -> Result<*mut c_void, SiftError> {
    let pred: *const u8 = ptr::from_ref(pred).cast();
    // SAFETY: caller supplies a live predicate and `dict` with a valid FSST table.
    unsafe {
        pg_try(move || {
            sift_pg_col::gran::tramps::gran_result_out(None, core::ptr::null_mut(), |out| {
                *out =
                    crate::storage::granule::filter::fsst::fsst_pred_prepare_impl(&*dict.fsst.cast(), &*pred.cast())?
                        .cast();
                Ok(())
            })
        })
    }
}
pub(super) unsafe fn open_skip(rel: &HostRel, part: &CSiftPart) -> Result<*mut c_void, SiftError> {
    let part = ptr::from_ref(part).cast_mut();
    // SAFETY: `rel` is open and caller guarantees `part` is a live `CSiftPart`.
    unsafe { pg_try(move || crate::f2::storage::root::trampolines::sift_skip_open(rel.as_ptr(), part).cast()) }
}
pub(super) unsafe fn skip_query(
    skip: &mut CSkipReader,
    def: Option<&CColDef>,
    pred: &CColPred,
    cache: Option<&CDictPredCache>,
    set: &mut [u8],
) -> Result<*mut CSkipQuery, SiftError> {
    let (skip, def, pred, cache, set) = (
        ptr::from_mut(skip),
        def.map_or(ptr::null(), ptr::from_ref),
        ptr::from_ref(pred),
        cache.map_or(ptr::null(), ptr::from_ref),
        set.as_mut_ptr(),
    );
    // SAFETY: caller supplies live skip reader, column definition, predicate, and predicate set.
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::trampolines::sift_skip_query(skip, def.cast(), pred, cache, set.cast())
        })
    }
}
pub(super) unsafe fn probe_skip(
    rel: &HostRel,
    part: &CSiftPart,
    skip: &mut CSkipReader,
    query: &mut sift_pg_sys::pg::Query,
    granule: u32,
    no_nulls: bool,
) -> Result<(c_int, bool), SiftError> {
    let (part, skip, query) = (ptr::from_ref(part).cast_mut(), ptr::from_mut(skip), ptr::from_mut(query));
    // SAFETY: `rel` is open and caller supplies live `part`, `skip`, and `query`.
    unsafe {
        pg_try(move || {
            let mut sk = 0;
            let status = crate::f2::storage::root::trampolines::sift_skip_probe_kind(
                rel,
                &*part.cast(),
                &mut *skip,
                &*query.cast(),
                granule,
                no_nulls,
                Some(&mut sk),
            );
            (status, skip_kind_is_bloom(sk))
        })
    }
}
pub(super) unsafe fn point_dir(rel: &HostRel, pin: &mut CSiftF2PartPin) -> Result<*mut CPointDir, SiftError> {
    let pin = ptr::from_mut(pin).cast();
    // SAFETY: `rel` is open and caller supplies a live `pin`.
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::trampolines::sift_f2_pin_point(rel, &*pin)
                .map_or(core::ptr::null(), core::ptr::from_ref)
                .cast_mut()
                .cast()
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn point_candidates(
    rel: &HostRel,
    part: &CSiftPart,
    dir: &CPointDir,
    schema: &CSiftColSchema,
    preds: &[CColPred],
    cx: McxtRef<'_>,
    cands_out: &mut CSiftPointCands,
) -> Result<bool, SiftError> {
    let (part, dir, schema, preds_ptr, count, cx, cands_out) = (
        ptr::from_ref(part).cast_mut(),
        ptr::from_ref(dir),
        ptr::from_ref(schema).cast_mut().cast(),
        preds.as_ptr(),
        preds.len() as c_int,
        cx.as_ptr(),
        ptr::from_mut(cands_out).cast(),
    );
    // SAFETY: `rel` is open and caller supplies live part/directory/schema/predicates/context pointers.
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::point_dir::candidates::sift_point_dir_cands(
                rel,
                &*part,
                &*dir.cast(),
                &*schema,
                sift_pg_base::guard::opt_slice(preds_ptr, count.max(0) as usize),
                cx.as_ref(),
                &mut *cands_out,
            )
        })
    }
}
pub(super) unsafe fn next_candidate(candidates: &CSiftPointCands, granule: u32) -> Result<u64, SiftError> {
    let candidates = ptr::from_ref(candidates).cast();
    // SAFETY: caller supplies a live `CSiftPointCands`.
    unsafe {
        pg_try(move || {
            u64::from(crate::f2::storage::part::point_dir::candidates::sift_point_cands_next(&*candidates, granule))
        })
    }
}
pub(super) unsafe fn candidate_rows(
    candidates: &CSiftPointCands,
    dst: &mut [u16],
    granule: u32,
) -> Result<c_int, SiftError> {
    let (candidates, ptr, len) = (ptr::from_ref(candidates).cast(), dst.as_mut_ptr(), dst.len());
    // SAFETY: caller supplies a live `CSiftPointCands` and writable `dst` row slice.
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::point_dir::candidates::sift_point_cands_rows(
                &*candidates,
                granule,
                sift_pg_base::guard::opt_slice_mut(ptr, len),
            )
        })
    }
}
pub(super) unsafe fn verify_rows(
    candidates: &CSiftPointCands,
    view: &CGranuleView,
    rows: &mut [u16],
) -> Result<c_int, SiftError> {
    let (candidates, view, ptr, len) =
        (ptr::from_ref(candidates).cast(), ptr::from_ref(view), rows.as_mut_ptr(), rows.len());
    // SAFETY: caller supplies live `candidates` and `view`; `rows` is writable for `rows.len()` entries.
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::point_dir::candidates::sift_point_cands_verify(
                &*candidates,
                &*view,
                sift_pg_base::guard::opt_slice_mut(ptr, len),
            )
        })
    }
}
pub(super) unsafe fn seed_filter(
    rel: &HostRel,
    part: &CSiftPart,
    desc: &CSiftPartDesc,
    preds: &[CColPred],
    filter: &mut crate::storage::meta::adaptive::SiftAdaptiveFilter,
) -> Result<(), SiftError> {
    let (part, desc, preds_ptr, count, filter) =
        (ptr::from_ref(part), ptr::from_ref(desc).cast(), preds.as_ptr(), preds.len(), ptr::from_mut(filter));
    // SAFETY: `rel` is open and caller supplies live part, descriptor, predicates, and filter pointers.
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::marks::sift_f2_seed_filter(
                rel,
                &*part,
                &*desc,
                sift_pg_base::guard::opt_slice(preds_ptr, count),
                &mut *filter,
            );
        })
    }
}
pub(super) unsafe fn zone_admits(
    rel: &HostRel,
    schema: &CSiftColSchema,
    pin: &mut CSiftF2PartPin,
    zone: &[u8],
    exc: &[SiftVariantExcSummary],
    phys: Option<&[i16]>,
    granule: u32,
    nrows: u32,
) -> Result<bool, SiftError> {
    let (schema, pin, zone, exc_ptr, nexc, phys) = (
        ptr::from_ref(schema).cast_mut().cast(),
        ptr::from_mut(pin).cast(),
        zone.as_ptr().cast_mut().cast(),
        if exc.is_empty() { ptr::null_mut() } else { exc.as_ptr().cast_mut().cast() },
        exc.len() as c_int,
        phys.map_or(ptr::null_mut(), |p| p.as_ptr().cast_mut().cast()),
    );
    // SAFETY: `rel` is open and caller supplies live schema, pin, zone, and exception pointers.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            (crate::host::bindings().agg.sift_f2_zone_admits)(
                rel.as_ptr(),
                schema,
                pin,
                zone,
                granule,
                nrows,
                exc_ptr,
                nexc,
                phys,
            )
        })?
    }
}
pub(super) unsafe fn pred_row(
    def: Option<&CColDef>,
    pred: &CColPred,
    set: &[u8],
    view: &CColView,
    row: c_int,
) -> Result<c_int, SiftError> {
    let (def, pred, set, view) =
        (def.map_or(ptr::null(), ptr::from_ref), ptr::from_ref(pred), set.as_ptr().cast_mut(), ptr::from_ref(view));
    // SAFETY: caller supplies live column definition, predicate, set, and view pointers.
    unsafe {
        Ok(sift_pg_base::pg::pg_try_call(move || {
            (crate::host::bindings().agg.sift_f2_pred_row)(def.cast(), pred.cast(), set.cast(), view.cast(), row)
        })?? as c_int)
    }
}
pub(super) unsafe fn refuse_int(
    def: Option<&CColDef>,
    pred: &CColPred,
    view: &CColView,
    rows: &mut [u64],
    count: c_int,
) -> Result<bool, SiftError> {
    let (def, pred, view, rows) =
        (def.map_or(ptr::null(), ptr::from_ref), ptr::from_ref(pred), ptr::from_ref(view), rows.as_mut_ptr());
    // SAFETY: caller supplies live definition, predicate, view, and writable row bitmask.
    unsafe {
        pg_try(move || {
            (crate::host::bindings().agg.sift_f2_pred_int_refuse)(def.cast(), pred.cast(), view.cast(), count, rows)
        })
    }
}
pub(super) unsafe fn exc_payload(
    view: &CGranuleView,
    phys: c_int,
    row: c_int,
) -> Result<(*mut c_char, u64), SiftError> {
    let view = ptr::from_ref(view);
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
    view: &CGranuleView,
    codes: &mut [u32],
    nulls: &mut [bool],
    dict: &mut CSiftGranuleDict,
    phys: c_int,
) -> Result<bool, SiftError> {
    let (view, codes, nulls, dict) =
        (ptr::from_ref(view).cast_mut(), codes.as_mut_ptr(), nulls.as_mut_ptr(), ptr::from_mut(dict));
    // SAFETY: caller supplies live granule `view` and output arrays sized for the granule.
    unsafe { pg_try(move || sift_granule_str_codes(view, phys, codes, nulls, dict.cast())) }
}
pub(super) unsafe fn tags(view: &CGranuleView, dst: &mut [u8], phys: c_int) -> Result<(), SiftError> {
    let (view, dst) = (ptr::from_ref(view).cast_mut(), dst.as_mut_ptr());
    // SAFETY: caller supplies live granule `view` and writable `dst` sized for the granule.
    unsafe {
        pg_try(move || {
            let _ = sift_granule_tags(view, phys, dst.cast());
        })
    }
}
pub(super) unsafe fn decode_view(
    def: Option<&CColDef>,
    view: &CGranuleView,
    rows: &[u16],
    phys: c_int,
    nrows: u32,
    want_codes: bool,
) -> Result<CColView, SiftError> {
    let (def, view, row_ptr) = (
        def.map_or(ptr::null(), ptr::from_ref),
        ptr::from_ref(view).cast_mut(),
        if rows.is_empty() { ptr::null() } else { rows.as_ptr() },
    );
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
    def: Option<&CColDef>,
    view: &CGranuleView,
    elems: &[u16],
    dst: &mut CColView,
    phys: c_int,
) -> Result<(), SiftError> {
    let def = def.ok_or_else(|| SiftError::invariant("Missing column definition for element decoding."))?;
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::view::sift_f2_decode_elem_view(
                &*ptr::from_ref(def).cast(),
                view,
                phys,
                elems,
                &mut *ptr::from_mut(dst).cast(),
            );
        })
    }
}
pub(super) unsafe fn compile_filter(
    filter: &mut CSiftCfiltPred,
    def: &CColDef,
    pred: &CColPred,
) -> Result<bool, SiftError> {
    let (filter, def, pred) = (ptr::from_mut(filter), ptr::from_ref(def), ptr::from_ref(pred));
    // SAFETY: caller supplies writable `filter` and live `def`/`pred`.
    unsafe { pg_try(move || sift_cfilt_compile(filter.cast(), def.cast(), pred.cast())) }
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
    store: &CSiftF2Store,
    rel: &HostRel,
    reference: &[u8],
    cx: McxtRef<'_>,
    attno: c_int,
) -> Result<(*mut c_void, u64), SiftError> {
    let (store, ref_ptr, ref_len, cx) =
        (ptr::from_ref(store).cast_mut(), reference.as_ptr().cast(), reference.len() as u64, cx.as_ptr());
    // SAFETY: `rel` is open and caller supplies live `store`, `reference` bytes, and memory context.
    unsafe {
        pg_try(move || {
            let mut bytes = 0u64;
            let data = crate::storage::store::types::sift_store_wide(
                store.cast(),
                rel.as_ptr(),
                ref_ptr,
                cx,
                attno,
                ref_len,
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
