use crate::leaf::preaggregate;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, PgBitmapset, PgList};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_base::pg::error::pg_try;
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
    unsafe { preaggregate::Value::new(sink.map_or(ptr::null_mut(), |s| ptr::from_ref(s).cast_mut()).cast()).query() }
        .flag0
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
    let stats_p = stats.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        preaggregate::PreaggNoteElemHit::new(
            cube,
            ptr::from_ref(s).cast_mut().cast(),
            ptr::from_ref(o.record()).cast_mut().cast(),
            stats_p.cast(),
        )
        .query()
    };
}
pub(crate) fn sift_pg_map_cell_count_get<C, T>(c: &C, k: c_int, slot: u32, out: &mut T) -> bool {
    unsafe {
        preaggregate::PreaggCellCountsGet::new(slot, k, ptr::from_ref(c).cast_mut().cast(), ptr::from_mut(out).cast())
            .query()
    }
    .flag0
}
pub(crate) fn sift_pg_map_record_covers_offer(
    st: &CSiftPreaggStored,
    rec: &SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> bool {
    unsafe {
        preaggregate::PreaggRecordCoversOffer::new(
            ptr::from_ref(st).cast_mut().cast(),
            ptr::from_ref(rec).cast_mut().cast(),
            ptr::from_ref(o.record()).cast_mut().cast(),
        )
        .query()
    }
    .flag0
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
    let mut a = preaggregate::AggElemEval::new(
        n,
        ptr::from_mut(eev).cast(),
        ptr::from_ref(ev).cast_mut().cast(),
        keep.as_mut_ptr().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) fn sift_pg_map_un_emit_derive_all<E>(em: &E, n: u32) -> Result<(), SiftError> {
    let mut a = preaggregate::UnEmitDerivePairs::new(n, ptr::from_ref(em).cast_mut().cast());
    pg_try(|eb| unsafe { a.call(eb) })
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
    let p = |x: Option<&*mut CSiftVec>| x.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()).cast();
    let mut a = preaggregate::AggGroupUpdateDistBatch::new(
        da.len() as c_int,
        af,
        ptr::from_mut(g).cast(),
        da.as_ptr().cast_mut(),
        ptr::from_ref(bs).cast_mut().cast(),
        p(kv),
        p(av),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) fn sift_pg_map_group_update_cells<G, B, A>(
    g: &mut G,
    bs: &B,
    kv: Option<&*mut CSiftVec>,
    av: Option<&*mut CSiftVec>,
    acc: &A,
) -> Result<(), SiftError> {
    let p = |x: Option<&*mut CSiftVec>| x.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()).cast();
    let mut a = preaggregate::AggGroupUpdateCells::new(
        ptr::from_mut(g).cast(),
        ptr::from_ref(bs).cast_mut().cast(),
        p(kv),
        p(av),
        ptr::from_ref(acc).cast_mut().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) fn sift_pg_map_dist_values<R>(r: &R, b: Option<&u8>, dv: &mut [i64]) -> Result<u32, SiftError> {
    let mut a = preaggregate::PreaggDistValues::new(
        4,
        dv.len() as u32,
        ptr::from_ref(r).cast_mut().cast(),
        b.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()).cast(),
        dv.as_mut_ptr().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.oid0)
}
pub(crate) fn sift_pg_map_eval_jexpr<P, B, O>(
    pg: &mut P,
    ins: &[*const CSiftVec],
    bs: &B,
    out: &mut O,
) -> Result<(), SiftError> {
    let mut a = preaggregate::AggPgexprDerive::new(
        ptr::from_mut(pg).cast(),
        ins.as_ptr().cast_mut().cast(),
        ptr::from_ref(bs).cast_mut().cast(),
        ptr::from_mut(out).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) fn sift_pg_map_gran_live_dirty(
    st: &CSiftPreaggStored,
    rec: Option<&SiftDerivedRecord>,
    o: &GranuleOffer<'_>,
    bloom: u64,
    inputs: Option<&PgBitmapset>,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::PreaggGranLiveDirty::new(
        bloom,
        ptr::from_ref(st).cast_mut().cast(),
        rec.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut()).cast(),
        ptr::from_ref(o.record()).cast_mut().cast(),
        inputs.map_or(ptr::null_mut(), |i| ptr::from_ref(i).cast_mut()).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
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
    let mut a = preaggregate::PreaggCellCountsRead::new(idx.as_ptr().cast(), ptr::from_ref(part).cast_mut().cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) fn sift_pg_map_stored_implied_preds<S, P>(
    st: &CSiftPreaggStored,
    rel: &HostRel,
    sch: &S,
    preds: &[P],
) -> Result<*mut PgBitmapset, SiftError> {
    let mut a = preaggregate::PreaggStoredImpliedPreds::new(
        preds.len() as c_int,
        ptr::from_ref(st).cast_mut().cast(),
        rel.as_ptr().cast(),
        ptr::from_ref(sch).cast_mut().cast(),
        preds.as_ptr().cast_mut().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) fn sift_pg_map_derived_list_gran_ok<B>(
    d: &SiftDerivedListPart,
    pb: &B,
    o: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::DerivedListGranOk::new(
        ptr::from_ref(d).cast_mut().cast(),
        ptr::from_ref(pb).cast_mut().cast(),
        ptr::from_ref(o.record()).cast_mut().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_derived_list_granule_current<L, R>(
    lb: &mut L,
    d: &SiftDerivedListPart,
    o: &GranuleOffer<'_>,
    rec: Option<&R>,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::DerivedListGranuleCurrent::new(
        ptr::from_mut(lb).cast(),
        ptr::from_ref(d).cast_mut().cast(),
        ptr::from_ref(o.record()).cast_mut().cast(),
        rec.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut()).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_rows_known<V, M>(
    vet: Option<&mut V>,
    vis: Option<&mut M>,
    o: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::AggPreaggRowsKnown::new(
        vet.map_or(ptr::null_mut(), ptr::from_mut).cast(),
        vis.map_or(ptr::null_mut(), ptr::from_mut).cast(),
        ptr::from_ref(o.record()).cast_mut().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_dead_baked(
    st: &CSiftPreaggStored,
    rec: &SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::PreaggDeadBaked::new(
        ptr::from_ref(st).cast_mut().cast(),
        ptr::from_ref(rec).cast_mut().cast(),
        ptr::from_ref(o.record()).cast_mut().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_vqual_absence<V>(vq: Option<&V>, o: &GranuleOffer<'_>) -> Result<ZoneVerdict, SiftError> {
    let mut a = preaggregate::AggPreaggVqualAbsence::new(
        6,
        vq.map_or(ptr::null_mut(), |v| ptr::from_ref(v).cast_mut()).cast(),
        ptr::from_ref(o.record()).cast_mut().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(match a.oid0 {
        1 => ZoneVerdict::ZNone,
        2 => ZoneVerdict::ZAll,
        _ => ZoneVerdict::ZMaybe,
    })
}
