use core::ffi::{c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;

use crate::abi::handles::sift_tarena_resize;
use crate::abi::par::{CSiftAggParNode, SIFT_TSLOT_INLINE};
use crate::abi::spec::{CSiftAggPipe, CSiftAggScanStats, CSiftAggSpec};
use crate::abi::state::agg_state_tail;
use crate::abi::vec::CSiftBatchSel;
use crate::abi::win_topn::CSiftTextSlot;
use crate::generic::eval::CAggGenAggHead;
use crate::par::node::sift_agg_par_node_summary;
use crate::pipe::exec::sift_agg_pipe_run;
use crate::scan::stats::CSiftAggParSummary;
use crate::scan::vet::CSiftAggVet;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::two::hash::CTwoHash;
use crate::two::hash_spill::{TwoPairFn, sift_rs_two_hash_join_spilled};
use crate::vexpr::ordered_set_scan::ExplainStateSnap;
use crate::win::partsort::{CPartSort, CSiftAggBatch, CSiftAggSource};
use crate::win::partsort_exec::{sift_rs_ps_close, sift_rs_ps_next};
use sift_abi::acc::Acc;
use sift_abi::handles::{
    AggGenAgg, SiftAggPipe, SiftAggPipeGate, SiftAggState, SiftAggVet, SiftTextArena, SiftTextSlot, TwoHash,
};
use sift_abi::pg::{FLOAT8OID, INVALID_BLOCK_NUMBER, INVALID_OID};
use sift_abi::{HostRel, HostSnap, PgExplainState, PgList, PgTupleDesc};
use sift_pg_base::pg::{PgBox, borrow::PgRef};
use sift_pg_base::sys::pg::*;
use sift_pg_core::sys::hll::{SiftHll, sift_hll_init};

const AGGGEN_INIT: i64 = 1;
const ERRCODE_INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE: c_int = ((b'2' - b'0') as c_int & 0x3F)
    | (((b'2' - b'0') as c_int & 0x3F) << 6)
    | (((b'0' - b'0') as c_int & 0x3F) << 12)
    | (((b'1' - b'0') as c_int & 0x3F) << 18)
    | (((b'X' - b'0') as c_int & 0x3F) << 24);

type SourceNextFn = Option<unsafe extern "C" fn(*mut CSiftAggSource, *mut CSiftAggBatch) -> bool>;
type SourceFetchFn =
    Option<unsafe extern "C" fn(*mut CSiftAggSource, u64, *const i16, i32, *mut u64, *mut bool) -> bool>;
type SourceCloseFn = Option<unsafe extern "C" fn(*mut CSiftAggSource)>;

#[repr(C)]
struct PipeRunCtx {
    p: *mut CSiftAggPipe,
    fact: *const *mut CSiftVec,
    bs: *mut CSiftBatchSel,
}

sift_pg_base::pg_plain_fns! {
    pub sift_agg_pipe_gated_rs(p: *mut SiftAggPipe, g: *const SiftAggPipeGate, run: extern "C-unwind" fn(*mut RawVoid), arg: *mut RawVoid) -> () => {
        let pipe = &mut *p.cast::<CSiftAggPipe>();
        let outer = pipe.gate;
        pipe.gate = g.cast();
        let res = sift_pg_base::pg::pg_try_call(|| run(arg));
        pipe.gate = outer;
        if let Err(e) = res {
            sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(e));
        }
    };
    pub sift_agg_pipe_run_gated_rs(p: *mut SiftAggPipe, fact: *const *mut CSiftVec, bs: *mut CSiftBatchSel, g: *const SiftAggPipeGate) -> () => {
        let mut r = PipeRunCtx { p: p.cast(), fact, bs };
        sift_agg_pipe_gated_rs(p, g, pipe_run_cb, (&raw mut r).cast());
    };
    pub sift_agg_vet_begin_rs(v: *mut SiftAggVet, heap: *mut HostRel, snap: *mut HostSnap, stats: *mut CSiftAggScanStats) -> () => {
        let dst = v.cast::<CSiftAggVet>();
        *dst = CSiftAggVet {
            heap,
            snap,
            fetch: table_index_fetch_begin(heap.cast()),
            slot: table_slot_create(heap.cast(), ptr::null_mut()).cast(),
            vmbuf: 0,
            vm_blk: INVALID_BLOCK_NUMBER,
            vm_visible: false,
            heard_xmin: 0,
            stats,
            vm_trusted: None,
            vm_arg: ptr::null_mut(),
        };
    };
    pub sift_agg_vet_end_rs(v: *mut SiftAggVet) -> () => {
        let vet = &*v.cast::<CSiftAggVet>();
        if vet.vmbuf != 0 {
            ReleaseBuffer(vet.vmbuf);
        }
        ExecDropSingleTupleTableSlot(vet.slot.cast());
        table_index_fetch_end(vet.fetch);
    };
    pub sift_agg_vet_fetch_tid(fetch: *mut IndexFetchTableData, snap: *mut HostSnap, slot: *mut sift_abi::HostSlot, addr: u64) -> bool => {
        let mut tid = ItemPointerData { ip_blkid: BlockIdData { bi_hi: 0, bi_lo: 0 }, ip_posid: 0 };
        ItemPointerSet(&mut tid, (addr >> 16) as BlockNumber, (addr & 0xFFFF) as OffsetNumber);
        let (mut again, mut dead) = (false, false);
        table_index_fetch_tuple(fetch, &raw mut tid, snap.cast(), slot.cast(), &raw mut again, &raw mut dead)
    };
    pub sift_agg_vet_fetch_rs(v: *mut SiftAggVet, addr: u64) -> bool => {
        let vet = &*v.cast::<CSiftAggVet>();
        sift_agg_vet_fetch_tid(vet.fetch, vet.snap, vet.slot, addr)
    };
    pub sift_agg_offset_value(offset: *mut ExprState, ec: *mut ExprContext) -> i64 => {
        let mut isn = true;
        let n = if !offset.is_null() { ExecEvalExprSwitchContext(offset, ec, &raw mut isn) as i64 } else { 0 };
        if !isn && n < 0 && errstart(ERROR as c_int, ptr::null()) {
            errcode(ERRCODE_INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE);
            errmsg_internal(c"OFFSET must not be negative".as_ptr());
            errfinish(c"pipe_pg.rs".as_ptr(), line!() as c_int, c"sift_agg_offset_value".as_ptr());
        }
        if isn { 0 } else { n }
    };
    pub sift_r3_ps_vtable(n: *mut SourceNextFn, f: *mut SourceFetchFn, c: *mut SourceCloseFn) -> () => {
        *n = Some(r3_ps_next_cb);
        *f = Some(r3_ps_fetch_cb);
        *c = Some(r3_ps_close_cb);
    };
    pub sift_two_hash_join_spilled_rs(h: *mut TwoHash, cd: *mut PgTupleDesc, emit: TwoPairFn, arg: *mut RawVoid) -> () => {
        let cs = if !cd.is_null() { MakeSingleTupleTableSlot(cd.cast(), &raw const TTSOpsMinimalTuple) } else { ptr::null_mut() };
        let ns = if (*h.cast::<CTwoHash>()).left && !cd.is_null() {
            ExecStoreAllNullTuple(MakeSingleTupleTableSlot(cd.cast(), &raw const TTSOpsVirtual))
        } else { ptr::null_mut() };
        let res = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_two_hash_join_spilled(
                    h.cast::<CTwoHash>().as_mut(),
                    cs.cast::<sift_abi::HostSlot>().as_ref(),
                    ns.cast::<sift_abi::HostSlot>().as_ref(),
                    emit,
                    arg.cast(),
                    Some(eb),
                )
            });
        });
        if !ns.is_null() { ExecDropSingleTupleTableSlot(ns); }
        if !cs.is_null() { ExecDropSingleTupleTableSlot(cs); }
        if let Err(e) = res {
            sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(e));
        }
    };
    pub sift_host_approx_ensure_acc(ga: *mut AggGenAgg, acc: *mut Acc) -> *mut SiftHll => {
        let head = &*ga.cast::<CAggGenAggHead>();
        let cx = (*head.cx.cast::<ExprContext>()).ecxt_per_tuple_memory;
        let h = MemoryContextAlloc(cx, size_of::<SiftHll>()).cast::<SiftHll>();
        sift_hll_init(h, cx.cast());
        (*acc).v0 = h as usize as u64;
        (*acc).n = AGGGEN_INIT;
        h
    };
    pub sift_host_approx_arg0_typid(ga: *const AggGenAgg) -> u32 => {
        let head = &*ga.cast::<CAggGenAggHead>();
        let col_idx = (*head.arg).col as usize;
        head.col[col_idx].typid
    };
    pub sift_explain_attribute(desc: *mut PgTupleDesc, index: c_int) -> *const c_char => {
        (*TupleDescAttr(desc.cast(), index as usize)).attname.data.as_ptr()
    };
    pub sift_explain_member(sp: *const CSiftAggSpec, desc: *mut PgTupleDesc, index: c_int, name: *mut *const c_char, path: *mut *mut PgList, r#type: *mut *const c_char) -> () => {
        let jm = (*sp).jmembers.cast::<List>();
        let m = (*(*jm).elements.add((index - 1) as usize)).ptr_value.cast::<List>();
        let e = (*m).elements;
        let attno = (*(*e.add(0)).ptr_value.cast::<Integer>()).ival;
        let typid = (*(*e.add(2)).ptr_value.cast::<Integer>()).ival as Oid;
        *name = (*TupleDescAttr(desc.cast(), (attno - 1) as usize)).attname.data.as_ptr();
        let mut p: *mut List = ptr::null_mut();
        let len = (*m).length.max(0) as usize;
        for i in 3..len {
            p = lappend(p, (*e.add(i)).ptr_value);
        }
        if !p.is_null() {
            let last_idx = ((*p).length - 1) as usize;
            let last = (*(*p).elements.add(last_idx)).ptr_value.cast::<Node>();
            if !last.is_null() && (*last).type_ == NodeTag::T_Const {
                (*p).length -= 1;
                if (*p).length == 0 { p = ptr::null_mut(); }
            }
        }
        *path = p.cast();
        *r#type = format_type_be(typid);
    };
    pub sift_explain_snapshot(node: *mut SiftAggState, es: *mut PgExplainState, snap: *mut ExplainStateSnap) -> () => {
        let tail = agg_state_tail(node.cast());
        let es_ref = &*es.cast::<ExplainState>();
        let mut ps = MaybeUninit::<CSiftAggParSummary>::zeroed();
        if es_ref.analyze && !tail.par.is_null() {
            sift_agg_par_node_summary(tail.par.cast::<CSiftAggParNode>(), ps.as_mut_ptr());
        }
        let ps = &*ps.as_ptr();
        let s0_desc = if tail.nsources > 0 {
            let s0 = &*tail.sources;
            let r = if !s0.index.is_null() { s0.index } else { s0.heap };
            RelationGetDescr(r.cast()).cast()
        } else { ptr::null_mut() };
        let s0_spec = if tail.nsources > 0 { (*tail.sources).spec } else { ptr::null() };
        *snap = ExplainStateSnap {
            spec: tail.spec,
            stats: &raw const tail.stats,
            fallback: tail.fallback.cast(),
            par: tail.par,
            rows: tail.rows,
            topk: tail.topk,
            group: tail.group.cast(),
            order: tail.order,
            star: tail.star,
            exec_budget_total: if !tail.exec_budget.is_null() { (*tail.exec_budget).total } else { 0 },
            exec_budget_peak: if !tail.exec_budget.is_null() { (*tail.exec_budget).peak_total } else { 0 },
            exec_budget_comp_peak: if !tail.exec_budget.is_null() { (*tail.exec_budget).comp_peak.as_ptr() } else { ptr::null() },
            src0_desc: s0_desc,
            src0_spec: s0_spec,
            nsources: tail.nsources,
            eflags: tail.eflags,
            star_passes: tail.star_passes,
            star_shared: tail.star_shared,
            star_multipass: tail.star_multipass,
            analyze: es_ref.analyze,
            verbose: es_ref.verbose,
            par_ran: ps.ran,
            par_heap_reread_rows: ps.heap_reread_rows,
            par_topk_dropped: ps.topk_dropped,
        };
    };
}

sift_pg_base::pg_try_status_fns! {
    pub sift_agg_offset_value_try(es: *mut RawVoid, ec: *mut RawVoid, out: *mut i64) => {
        *out = sift_agg_offset_value(es.cast(), ec.cast());
    };
    pub sift_pg_dist_callback(ar: *mut SiftTextArena, slot: *mut SiftTextSlot, p: *const c_char, is_min: u64, len: u64) => {
        let s = &mut *slot.cast::<CSiftTextSlot>();
        let len = len as u32;
        if s.n > 0 {
            let wlen = s.v1 as usize;
            let wptr = if (s.pad & SIFT_TSLOT_INLINE) != 0 {
                (&raw const s.v0).cast::<u8>()
            } else {
                s.v0 as usize as *const u8
            };
            let a = core::slice::from_raw_parts(p.cast::<u8>(), len as usize);
            let b = core::slice::from_raw_parts(wptr, wlen);
            let ord = a.cmp(b);
            if if is_min != 0 { ord != core::cmp::Ordering::Less } else { ord != core::cmp::Ordering::Greater } {
                s.n += 1;
                return;
            }
        }
        let room = (s.pad >> 8) as usize;
        let dst = if (len as usize) <= 8 {
            if room > 0 { sift_tarena_resize(ar.cast(), s.v0 as usize as *mut u8, room, 0); }
            s.v0 = 0;
            s.pad = SIFT_TSLOT_INLINE;
            (&raw mut s.v0).cast::<u8>()
        } else {
            let d = if room >= len as usize {
                s.v0 as usize as *mut u8
            } else {
                sift_tarena_resize(ar.cast(), if room != 0 { s.v0 as usize as *mut u8 } else { ptr::null_mut() }, room, len as usize)
            };
            s.v0 = d as usize as u64;
            s.pad = (room.max(len as usize) as u64) << 8;
            d
        };
        for i in 0..(len as usize) { *dst.add(i) = *p.cast::<u8>().add(i); }
        s.v1 = i64::from(len);
        s.n += 1;
    };
    pub sift_osa_accum(out: *mut f64) => {
        let mut s3: [Datum; 3] = [2.0_f64.to_bits() as Datum, 2000000000.014_f64.to_bits() as Datum, 0];
        let arr = construct_array_builtin(s3.as_mut_ptr(), 3, FLOAT8OID);
        let res = DirectFunctionCall2Coll(Some(float8_accum), INVALID_OID, arr as Datum, 1000000000.001_f64.to_bits() as Datum);
        let a = pg_detoast_datum_packed(res as *mut varlena).cast::<ArrayType>();
        let ndim = (*a).ndim.max(0) as usize;
        let data_off = ((*a).dataoffset as usize).max(size_of::<ArrayType>() + 2 * ndim * size_of::<c_int>());
        let aligned = (data_off + 7) & !7;
        let vals = a.cast::<u8>().add(aligned).cast::<f64>();
        *out = *vals.add(2);
    };
}

sift_pg_base::sys::c_pg_callbacks! {
    [unwind] pipe_run_cb(arg: *mut RawVoid) -> () => {
        let r = &*arg.cast::<PipeRunCtx>();
        sift_agg_pipe_run(r.p, r.fact, r.bs);
    };
    [c] r3_ps_next_cb(s: *mut CSiftAggSource, out: *mut CSiftAggBatch) -> bool => {
        let mut got = false;
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_ps_next(s.cast::<CPartSort>().as_mut(), out.as_mut(), Some(&mut got), PgRef::from_raw(eb))
        });
        got
    };
    [c] r3_ps_fetch_cb(s: *mut CSiftAggSource, tag: u64, a: *const i16, n: i32, v: *mut u64, nl: *mut bool) -> bool => {
        let inner = (*s.cast::<CPartSort>()).in_src;
        let f = (*inner).fetch.unwrap_unchecked();
        f(inner, tag, a, n, v, nl)
    };
    [c] r3_ps_close_cb(s: *mut CSiftAggSource) -> () => {
        sift_rs_ps_close(PgBox::from_raw(s.cast::<CPartSort>()));
    };
    pub [export] sift_agg_pipe_gated(p: *mut SiftAggPipe, g: *const SiftAggPipeGate, run: extern "C-unwind" fn(*mut RawVoid), arg: *mut RawVoid) -> () => {
        sift_agg_pipe_gated_rs(p, g, run, arg);
    };
    pub [export] sift_agg_pipe_run_gated(p: *mut SiftAggPipe, fact: *const *mut CSiftVec, bs: *mut CSiftBatchSel, g: *const SiftAggPipeGate) -> () => {
        sift_agg_pipe_run_gated_rs(p, fact, bs, g);
    };
    pub [export] sift_two_hash_join_spilled(h: *mut TwoHash, cd: *mut PgTupleDesc, emit: TwoPairFn, arg: *mut RawVoid) -> () => {
        sift_two_hash_join_spilled_rs(h, cd, emit, arg);
    };
    pub [export] sift_agg_vet_begin(v: *mut SiftAggVet, heap: *mut HostRel, snap: *mut HostSnap, stats: *mut CSiftAggScanStats) -> () => {
        sift_agg_vet_begin_rs(v, heap, snap, stats);
    };
    pub [export] sift_agg_vet_end(v: *mut SiftAggVet) -> () => {
        sift_agg_vet_end_rs(v);
    };
    pub [export] sift_agg_vet_fetch(v: *mut SiftAggVet, addr: u64) -> bool => {
        sift_agg_vet_fetch_rs(v, addr)
    };
}
