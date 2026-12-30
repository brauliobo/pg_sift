use crate::preagg::elem_month::CSiftF2GranOffer;
use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, PgBitmapset, PgList};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::storage::l0::zone_verdict::ZoneVerdict;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
pub(crate) fn sift_pg_map_my_pid() -> u32 {
    let a = unsafe { leaf::primitives::Catalog230::default().query() };
    a.oid5
}
pub(crate) use crate::leaf::ops::two_level_storage::sift_f2pg_two_agg_force as sift_pg_map_force_agg;
pub unsafe fn sift_pg_map_granule_rows() -> u32 {
    let a = unsafe { leaf::primitives::Catalog230::default().query() };
    a.oid3
}
pub(crate) use sift_pg_f2_storage::storage::leaf::{
    pg_chunk_cx as sift_pg_map_chunk_cx, pg_list_len as sift_pg_map_list_len,
    pg_list_nth as sift_pg_map_list_nth,
};
pub(crate) unsafe fn sift_pg_map_list_append(
    l: *mut PgList,
    item: *mut c_void,
) -> Result<*mut PgList, SiftError> {
    let mut a = leaf::primitives::Lappend::new(l.cast(), item);
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_var_attno(v: *const c_void) -> c_int {
    let v_m = v.cast_mut();
    let a = unsafe { node_view(v_m.cast(), false) };
    a.attno
}
pub(crate) fn sift_pg_map_base_type(typid: u32) -> u32 {
    let a = unsafe { leaf::primitives::GetBaseType::new(typid).query() };
    a.oid0
}
pub(crate) unsafe fn sift_pg_map_index_has_pred(idx: *mut HostRel) -> bool {
    let a = unsafe { leaf::primitives::Catalog::new(idx.cast()).query() };
    a.flag0
}
pub(crate) unsafe fn sift_pg_map_sink_is_scope(sink: *const c_void) -> bool {
    let a = unsafe { leaf::preaggregate::Value::new(sink.cast_mut()).query() };
    a.flag0
}
pub(crate) unsafe fn sift_pg_map_float_overflow() -> Result<(), SiftError> {
    let mut a = leaf::primitives::FloatOverflowError::default();
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_span_unref(s: *mut c_void) {
    let _a = unsafe { leaf::preaggregate::PreaggSpanUnref::new(s.cast()).query() };
}
pub(crate) unsafe fn sift_pg_map_span_ref(s: *mut c_void) {
    let _a = unsafe { leaf::preaggregate::PreaggSpanRef::new(s.cast()).query() };
}
pub(crate) unsafe fn sift_pg_map_note_elem_hit(
    s: *const c_void,
    o: *const CSiftF2GranOffer,
    cube: c_int,
    stats: *mut sift_abi::handles::SiftAggScanStats,
) {
    let (s_m, o_m) = (s.cast_mut(), o.cast_mut());
    let _a = unsafe {
        leaf::preaggregate::PreaggNoteElemHit::new(cube, s_m.cast(), o_m.cast(), stats.cast())
            .query()
    };
}
pub(crate) unsafe fn sift_pg_map_cell_count_get<T>(
    c: *const c_void,
    k: c_int,
    slot: u32,
    out: *mut T,
) -> bool {
    let c_m = c.cast_mut();
    let a = unsafe {
        leaf::preaggregate::PreaggCellCountsGet::new(slot, k, c_m.cast(), out.cast()).query()
    };
    a.flag0
}
pub(crate) unsafe fn sift_pg_map_record_covers_offer(
    st: *const c_void,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> bool {
    let (st_m, rec_m, o_m) = (st.cast_mut(), rec.cast_mut(), o.cast_mut());
    let a = unsafe {
        leaf::preaggregate::PreaggRecordCoversOffer::new(st_m.cast(), rec_m.cast(), o_m.cast())
            .query()
    };
    a.flag0
}
pub(crate) unsafe fn sift_pg_map_part_cube_stats<O>(cubes: *const c_void, k: c_int, out: *mut O) {
    let cubes_m = cubes.cast_mut();
    let _a =
        unsafe { leaf::preaggregate::PreaggPartCubeStats::new(k, cubes_m.cast(), out.cast()).query() };
}
pub(crate) use crate::leaf::ops::two_level_storage::sift_f2pg_two_rel_has_emb_preagg as sift_pg_map_rel_has_embedded_preagg;
pub(crate) unsafe fn sift_pg_map_elem_eval(
    eev: *mut sift_abi::handles::SiftAggElemEval,
    ev: *const CSiftVec,
    n: u32,
    keep: *mut u64,
) -> Result<(), SiftError> {
    let ev_m = ev.cast_mut();
    let mut a = leaf::preaggregate::AggElemEval::new(n, eev.cast(), ev_m.cast(), keep.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_un_emit_derive_all(
    em: *const c_void,
    n: u32,
) -> Result<(), SiftError> {
    let em_m = em.cast_mut();
    let mut a = leaf::preaggregate::UnEmitDerivePairs::new(n, em_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_un_emit_derive(
    em: *const c_void,
    k: c_int,
    is_pg: bool,
    n: u32,
) -> Result<(), SiftError> {
    let em_m = em.cast_mut();
    pg_try(|eb| unsafe {
        if is_pg {
            leaf::preaggregate::un_emit_pg_pairs(em_m.cast(), k, eb)
        } else {
            leaf::preaggregate::un_emit_arith_pairs(em_m.cast(), n, k, eb)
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
    let (da_m, bs_m, kv_m, av_m) = (da.cast_mut(), bs.cast_mut(), kv.cast_mut(), av.cast_mut());
    let mut a = leaf::preaggregate::AggGroupUpdateDistBatch::new(nd, af, g.cast(), da_m.cast(), bs_m.cast(), kv_m.cast(), av_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_group_update_cells<B>(
    g: *mut c_void,
    bs: *const B,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    acc: *const c_void,
) -> Result<(), SiftError> {
    let (bs_m, kv_m, av_m, acc_m) = (bs.cast_mut(), kv.cast_mut(), av.cast_mut(), acc.cast_mut());
    let mut a = leaf::preaggregate::AggGroupUpdateCells::new(g.cast(), bs_m.cast(), kv_m.cast(), av_m.cast(), acc_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_dist_read<G, R>(
    g: *const G,
    r: *const R,
) -> Result<*const u8, SiftError> {
    let (g_m, r_m) = (g.cast_mut(), r.cast_mut());
    let mut a = leaf::preaggregate::PreaggGranDistRead::new(g_m.cast(), r_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_dist_values<R>(
    r: *const R,
    b: *const u8,
    dv: *mut i64,
    cap: u32,
) -> Result<u32, SiftError> {
    let (r_m, b_m) = (r.cast_mut(), b.cast_mut());
    let mut a =
        leaf::preaggregate::PreaggDistValues::new(4, cap, r_m.cast(), b_m.cast(), dv.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.oid0)
}
pub(crate) unsafe fn sift_pg_map_dist_batch_read<G, R>(
    g: *const G,
    refs: *const *const R,
    n: c_int,
    bufs: *mut *const u8,
) -> Result<(), SiftError> {
    let (g_m, refs_m) = (g.cast_mut(), refs.cast_mut());
    let mut a = leaf::preaggregate::PreaggGranDistBatchRead::new(
        n,
        g_m.cast(),
        refs_m.cast(),
        bufs.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_eval_jexpr<B, O>(
    pg: *mut c_void,
    ins: *const *const CSiftVec,
    bs: *const B,
    out: *mut O,
) -> Result<(), SiftError> {
    let (ins_m, bs_m) = (ins.cast_mut(), bs.cast_mut());
    let mut a =
        leaf::preaggregate::AggPgexprDerive::new(pg.cast(), ins_m.cast(), bs_m.cast(), out.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_gran_wire_len(
    rel: *mut HostRel,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
) -> Result<u64, SiftError> {
    let pp_m = pp.cast_mut();
    let mut a = leaf::preaggregate::PreaggGranWireLen::new(slot, cube, rel.cast(), pp_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.value0)
}
pub(crate) unsafe fn sift_pg_map_gran_live_dirty(
    st: *const c_void,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    bloom: u64,
    inputs: *const PgBitmapset,
) -> Result<bool, SiftError> {
    let (st_m, rec_m, o_m, in_m) = (st.cast_mut(), rec.cast_mut(), o.cast_mut(), inputs.cast_mut());
    let mut a = leaf::preaggregate::PreaggGranLiveDirty::new(bloom, st_m.cast(), rec_m.cast(), o_m.cast(), in_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_part_open_desc(
    rel: *mut HostRel,
    desc: *const sift_abi::PgTupleDesc,
) -> Result<*const c_void, SiftError> {
    let desc_m = desc.cast_mut();
    let mut a = leaf::preaggregate::PartOpenDesc::new(true, rel.cast(), desc_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_cell_counts_read(
    idx: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
) -> Result<*mut c_void, SiftError> {
    let part_m = part.cast_mut();
    let mut a = leaf::preaggregate::PreaggCellCountsRead::new(idx.cast(), part_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_stored_implied_preds(
    st: *const c_void,
    rel: *mut HostRel,
    sch: *const c_void,
    preds: *const c_void,
    npred: c_int,
) -> Result<*mut PgBitmapset, SiftError> {
    let (sch_m, preds_m) = (sch.cast_mut(), preds.cast_mut());
    let mut a = leaf::preaggregate::PreaggStoredImpliedPreds::new(
        npred,
        st.cast_mut(),
        rel.cast(),
        sch_m.cast(),
        preds_m.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_stored_sort<Q>(
    list: *mut sift_abi::PgList,
    pref: u32,
    heap: *mut HostRel,
    base: *mut u8,
    req: *const Q,
) -> Result<(), SiftError> {
    let req_m = req.cast_mut();
    let mut a = leaf::preaggregate::PreaggStoredSort::new(
        pref,
        list.cast(),
        heap.cast(),
        base.cast(),
        req_m.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_derived_list_gran_ok(
    d: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
) -> Result<bool, SiftError> {
    let (d_m, pb_m, o_m) = (d.cast_mut(), pb.cast_mut(), o.cast_mut());
    let mut a = leaf::preaggregate::DerivedListGranOk::new(d_m.cast(), pb_m.cast(), o_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_derived_list_granule_current(
    lb: *mut c_void,
    d: *const c_void,
    o: *const CSiftF2GranOffer,
    rec: *const c_void,
) -> Result<bool, SiftError> {
    let (d_m, o_m, rec_m) = (d.cast_mut(), o.cast_mut(), rec.cast_mut());
    let mut a = leaf::preaggregate::DerivedListGranuleCurrent::new(
        lb.cast(),
        d_m.cast(),
        o_m.cast(),
        rec_m.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_rows_known(
    vet: *mut c_void,
    vis: *mut c_void,
    o: *const CSiftF2GranOffer,
) -> Result<bool, SiftError> {
    let o_m = o.cast_mut();
    let mut a = leaf::preaggregate::AggPreaggRowsKnown::new(vet.cast(), vis.cast(), o_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_dead_baked(
    st: *const c_void,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> Result<bool, SiftError> {
    let (st_m, rec_m, o_m) = (st.cast_mut(), rec.cast_mut(), o.cast_mut());
    let mut a = leaf::preaggregate::PreaggDeadBaked::new(st_m.cast(), rec_m.cast(), o_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_vqual_absence(
    vq: *const c_void,
    o: *const CSiftF2GranOffer,
) -> Result<ZoneVerdict, SiftError> {
    let (vq_m, o_m) = (vq.cast_mut(), o.cast_mut());
    let mut a = leaf::preaggregate::AggPreaggVqualAbsence::new(6, vq_m.cast(), o_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(match a.oid0 {
        1 => ZoneVerdict::ZNone,
        2 => ZoneVerdict::ZAll,
        _ => ZoneVerdict::ZMaybe,
    })
}
pub(crate) unsafe fn sift_pg_map_gran_read_view<O>(
    rel: *mut HostRel,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    out: *mut O,
) -> Result<(), SiftError> {
    let pp_m = pp.cast_mut();
    let mut a = leaf::preaggregate::PreaggGranReadView::new(
        slot,
        cube,
        rel.cast(),
        pp_m.cast(),
        out.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
