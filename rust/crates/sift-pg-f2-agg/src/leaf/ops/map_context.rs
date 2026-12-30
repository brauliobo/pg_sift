use crate::preagg::elem_month::CSiftF2GranOffer;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, PgBitmapset, PgList, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::CSiftVec;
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
    err: *mut SiftErrBuf,
) -> *mut PgList {
    #[allow(unused_unsafe)]
    let Some(a) =
        super::ok_opt(unsafe { (leaf::primitives::Lappend::new(l.cast(), item)).with_status(err) })
    else {
        return l;
    };
    a.arg0.cast()
}
pub(crate) unsafe fn sift_pg_map_var_attno(v: *const c_void) -> c_int {
    let a = unsafe { node_view(v.cast_mut().cast(), false) };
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
pub(crate) unsafe fn sift_pg_map_float_overflow(err: *mut SiftErrBuf) {
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe { (leaf::primitives::FloatOverflowError::default()).with_status(err) };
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
    let _a = unsafe {
        leaf::preaggregate::PreaggNoteElemHit::new(
            cube,
            s.cast_mut().cast(),
            o.cast_mut().cast(),
            stats.cast(),
        )
        .query()
    };
}
pub(crate) unsafe fn sift_pg_map_cell_count_get<T>(
    c: *const c_void,
    k: c_int,
    slot: u32,
    out: *mut T,
) -> bool {
    let a = unsafe {
        leaf::preaggregate::PreaggCellCountsGet::new(slot, k, c.cast_mut().cast(), out.cast())
            .query()
    };
    a.flag0
}
pub(crate) unsafe fn sift_pg_map_record_covers_offer(
    st: *const c_void,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> bool {
    let a = unsafe {
        leaf::preaggregate::PreaggRecordCoversOffer::new(
            st.cast_mut().cast(),
            rec.cast_mut().cast(),
            o.cast_mut().cast(),
        )
        .query()
    };
    a.flag0
}
pub(crate) unsafe fn sift_pg_map_part_cube_stats<O>(cubes: *const c_void, k: c_int, out: *mut O) {
    let _a = unsafe {
        leaf::preaggregate::PreaggPartCubeStats::new(k, cubes.cast_mut().cast(), out.cast()).query()
    };
}
pub(crate) use crate::leaf::ops::two_level_storage::sift_f2pg_two_rel_has_emb_preagg as sift_pg_map_rel_has_embedded_preagg;
pub(crate) unsafe fn sift_pg_map_elem_eval(
    eev: *mut sift_abi::handles::SiftAggElemEval,
    ev: *const CSiftVec,
    n: u32,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) {
    let mut a =
        leaf::preaggregate::AggElemEval::new(n, eev.cast(), ev.cast_mut().cast(), keep.cast());
    unsafe { a.call(err) };
}
pub(crate) unsafe fn sift_pg_map_un_emit_derive_all(
    em: *const c_void,
    n: u32,
    err: *mut SiftErrBuf,
) {
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe {
        (leaf::preaggregate::UnEmitDerivePairs::new(n, em.cast_mut().cast())).with_status(err)
    };
}
pub(crate) unsafe fn sift_pg_map_un_emit_derive(
    em: *const c_void,
    k: c_int,
    is_pg: bool,
    n: u32,
    err: *mut SiftErrBuf,
) {
    unsafe {
        if is_pg {
            leaf::preaggregate::un_emit_pg_pairs(em.cast_mut().cast(), k, err)
        } else {
            leaf::preaggregate::un_emit_arith_pairs(em.cast_mut().cast(), n, k, err)
        }
    };
}
pub(crate) unsafe fn sift_pg_map_group_update_dist<B>(
    g: *mut c_void,
    da: *const c_int,
    nd: c_int,
    bs: *const B,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    af: bool,
    err: *mut SiftErrBuf,
) {
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe {
        (leaf::preaggregate::AggGroupUpdateDistBatch::new(
            nd,
            af,
            g.cast(),
            da.cast_mut().cast(),
            bs.cast_mut().cast(),
            kv.cast_mut().cast(),
            av.cast_mut().cast(),
        ))
        .with_status(err)
    };
}
pub(crate) unsafe fn sift_pg_map_group_update_cells<B>(
    g: *mut c_void,
    bs: *const B,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    acc: *const c_void,
    err: *mut SiftErrBuf,
) {
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe {
        (leaf::preaggregate::AggGroupUpdateCells::new(
            g.cast(),
            bs.cast_mut().cast(),
            kv.cast_mut().cast(),
            av.cast_mut().cast(),
            acc.cast_mut().cast(),
        ))
        .with_status(err)
    };
}
pub(crate) unsafe fn sift_pg_map_dist_read<G, R>(
    g: *const G,
    r: *const R,
    err: *mut SiftErrBuf,
) -> *const u8 {
    let mut a =
        leaf::preaggregate::PreaggGranDistRead::new(g.cast_mut().cast(), r.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_pg_map_dist_values<R>(
    r: *const R,
    b: *const u8,
    dv: *mut i64,
    cap: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::preaggregate::PreaggDistValues::new(
            4,
            cap,
            r.cast_mut().cast(),
            b.cast_mut().cast(),
            dv.cast(),
        ))
        .with_status(err)
    }) else {
        return 0;
    };
    a.oid0
}
pub(crate) unsafe fn sift_pg_map_dist_batch_read<G, R>(
    g: *const G,
    refs: *const *const R,
    n: c_int,
    bufs: *mut *const u8,
    err: *mut SiftErrBuf,
) {
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe {
        (leaf::preaggregate::PreaggGranDistBatchRead::new(
            n,
            g.cast_mut().cast(),
            refs.cast_mut().cast(),
            bufs.cast(),
        ))
        .with_status(err)
    };
}
pub(crate) unsafe fn sift_pg_map_eval_jexpr<B, O>(
    pg: *mut c_void,
    ins: *const *const CSiftVec,
    bs: *const B,
    out: *mut O,
    err: *mut SiftErrBuf,
) {
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe {
        (leaf::preaggregate::AggPgexprDerive::new(
            pg.cast(),
            ins.cast_mut().cast(),
            bs.cast_mut().cast(),
            out.cast(),
        ))
        .with_status(err)
    };
}
pub(crate) unsafe fn sift_pg_map_gran_wire_len(
    rel: *mut HostRel,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    err: *mut SiftErrBuf,
) -> u64 {
    let mut a =
        leaf::preaggregate::PreaggGranWireLen::new(slot, cube, rel.cast(), pp.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return 0;
    }
    a.value0
}
pub(crate) unsafe fn sift_pg_map_gran_live_dirty(
    st: *const c_void,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    bloom: u64,
    inputs: *const PgBitmapset,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::PreaggGranLiveDirty::new(
        bloom,
        st.cast_mut().cast(),
        rec.cast_mut().cast(),
        o.cast_mut().cast(),
        inputs.cast_mut().cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_part_open_desc(
    rel: *mut HostRel,
    desc: *const sift_abi::PgTupleDesc,
    err: *mut SiftErrBuf,
) -> *const c_void {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::preaggregate::PartOpenDesc::new(true, rel.cast(), desc.cast_mut().cast()))
            .with_status(err)
    }) else {
        return ptr::null();
    };
    a.arg0.cast()
}
pub(crate) unsafe fn sift_pg_map_cell_counts_read(
    idx: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::preaggregate::PreaggCellCountsRead::new(idx.cast(), part.cast_mut().cast()))
            .with_status(err)
    }) else {
        return ptr::null_mut();
    };
    a.arg0.cast()
}
pub(crate) unsafe fn sift_pg_map_stored_implied_preds(
    st: *const c_void,
    rel: *mut HostRel,
    sch: *const c_void,
    preds: *const c_void,
    npred: c_int,
    err: *mut SiftErrBuf,
) -> *mut PgBitmapset {
    let (st, a) = unsafe {
        leaf::preaggregate::PreaggStoredImpliedPreds::new(
            npred,
            st.cast_mut(),
            rel.cast(),
            sch.cast_mut().cast(),
            preds.cast_mut().cast(),
        )
        .with_status(err)
    };
    if st == SiftStatus::Ok {
        a.arg0.cast()
    } else {
        ptr::null_mut()
    }
}
pub(crate) unsafe fn sift_pg_map_stored_sort<Q>(
    list: *mut sift_abi::PgList,
    pref: u32,
    heap: *mut HostRel,
    base: *mut u8,
    req: *const Q,
    err: *mut SiftErrBuf,
) {
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe {
        (leaf::preaggregate::PreaggStoredSort::new(
            pref,
            list.cast(),
            heap.cast(),
            base.cast(),
            req.cast_mut().cast(),
        ))
        .with_status(err)
    };
}
pub(crate) unsafe fn sift_pg_map_derived_list_gran_ok(
    d: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::DerivedListGranOk::new(
        d.cast_mut().cast(),
        pb.cast_mut().cast(),
        o.cast_mut().cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_derived_list_granule_current(
    lb: *mut c_void,
    d: *const c_void,
    o: *const CSiftF2GranOffer,
    rec: *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::DerivedListGranuleCurrent::new(
        lb.cast(),
        d.cast_mut().cast(),
        o.cast_mut().cast(),
        rec.cast_mut().cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_rows_known(
    vet: *mut c_void,
    vis: *mut c_void,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a =
        leaf::preaggregate::AggPreaggRowsKnown::new(vet.cast(), vis.cast(), o.cast_mut().cast());
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_dead_baked(
    st: *const c_void,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::PreaggDeadBaked::new(
        st.cast_mut().cast(),
        rec.cast_mut().cast(),
        o.cast_mut().cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_vqual_absence(
    vq: *const c_void,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> ZoneVerdict {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::preaggregate::AggPreaggVqualAbsence::new(
            6,
            vq.cast_mut().cast(),
            o.cast_mut().cast(),
        ))
        .with_status(err)
    }) else {
        return ZoneVerdict::ZMaybe;
    };
    match a.oid0 {
        1 => ZoneVerdict::ZNone,
        2 => ZoneVerdict::ZAll,
        _ => ZoneVerdict::ZMaybe,
    }
}
pub(crate) unsafe fn sift_pg_map_gran_read_view<O>(
    rel: *mut HostRel,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    out: *mut O,
    err: *mut SiftErrBuf,
) {
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe {
        (leaf::preaggregate::PreaggGranReadView::new(
            slot,
            cube,
            rel.cast(),
            pp.cast_mut().cast(),
            out.cast(),
        ))
        .with_status(err)
    };
}
