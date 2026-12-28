use crate::f2::storage::compact::runner::pg_try::pg_try;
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
    filter: *mut c_void,
    active: *mut c_void,
    granule: u64,
    nrows: u64,
) -> Result<u64, SiftError> {
    unsafe {
        pg_try(move || {
            u64::from(
                crate::f2::storage::meta::lazy::sift_lf_granule(
                    filter.cast(),
                    granule as u32,
                    nrows as u32,
                    active.cast(),
                )
                .n_active,
            )
        })
    }
}
pub(super) fn filter_compressed(
    view: *mut c_void,
    filter: *mut c_void,
    active: *mut c_void,
    mask: *mut c_void,
    recheck: *mut c_void,
) -> Result<(c_int, bool), SiftError> {
    unsafe {
        pg_try(move || {
            let mut recheck_needed: bool = false;
            let status: c_int = sift_granule_filter_compressed_live_ex(
                view.cast(),
                filter.cast(),
                active.cast(),
                mask.cast(),
                recheck.cast(),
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
    skip: *mut c_void,
    def: *mut c_void,
    pred: *mut c_void,
    cache: *mut c_void,
    set: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::trampolines::sift_skip_query(
                skip.cast(),
                def.cast(),
                pred.cast(),
                cache.cast(),
                set.cast(),
            )
            .cast()
        })
    }
}
pub(super) fn probe_skip(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    skip: *mut c_void,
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
                skip.cast(),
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
    pin: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::trampolines::sift_f2_pin_point(rel, pin.cast()).cast_mut()
        })
        .map(|ptr| ptr.cast())
    }
}
pub(super) struct PointCandidatesArgs {
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) part: *mut sift_pg_col::host::types::CSiftPart,
    pub(super) dir: *mut c_void,
    pub(super) schema: *mut sift_abi::handles::SiftColSchema,
    pub(super) preds: *mut c_void,
    pub(super) cx: *mut sift_abi::HostMemCtx,
    pub(super) count: c_int,
    pub(super) cands_out: *mut c_void,
}
pub(super) fn point_candidates(
    PointCandidatesArgs {
        rel,
        part,
        dir,
        schema,
        preds,
        cx,
        count,
        cands_out,
    }: PointCandidatesArgs,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::point_dir::candidates::sift_point_dir_cands(
                rel,
                part,
                dir.cast(),
                schema.cast(),
                preds.cast(),
                count,
                cx,
                (cands_out).cast(),
            )
        })
    }
}
pub(super) fn next_candidate(candidates: *mut c_void, granule: u64) -> Result<u64, SiftError> {
    unsafe {
        pg_try(move || {
            u64::from(
                crate::f2::storage::part::point_dir::candidates::sift_point_cands_next(
                    candidates.cast(),
                    granule as u32,
                ),
            )
        })
    }
}
pub(super) fn candidate_rows(
    candidates: *mut c_void,
    dst: *mut u8,
    granule: u64,
    limit: c_int,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::point_dir::candidates::sift_point_cands_rows(
                candidates.cast(),
                granule as u32,
                dst.cast(),
                limit,
            )
        })
    }
}
pub(super) fn verify_rows(
    candidates: *mut c_void,
    view: *mut c_void,
    rows: *mut c_void,
    count: c_int,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::point_dir::candidates::sift_point_cands_verify(
                candidates.cast(),
                view,
                rows.cast(),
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
pub(super) struct FilterZoneAdmitsArgs {
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) schema: *mut sift_abi::handles::SiftColSchema,
    pub(super) pin: *mut c_void,
    pub(super) zone: *mut c_void,
    pub(super) exc: *mut c_void,
    pub(super) phys: *mut c_void,
    pub(super) nexc: c_int,
    pub(super) granule: u64,
    pub(super) nrows: u64,
}
pub(super) fn zone_admits(
    FilterZoneAdmitsArgs {
        rel,
        schema,
        pin,
        zone,
        exc,
        phys,
        nexc,
        granule,
        nrows,
    }: FilterZoneAdmitsArgs,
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
pub(super) struct BlocksPredArgs {
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) pin: *mut c_void,
    pub(super) part: *mut sift_pg_col::host::types::CSiftPart,
    pub(super) def: *mut c_void,
    pub(super) pred: *mut c_void,
    pub(super) exc: *mut c_void,
    pub(super) nexc: c_int,
    pub(super) granule: u64,
    pub(super) leaf: c_int,
}
pub(super) fn blocks_pred(
    BlocksPredArgs {
        rel,
        pin,
        part,
        def,
        pred,
        exc,
        nexc,
        granule,
        leaf,
    }: BlocksPredArgs,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::pin_scan::sift_f2_exc_blocks_pred(
                crate::f2::storage::part::pin_scan::SiftF2ExcBlocksPredArgs {
                    rel,
                    pin: pin.cast(),
                    part,
                    def: def.cast(),
                    pred: pred.cast(),
                    ex: exc.cast(),
                    nex: nexc,
                    g: granule as u32,
                    col: leaf,
                },
            )
        })
    }
}
pub(super) fn pred_row(
    def: *mut c_void,
    pred: *mut c_void,
    set: *mut c_void,
    view: *mut c_void,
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
    def: *mut c_void,
    pred: *mut c_void,
    view: *mut c_void,
    rows: *mut c_void,
    count: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_f2_pred_int_refuse(
                def.cast(),
                pred.cast(),
                view.cast(),
                count,
                rows.cast(),
            )
        })
    }
}
pub(super) fn exc_payload(
    view: *mut c_void,
    phys: c_int,
    row: c_int,
) -> Result<(*mut c_void, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut len: u32 = 0;
            let payload = sift_granule_exc_payload(view.cast(), phys, row, &mut len)
                .cast_mut()
                .cast();
            let length: u64 = u64::from(len);
            (payload, length)
        })
    }
}
pub(super) fn string_codes(
    view: *mut sift_pg_col::host::types::CGranuleView,
    codes: *mut c_void,
    nulls: *mut c_void,
    dict: *mut c_void,
    phys: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || sift_granule_str_codes(view, phys, codes.cast(), nulls.cast(), dict.cast()))
    }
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
    def: *mut c_void,
    view: *mut sift_pg_col::host::types::CGranuleView,
    rows: *mut c_void,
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
                rows.cast(),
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
    def: *mut c_void,
    view: *mut sift_pg_col::host::types::CGranuleView,
    elems: *mut c_void,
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
    filter: *mut c_void,
    def: *mut c_void,
    pred: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe { pg_try(move || sift_cfilt_compile(filter.cast(), def.cast(), pred.cast())) }
}
pub(super) fn init_filter(
    filter: *mut c_void,
    ops: *mut c_void,
    arg: *mut c_void,
    init: *mut c_void,
    count: c_int,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::meta::lazy::sift_lf_init(
                filter.cast(),
                ops.cast(),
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
