use crate::pg::{NodeOpt, required_node};
use crate::plan::fields::{child, set_fields};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};

use super::*;
use crate::plan::host::client::{fd_get, fd_set};
use crate::plan::host::{inlines, inspect, invoke, pg};
use crate::plan::scope::scan_shell::CStarRead;
use crate::plan::star::lazy::{CLazyShared, SiftRsLazySpecPrefix};
use crate::plan::star::lazy_probe::CLazyMemoEntry;
use sift_abi::PgNode;
use sift_cost::star::dim_cost::{STAR_MAX_KEYS, STAR_MAX_PAY};
use sift_pg_agg_exec::abi::spec::CSiftAggPipe;
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as pg_type;
#[repr(C)]
struct FirstRow {
    ps: *mut pg_type::PlanState,
    heap: pg_type::Relation,
    qual: *mut pg_type::ExprState,
}
#[repr(C)]
pub(crate) struct LazyScan {
    pub(crate) cx: pg_type::MemoryContext,
    pub(crate) dim_cx: pg_type::MemoryContext,
    pub(crate) probe_cx: pg_type::MemoryContext,
    pub(crate) heap: pg_type::Relation,
    pub(crate) index: pg_type::Relation,
    pub(crate) close_index: bool,
    pub(crate) limit_ps: *mut pg_type::PlanState,
    pub(crate) iss_ps: *mut pg_type::PlanState,
    pub(crate) snapshot: pg_type::Snapshot,
    pub(crate) spec: SiftRsLazySpecPrefix,
    iscan: pg_type::IndexScanDesc,
    range_iscan: pg_type::IndexScanDesc,
    pub(crate) can_range: bool,
    pub(crate) range_ge_proc: u32,
    pub(crate) range_le_proc: u32,
    pub(crate) slot: *mut pg_type::TupleTableSlot,
    pub(crate) best_slot: *mut pg_type::TupleTableSlot,
    pub(crate) econtext: *mut pg_type::ExprContext,
    pub(crate) qual: *mut pg_type::ExprState,
    pub(crate) rd: CStarRead,
    pub(crate) npay: i32,
    pub(crate) const_skey: [pg_type::ScanKeyData; STAR_MAX_KEYS],
    pub(crate) idx_col: [i16; STAR_MAX_KEYS],
    pub(crate) col_to_key: [u8; STAR_MAX_KEYS],
    pub(crate) key_eq_proc: [u32; STAR_MAX_KEYS],
    pub(crate) pay_attnum: [i16; STAR_MAX_PAY],
    tb_ssup: [pg_type::SortSupportData; STAR_MAX_KEYS],
    pub(crate) memo: *mut CLazyMemoEntry,
    pub(crate) memo_cap: u32,
    pub(crate) memo_used: u32,
    pub(crate) memo_arena: *mut i8,
    pub(crate) memo_arena_used: u64,
    pub(crate) memo_arena_cap: u64,
    pub(crate) orig_budget: u64,
    pub(crate) shared: *mut CLazyShared,
    pub(crate) shared_hit: bool,
    pub(crate) shared_pay_map: [i8; STAR_MAX_PAY],
    pub(crate) shared_pay_mask: u32,
}
const _: () = {
    assert!(size_of::<LazyScan>() == 2064);
    assert!(core::mem::offset_of!(LazyScan, rd) == 344);
    assert!(core::mem::offset_of!(LazyScan, tb_ssup) == 1472);
    assert!(core::mem::offset_of!(LazyScan, memo) == 1984);
};
pub(crate) fn sort_support(
    lz: NodeOpt<'_>,
    index: u64,
    operator: u64,
    collation: u64,
    nulls_first: u64,
) -> Result<(), SiftError> {
    unsafe {
        let lz = &mut *lz.as_ptr().cast::<LazyScan>();
        let ssup = &mut lz.tb_ssup[index as usize];
        *ssup = pg_type::SortSupportData {
            ssup_cxt: lz.cx,
            ssup_collation: collation as u32,
            ssup_nulls_first: nulls_first != 0,
            ssup_reverse: false,
            ssup_attno: 0,
            ssup_extra: ptr::null_mut(),
            comparator: None,
            abbreviate: false,
            abbrev_converter: None,
            abbrev_abort: None,
            abbrev_full_comparator: None,
        };
        pg_try_call(|| {
            PrepareSortSupportFromOrderingOp((operator) as u32, ptr::from_mut(ssup).cast());
        })?;
        Ok(())
    }
}
pub(crate) fn initialize<'pg>(
    lz: &'pg mut LazyScan,
    state: NodeOpt<'_>,
    detach: u64,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    lz.slot = pg::table_slot(lz.heap.cast())?.cast();
    lz.best_slot = if lz.spec.ntb > 0 { pg::table_slot(lz.heap.cast())?.cast() } else { ptr::null_mut() };
    lz.memo_cap = 64;
    lz.memo_arena_cap = 1024;
    if !lz.qual.is_null() {
        let ec = pg::standalone_context()?;
        let es = child!(&state.as_ptr(), PlanState, state).as_ptr();
        let pli = required_node::<pg_type::EState>(&es)?.es_param_list_info();
        set_fields!(ec, ExprContext, ecxt_scantuple = lz.slot, ecxt_param_list_info = pli as _);
        lz.econtext = ec.cast();
    }
    lz.memo = pg::alloc_zero(u64::from(lz.memo_cap) * size_of::<CLazyMemoEntry>() as u64)?.cast();
    lz.memo_arena = pg::alloc(lz.memo_arena_cap)?.cast();
    if detach != 0 {
        sift_agg_exec_detach_bypassed(crate::plan::fields::typed(state))?;
    }
    unsafe { sift_pg_base::pg::planner::live(ptr::addr_of_mut!(lz.rd.shape)) }
}
pub(crate) fn close(lz: NodeOpt<'_>) -> Result<(), SiftError> {
    let lz = unsafe { &*lz.as_ptr().cast::<LazyScan>() };
    let cx = lz.cx;
    unsafe {
        pg_try_call(|| {
            for scan in [lz.iscan, lz.range_iscan] {
                if !scan.is_null() {
                    index_endscan(scan.cast());
                }
            }
            for slot in [lz.slot, lz.best_slot] {
                if !slot.is_null() {
                    ExecDropSingleTupleTableSlot(slot.cast());
                }
            }
            if !lz.econtext.is_null() {
                FreeExprContext(lz.econtext.cast(), true);
            }
            if lz.close_index && !lz.index.is_null() {
                index_close(lz.index.cast(), 1);
            }
        })?;
        pg_try_call(|| MemoryContextDelete(cx.cast()))
    }
}
pub(crate) fn rescan(lz: NodeOpt<'_>, keys: NodeOpt<'_>, count: u64, range: i64) -> Result<(), SiftError> {
    let lz = unsafe { &mut *lz.as_ptr().cast::<LazyScan>() };
    let mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(lz.cx.cast()) };
    let sc = if range != 0 { &mut lz.range_iscan } else { &mut lz.iscan };
    if sc.is_null() {
        *sc = inlines::sift_index_beginscan(lz.heap.cast(), lz.index.cast(), lz.snapshot.cast(), count as i64)?.cast();
        unsafe { inlines::sift_ap_index_scan_set_instrument(sc.cast(), lz.iss_ps.cast()) };
    }
    invoke::caught!(index_rescan, sc.cast(), keys.as_ptr().cast(), count as i32, ptr::null_mut(), 0)?;
    drop(mcxt);
    for ps in [lz.iss_ps, lz.limit_ps] {
        if !ps.is_null() {
            let ins = required_node::<pg_type::PlanState>(&ps.cast())?.instrument().cast::<PgNode>();
            if !ins.is_null() {
                let nl = f64::from_bits(fd_get(ins, FD_INSTRUMENTATION_NLOOPS)) + 1.0;
                fd_set(ins, FD_INSTRUMENTATION_NLOOPS, nl.to_bits());
            }
        }
    }
    if !lz.best_slot.is_null() {
        pg::clear_tuple(lz.best_slot.cast())?;
    }
    Ok(())
}
pub(crate) fn next_slot(lz: NodeOpt<'_>, range: u64, direction: u64) -> Result<u64, SiftError> {
    unsafe {
        let lz = &*lz.as_ptr().cast::<LazyScan>();
        let scan = if range != 0 { lz.range_iscan } else { lz.iscan };
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(lz.cx.cast());
        pg_try_call(|| u64::from(index_getnext_slot(scan.cast(), direction as i32, lz.slot.cast())))
    }
}
pub(crate) fn scan_key(
    key: NodeOpt<'_>,
    text: NodeOpt<'_>,
    attribute: u64,
    strategy: u64,
    type_id: u64,
    value: u64,
    collation: i64,
) -> Result<(), SiftError> {
    let ty = type_id as u32;
    let d = match ty {
        21 | 23 => sift_abi::datum::from_int(ty, value as i64) as u64,
        25 | 1043 | 1042 => {
            let sv = unsafe { &*text.as_ptr().cast::<sift_abi::agg::SiftStrView>() };
            let bytes = if sv.len <= 12 { sv.prefix.as_ptr() } else { crate::pg::u64_const::<u8>(sv.u) };
            invoke::caught!(cstring_to_text_with_len, bytes.cast_mut().cast(), sv.len as i32)? as usize as u64
        }
        _ => value,
    };
    invoke::caught!(ScanKeyInit, key.as_ptr().cast(), attribute as i16, strategy as u16, (strategy >> 16) as u32, d)?;
    unsafe { (*key.as_ptr().cast::<pg_type::ScanKeyData>()).sk_collation = collation as u32 };
    Ok(())
}
pub(crate) fn write_payload(
    lz: NodeOpt<'_>,
    slot: NodeOpt<'_>,
    row: NodeOpt<'_>,
    attribute: u64,
    index: u64,
) -> Result<(), SiftError> {
    let sa = pg::slot_attr(slot.as_ptr(), attribute as i64)?;
    let k = index as usize;
    unsafe {
        let lz = &*lz.as_ptr().cast::<LazyScan>();
        crate::plan::scope::scan_shell::put_cell_impl(
            &lz.rd.pay[k],
            sa.value as usize,
            sa.is_null != 0,
            false,
            false,
            &mut *row.as_ptr().cast(),
            k,
        )
    }
}
pub(crate) fn copy_tid(slot: NodeOpt<'_>, dest: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe {
        dest.as_ptr()
            .cast::<pg_type::ItemPointerData>()
            .write_unaligned((*slot.as_ptr().cast::<pg_type::TupleTableSlot>()).tts_tid)
    };
    Ok(())
}
pub(crate) fn save_tid(lz: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe {
        let lz = &*lz.as_ptr().cast::<LazyScan>();
        (*lz.best_slot).tts_tid = (*lz.slot).tts_tid;
    }
    Ok(())
}
pub(crate) fn cell_flags(lz: NodeOpt<'_>, index: u64) -> Result<u64, SiftError> {
    let rd = unsafe { &(*lz.as_ptr().cast::<LazyScan>()).rd };
    Ok(packed_flags(rd, index as usize))
}
fn packed_flags(rd: &CStarRead, index: usize) -> u64 {
    let key = rd.key.get(index).map_or(0, |k| u64::from(k.cls) | (u64::from(k.native) << 8));
    key | (u64::from(rd.pay[index].cls) << 16)
}
#[test]
fn payload_columns_can_outnumber_keys() {
    use crate::plan::scope::scan_shell::CStarCell;
    let cell = CStarCell { cls: 0, typid: 0, native: false, _pad0: 0, typlen: 0 };
    let mut rd = CStarRead {
        shape: sift_pg_base::zero::FromZeros::new_zeroed(),
        key: [cell; STAR_MAX_KEYS],
        pay: [cell; STAR_MAX_PAY],
        range_tc: ptr::null_mut(),
    };
    for (i, key) in rd.key.iter_mut().enumerate() {
        key.cls = i as u32 + 1;
        key.native = true;
    }
    for i in 0..STAR_MAX_PAY {
        rd.pay[i].cls = i as u32 + 1;
        let key = if i < STAR_MAX_KEYS { 256 + i + 1 } else { 0 };
        assert_eq!(packed_flags(&rd, i), (((i + 1) << 16) | key) as u64);
    }
}
pub(crate) fn allocate(context: McxtRef<'_>) -> Result<PgRef<'_, PgNode>, SiftError> {
    unsafe { sift_pg_base::pg::planner::live(pg::context_zero(context.as_ptr().cast(), size_of::<LazyScan>() as u64)?) }
}
pub(crate) fn first_row<'pg>(
    first: NodeOpt<'pg>,
    quals: NodeOpt<'_>,
) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    let first = unsafe { &mut *first.as_ptr().cast::<FirstRow>() };
    let ps = first.ps.cast::<PgNode>();
    let hp = first.heap.cast::<PgNode>();
    let es = child!(&ps, PlanState, state).as_ptr();
    let estate = required_node::<pg_type::EState>(&es)?;
    let qcx = estate.es_query_cxt();
    let snap = estate.es_snapshot();
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(qcx.cast()) };
    if first.qual.is_null() {
        first.qual = invoke::caught!(ExecInitQual, quals.as_ptr().cast(), ps.cast())?.cast();
    }
    let ec = pg::expr_context(es.cast())?;
    let s1 = pg::table_slot(hp.cast())?;
    let s2a = pg::single_slot(
        inspect::relation_desc(unsafe { sift_pg_base::pg::planner::live(hp)? }).as_ptr().cast::<PgNode>(),
        0,
    )?;
    let mut scan = ptr::null_mut();
    unsafe {
        sift_pg_base::host_result!(inlines::sift_ap_table_beginscan(
            hp.cast(),
            snap.cast(),
            0,
            ptr::null_mut(),
            &raw mut scan
        ))
    }?;
    Ok(unsafe { (PgRef::from_raw(ec), PgRef::from_raw(s1), PgRef::from_raw(s2a), PgRef::from_raw(scan.cast())) })
}
pub(crate) fn bind_pipe(
    pipe: NodeOpt<'_>,
    dimension: NodeOpt<'_>,
    found: NodeOpt<'_>,
    index: u64,
    parts: u64,
    part: u64,
) -> Result<(), SiftError> {
    let pipe = unsafe { &mut *pipe.as_ptr().cast::<CSiftAggPipe>() };
    let i = index as usize;
    pipe.dim[i] = dimension.as_ptr().cast();
    pipe.found[i] = found.as_ptr().cast();
    pipe.nparts[i] = parts as u32;
    pipe.part[i] = part as u32;
    Ok(())
}
pub(crate) fn strategy(relation: NodeOpt<'_>, operator: u64, index: u64) -> Result<u64, SiftError> {
    let rel = relation.as_ptr().cast::<pg_type::RelationData>();
    let opf = unsafe { u64::from(*(*rel).rd_opfamily.add(index as usize)) };
    pg::operator_strategy(operator, opf)
}
