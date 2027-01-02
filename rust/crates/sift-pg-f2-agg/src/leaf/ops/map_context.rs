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
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
pub(crate) fn sift_pg_map_my_pid() -> u32 {
    unsafe { leaf::primitives::Catalog230::default().query() }.oid5
}
pub(crate) use crate::leaf::ops::two_level_storage::sift_f2pg_two_agg_force as sift_pg_map_force_agg;
pub fn sift_pg_map_granule_rows() -> u32 {
    unsafe { leaf::primitives::Catalog230::default().query() }.oid3
}
pub(crate) use sift_pg_f2_storage::storage::leaf::{
    pg_chunk_cx as sift_pg_map_chunk_cx, pg_list_len as sift_pg_map_list_len, pg_list_nth as sift_pg_map_list_nth,
};
pub(crate) unsafe fn sift_pg_map_list_append(l: *mut PgList, item: *mut c_void) -> Result<*mut PgList, SiftError> {
    let mut a = leaf::primitives::Lappend::new(l.cast(), item);
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_var_attno(v: *const c_void) -> c_int {
    unsafe { node_view(v.cast::<sift_abi::PgNode>().as_ref(), false) }.attno
}
pub(crate) fn sift_pg_map_base_type(typid: u32) -> u32 {
    unsafe { leaf::primitives::GetBaseType::new(typid).query() }.oid0
}
pub(crate) fn sift_pg_map_index_has_pred(idx: &HostRel) -> bool {
    unsafe { leaf::primitives::Catalog::new(idx.as_ptr().cast()).query() }.flag0
}
pub(crate) unsafe fn sift_pg_map_sink_is_scope(sink: *const c_void) -> bool {
    unsafe { leaf::preaggregate::Value::new(sink.cast_mut()).query() }.flag0
}
pub(crate) fn sift_pg_map_float_overflow() -> Result<(), SiftError> {
    let mut a = leaf::primitives::FloatOverflowError::default();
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
        leaf::preaggregate::PreaggNoteElemHit::new(
            cube,
            ptr::from_ref(s).cast_mut().cast(),
            ptr::from_ref(o.record()).cast_mut().cast(),
            stats_p.cast(),
        )
        .query()
    };
}
pub(crate) unsafe fn sift_pg_map_cell_count_get<T>(c: *const c_void, k: c_int, slot: u32, out: *mut T) -> bool {
    unsafe { leaf::preaggregate::PreaggCellCountsGet::new(slot, k, c.cast_mut().cast(), out.cast()).query() }.flag0
}
pub(crate) fn sift_pg_map_record_covers_offer(
    st: &CSiftPreaggStored,
    rec: &SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> bool {
    unsafe {
        leaf::preaggregate::PreaggRecordCoversOffer::new(
            ptr::from_ref(st).cast_mut().cast(),
            ptr::from_ref(rec).cast_mut().cast(),
            ptr::from_ref(o.record()).cast_mut().cast(),
        )
        .query()
    }
    .flag0
}
pub(crate) unsafe fn sift_pg_map_part_cube_stats<O>(cubes: *const c_void, k: c_int, out: *mut O) {
    unsafe { leaf::preaggregate::PreaggPartCubeStats::new(k, cubes.cast_mut().cast(), out.cast()).query() };
}
pub(crate) use crate::leaf::ops::two_level_storage::sift_f2pg_two_rel_has_emb_preagg as sift_pg_map_rel_has_embedded_preagg;
pub(crate) fn sift_pg_map_elem_eval(
    eev: &mut sift_abi::handles::SiftAggElemEval,
    ev: &CSiftVec,
    n: u32,
    keep: &mut [u64],
) -> Result<(), SiftError> {
    let mut a = leaf::preaggregate::AggElemEval::new(
        n,
        ptr::from_mut(eev).cast(),
        ptr::from_ref(ev).cast_mut().cast(),
        keep.as_mut_ptr().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_un_emit_derive_all(em: *const c_void, n: u32) -> Result<(), SiftError> {
    let mut a = leaf::preaggregate::UnEmitDerivePairs::new(n, em.cast_mut().cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_un_emit_derive(
    em: *const c_void,
    k: c_int,
    is_pg: bool,
    n: u32,
) -> Result<(), SiftError> {
    pg_try(|eb| unsafe {
        if is_pg {
            leaf::preaggregate::un_emit_pg_pairs(em.cast_mut().cast(), k, eb)
        } else {
            leaf::preaggregate::un_emit_arith_pairs(em.cast_mut().cast(), n, k, eb)
        }
    })
}
pub(crate) unsafe fn sift_pg_map_group_update_dist<B>(
    g: *mut c_void,
    da: *const c_int,
    nd: c_int,
    bs: *const B,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    af: bool,
) -> Result<(), SiftError> {
    let mut a = leaf::preaggregate::AggGroupUpdateDistBatch::new(
        nd,
        af,
        g.cast(),
        da.cast_mut(),
        bs.cast_mut().cast(),
        kv.cast_mut().cast(),
        av.cast_mut().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_group_update_cells<B>(
    g: *mut c_void,
    bs: *const B,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    acc: *const c_void,
) -> Result<(), SiftError> {
    let mut a = leaf::preaggregate::AggGroupUpdateCells::new(
        g.cast(),
        bs.cast_mut().cast(),
        kv.cast_mut().cast(),
        av.cast_mut().cast(),
        acc.cast_mut().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_dist_values<R>(
    r: *const R,
    b: *const u8,
    dv: *mut i64,
    cap: u32,
) -> Result<u32, SiftError> {
    let mut a = leaf::preaggregate::PreaggDistValues::new(4, cap, r.cast_mut().cast(), b.cast_mut().cast(), dv.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.oid0)
}
pub(crate) unsafe fn sift_pg_map_eval_jexpr<B, O>(
    pg: *mut c_void,
    ins: *const *const CSiftVec,
    bs: *const B,
    out: *mut O,
) -> Result<(), SiftError> {
    let mut a =
        leaf::preaggregate::AggPgexprDerive::new(pg.cast(), ins.cast_mut().cast(), bs.cast_mut().cast(), out.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) fn sift_pg_map_gran_live_dirty(
    st: &CSiftPreaggStored,
    rec: Option<&SiftDerivedRecord>,
    o: &GranuleOffer<'_>,
    bloom: u64,
    inputs: Option<&PgBitmapset>,
) -> Result<bool, SiftError> {
    let mut a = leaf::preaggregate::PreaggGranLiveDirty::new(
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
    let mut a = leaf::preaggregate::PartOpenDesc::new(true, rel.as_ptr().cast(), ptr::from_ref(desc).cast_mut().cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) fn sift_pg_map_cell_counts_read(
    idx: &HostRel,
    part: &sift_abi::handles::SiftPart,
) -> Result<*mut c_void, SiftError> {
    let mut a =
        leaf::preaggregate::PreaggCellCountsRead::new(idx.as_ptr().cast(), ptr::from_ref(part).cast_mut().cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_stored_implied_preds(
    st: *const CSiftPreaggStored,
    rel: *mut HostRel,
    sch: *const c_void,
    preds: *const c_void,
    npred: c_int,
) -> Result<*mut PgBitmapset, SiftError> {
    let (sch_m, preds_m) = (sch.cast_mut(), preds.cast_mut());
    let mut a = leaf::preaggregate::PreaggStoredImpliedPreds::new(
        npred,
        st.cast_mut().cast(),
        rel.cast(),
        sch_m.cast(),
        preds_m.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_derived_list_gran_ok(
    d: *const SiftDerivedListPart,
    pb: *const c_void,
    o: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    let mut a = leaf::preaggregate::DerivedListGranOk::new(
        d.cast_mut().cast(),
        pb.cast_mut().cast(),
        ptr::from_ref(o.record()).cast_mut().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_derived_list_granule_current(
    lb: *mut c_void,
    d: *const SiftDerivedListPart,
    o: &GranuleOffer<'_>,
    rec: *const c_void,
) -> Result<bool, SiftError> {
    let mut a = leaf::preaggregate::DerivedListGranuleCurrent::new(
        lb.cast(),
        d.cast_mut().cast(),
        ptr::from_ref(o.record()).cast_mut().cast(),
        rec.cast_mut().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_rows_known(
    vet: *mut c_void,
    vis: *mut c_void,
    o: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    let mut a = leaf::preaggregate::AggPreaggRowsKnown::new(
        vet.cast(),
        vis.cast(),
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
    let mut a = leaf::preaggregate::PreaggDeadBaked::new(
        ptr::from_ref(st).cast_mut().cast(),
        ptr::from_ref(rec).cast_mut().cast(),
        ptr::from_ref(o.record()).cast_mut().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_vqual_absence(
    vq: *const c_void,
    o: &GranuleOffer<'_>,
) -> Result<ZoneVerdict, SiftError> {
    let (vq_m, o_m) = (vq.cast_mut(), core::ptr::from_ref(o.record()).cast_mut());
    let mut a = leaf::preaggregate::AggPreaggVqualAbsence::new(6, vq_m.cast(), o_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(match a.oid0 {
        1 => ZoneVerdict::ZNone,
        2 => ZoneVerdict::ZAll,
        _ => ZoneVerdict::ZMaybe,
    })
}
