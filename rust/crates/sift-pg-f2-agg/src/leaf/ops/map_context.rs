use crate::leaf::preaggregate;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, PgBitmapset, PgList};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::pg_try_call;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::shared::CSiftPreaggStored;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::host::SiftDerivedListPart;
use sift_pg_f2_storage::storage::l0::zone_verdict::ZoneVerdict;
use sift_pg_f2_storage::storage::leaf::node_view;
use sift_pg_f2_storage::storage::leaf::primitives;
pub(crate) fn sift_pg_map_my_pid() -> u32 {
    unsafe { primitives::Catalog230::default().query() }.oid5
}
pub(crate) use crate::leaf::ops::two_level_storage::sift_f2pg_two_agg_force as sift_pg_map_force_agg;
pub fn sift_pg_map_granule_rows() -> u32 {
    unsafe { primitives::Catalog230::default().query() }.oid3
}
pub(crate) use sift_pg_f2_storage::storage::leaf::{
    pg_chunk_cx as sift_pg_map_chunk_cx, pg_list_len as sift_pg_map_list_len, pg_list_nth as sift_pg_map_list_nth,
};
pub(crate) fn sift_pg_map_list_append<T>(l: Option<&mut PgList>, item: &mut T) -> Result<*mut PgList, SiftError> {
    let mut a = primitives::Lappend::new(l.map_or(ptr::null_mut(), ptr::from_mut).cast(), ptr::from_mut(item).cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) fn sift_pg_map_var_attno(v: Option<&sift_abi::PgNode>) -> c_int {
    node_view(v, false).attno
}
pub(crate) fn sift_pg_map_base_type(typid: u32) -> u32 {
    unsafe { primitives::GetBaseType::new(typid).query() }.oid0
}
pub(crate) fn sift_pg_map_index_has_pred(idx: &HostRel) -> bool {
    unsafe { primitives::Catalog::new(idx.as_ptr().cast()).query() }.flag0
}
pub(crate) fn sift_pg_map_sink_is_scope<S>(sink: Option<&S>) -> bool {
    sink.is_some_and(|s| {
        ptr::from_ref(s).cast::<u8>() == (sift_pg_f2_scope::scope::unnest::run::sift_f2_unnest_scope_sink as *const u8)
    })
}
pub(crate) fn sift_pg_map_float_overflow() -> Result<(), SiftError> {
    let mut a = primitives::FloatOverflowError::default();
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) fn sift_pg_map_note_elem_hit(
    s: &CSiftPreaggStored,
    o: &GranuleOffer<'_>,
    cube: c_int,
    stats: Option<&mut sift_abi::handles::SiftAggScanStats>,
) {
    unsafe {
        super::preagg_direct::note_elem_hit(
            ptr::from_ref(s).cast_mut().as_mut(),
            o,
            cube,
            stats.and_then(|st| {
                ptr::from_mut(st)
                    .cast::<sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggScanStats>()
                    .as_mut()
            }),
        );
    }
}
pub(crate) fn sift_pg_map_cell_count_get<C, T>(c: &C, k: c_int, slot: u32, out: &mut T) -> bool {
    unsafe {
        let hdr = &*ptr::from_ref(c).cast::<sift_f2_preagg::meta_abi_types::SiftPreaggCellCountsHdr>();
        if k < 0 || (k as u32) >= u32::from(hdr.ncubes) || slot >= hdr.ngranules {
            return false;
        }
        let hdr_sz = core::mem::size_of::<sift_f2_preagg::meta_abi_types::SiftPreaggCellCountsHdr>();
        let idx = ((k as u64) * u64::from(hdr.ngranules) + u64::from(slot)) as usize;
        let entries_off =
            hdr_sz + (idx + 1) * core::mem::size_of::<sift_f2_preagg::meta_abi_types::SiftPreaggGranCount>();
        let raw = sift_pg_base::guard::opt_slice(ptr::from_ref(c).cast::<u8>(), entries_off);
        let entry = sift_pg_base::guard::opt_slice(
            raw[hdr_sz..].as_ptr().cast::<sift_f2_preagg::meta_abi_types::SiftPreaggGranCount>(),
            idx + 1,
        )[idx];
        ptr::from_mut(out).cast::<sift_f2_preagg::meta_abi_types::SiftPreaggGranCount>().write(entry);
        true
    }
}
pub(crate) fn sift_pg_map_record_covers_offer(
    st: &CSiftPreaggStored,
    rec: &SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> bool {
    super::preagg_direct::record_covers_offer(st, rec, o)
}
pub(crate) fn sift_pg_map_part_cube_stats<C, O>(cubes: &C, k: c_int, out: &mut O) {
    unsafe {
        preaggregate::PreaggPartCubeStats::new(k, ptr::from_ref(cubes).cast_mut().cast(), ptr::from_mut(out).cast())
            .query()
    };
}
pub(crate) use crate::leaf::ops::two_level_storage::sift_f2pg_two_rel_has_emb_preagg as sift_pg_map_rel_has_embedded_preagg;
pub(crate) fn sift_pg_map_elem_eval(
    eev: &mut sift_abi::handles::SiftAggElemEval,
    ev: &CSiftVec,
    n: u32,
    keep: &mut [u64],
) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval(
                sift_pg_base::pg::borrow::PgRef::from_raw(ptr::from_mut(eev).cast()),
                sift_pg_base::pg::borrow::PgRef::from_raw(ptr::from_ref(ev).cast_mut().cast()),
                0,
                n,
                None,
                sift_pg_base::pg::borrow::PgRef::from_raw(keep.as_mut_ptr().cast()),
            );
        })
    }
}
pub(crate) fn sift_pg_map_un_emit_derive_all<E>(em: &E, n: u32) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_agg_plan::plan::unnest::pairs_emit::sift_un_emit_derive_pairs(
                ptr::from_ref(em).cast::<sift_pg_agg_exec::unnest::plan::CSiftUnEmit>().as_ref(),
                n,
            );
        })
    }
}
pub(crate) fn sift_pg_map_un_emit_derive<E>(em: &E, k: c_int, is_pg: bool, n: u32) -> Result<(), SiftError> {
    let em_p = ptr::from_ref(em).cast_mut().cast();
    pg_try(|eb| unsafe {
        if is_pg {
            crate::leaf::pg_req::scan::sift_pg_f2scan_un_emit_pg_pairs(em_p, k, eb)
        } else {
            crate::leaf::pg_req::scan::sift_pg_f2scan_un_emit_arith_pairs(em_p, n, k, eb)
        }
    })
}
pub(crate) fn sift_pg_map_group_update_dist<G, B>(
    g: &mut G,
    da: &[c_int],
    bs: &B,
    kv: Option<&*mut CSiftVec>,
    av: Option<&*mut CSiftVec>,
    af: bool,
) -> Result<(), SiftError> {
    let p = |x: Option<&*mut CSiftVec>| x.map_or(ptr::null(), ptr::from_ref).cast();
    unsafe {
        pg_try_call(|| {
            sift_pg_agg_exec::abi::entry::sift_agg_group_update_dist_batch(
                ptr::from_mut(g).cast(),
                da.as_ptr(),
                da.len() as c_int,
                ptr::from_ref(bs).cast(),
                p(kv),
                p(av),
                af,
            );
        })
    }
}
pub(crate) fn sift_pg_map_group_update_cells<G, B, A>(
    g: &mut G,
    bs: &B,
    kv: Option<&*mut CSiftVec>,
    av: Option<&*mut CSiftVec>,
    acc: &A,
) -> Result<(), SiftError> {
    let p = |x: Option<&*mut CSiftVec>| x.map_or(ptr::null(), ptr::from_ref).cast();
    unsafe {
        pg_try_call(|| {
            sift_pg_agg_exec::abi::entry::sift_agg_group_update_cells(
                ptr::from_mut(g).cast(),
                ptr::from_ref(bs).cast(),
                p(kv),
                p(av),
                ptr::from_ref(acc).cast(),
            );
        })
    }
}
pub(crate) fn sift_pg_map_dist_values<R>(r: &R, b: Option<&u8>, dv: &mut [i64]) -> Result<u32, SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_f2_scope::preagg::api::am::sift_preagg_dist_values(
                ptr::from_ref(r).cast(),
                b.map_or(ptr::null(), ptr::from_ref),
                dv.as_mut_ptr(),
                dv.len() as u32,
            )
        })
    }
}
pub(crate) fn sift_pg_map_eval_jexpr<P, B, O>(
    pg: &mut P,
    ins: &[*const CSiftVec],
    bs: &B,
    out: &mut O,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_derive(
                ptr::from_mut(pg).cast(),
                ins.as_ptr().cast(),
                ptr::from_ref(bs).cast(),
                ptr::from_mut(out).cast(),
            );
        })
    }
}
pub(crate) fn sift_pg_map_gran_live_dirty(
    st: &CSiftPreaggStored,
    rec: Option<&SiftDerivedRecord>,
    o: &GranuleOffer<'_>,
    bloom: u64,
    inputs: Option<&PgBitmapset>,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try_call(|| {
            crate::preagg::core::source_live::sift_preagg_gran_live_dirty(
                ptr::from_ref(st).cast_mut().as_mut(),
                rec,
                o,
                bloom,
                inputs,
            )
        })
    }
}
pub(crate) fn sift_pg_map_part_open_desc(
    rel: &HostRel,
    desc: &sift_abi::PgTupleDesc,
) -> Result<*const c_void, SiftError> {
    let mut a = preaggregate::PartOpenDesc::new(true, rel.as_ptr().cast(), ptr::from_ref(desc).cast_mut().cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) fn sift_pg_map_cell_counts_read(
    idx: &HostRel,
    part: &sift_abi::handles::SiftPart,
) -> Result<*mut c_void, SiftError> {
    pg_try_call(|| sift_pg_f2_scope::preagg::api::am::sift_preagg_cell_counts_read(idx, Some(part)).cast())
}
pub(crate) fn sift_pg_map_stored_implied_preds<S, P>(
    st: &CSiftPreaggStored,
    rel: &HostRel,
    sch: &S,
    preds: &[P],
) -> Result<*mut PgBitmapset, SiftError> {
    unsafe {
        pg_try_call(|| {
            crate::map::dpred::sift_preagg_stored_implied_preds(
                ptr::from_ref(st).cast(),
                rel.as_ptr(),
                ptr::from_ref(sch).cast(),
                preds.as_ptr().cast(),
                preds.len() as c_int,
            )
        })
    }
}
pub(crate) fn sift_pg_map_derived_list_gran_ok<B>(
    d: &SiftDerivedListPart,
    pb: &B,
    o: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try_call(|| {
            crate::two::fill::derived::sift_derived_list_gran_ok(
                Some(d),
                ptr::from_ref(pb).cast::<crate::preagg::elem::CSiftPreaggPredBind>().as_ref(),
                o,
            )
        })
    }
}
pub(crate) fn sift_pg_map_derived_list_granule_current<L, R>(
    lb: &mut L,
    d: &SiftDerivedListPart,
    o: &GranuleOffer<'_>,
    rec: Option<&R>,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try_call(|| {
            crate::two::fill::derived::sift_derived_list_granule_current(
                ptr::from_mut(lb).cast::<crate::two::core::abi::CSiftDerivedListBindCtx>().as_mut(),
                ptr::from_ref(d).cast_mut().as_mut(),
                o,
                rec.and_then(|r| ptr::from_ref(r).cast::<SiftDerivedRecord>().as_ref()),
            )
        })
    }
}
pub(crate) fn sift_pg_map_rows_known<V, M>(
    vet: Option<&mut V>,
    vis: Option<&mut M>,
    o: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try_call(|| {
            crate::source::totals::sift_agg_preagg_rows_known(
                vet.map_or(ptr::null(), |v| ptr::from_ref(v)).cast(),
                vis.map_or(ptr::null_mut(), |m| ptr::from_mut(m)).cast(),
                ptr::from_ref(o.record()),
            )
        })
    }
}
pub(crate) fn sift_pg_map_dead_baked(
    st: &CSiftPreaggStored,
    rec: &SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    Ok(super::preagg_direct::dead_baked(st, rec, o))
}
pub(crate) fn sift_pg_map_vqual_absence<V>(vq: Option<&V>, o: &GranuleOffer<'_>) -> Result<ZoneVerdict, SiftError> {
    unsafe {
        pg_try_call(|| {
            crate::preagg::core::pred_vqual::sift_agg_preagg_vqual_absence(
                vq.and_then(|v| ptr::from_ref(v).cast::<sift_pg_f2_scope::shared::CSiftPreaggVqual>().as_ref()),
                o,
            )
        })
    }
}
