use super::*;
use crate::pg::NodeOpt;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer};
use crate::plan::host::{inlines, inspect, pg};
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::pg_try_call;
pub(crate) fn sort_support(
    lz: NodeOpt<'_>,
    index: u64,
    operator: u64,
    collation: u64,
    nulls_first: u64,
) -> Result<(), SiftError> {
    unsafe {
        let ssz = struct_size(SZ_SORTSUPPORTDATA) as usize;
        let ssup =
            (fd_addr(lz.as_ptr(), FD_SIFTSTARLAZY_TB_SSUP).cast::<u8>().add(index as usize * ssz)).cast::<c_void>();
        sift_pg_base::guard::opt_slice_mut(ssup.cast::<u8>(), ssz).fill(0);
        let cx = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_CX);
        fd_set_ptr(ssup.cast(), FD_SORTSUPPORTDATA_SSUP_CXT, cx);
        fd_set(ssup.cast(), FD_SORTSUPPORTDATA_SSUP_COLLATION, collation);
        fd_set(ssup.cast(), FD_SORTSUPPORTDATA_SSUP_NULLS_FIRST, u64::from(nulls_first != 0));
        pg_try_call(|| {
            PrepareSortSupportFromOrderingOp((operator) as u32, ssup.cast());
        })?;
        Ok(())
    }
}
pub(crate) unsafe fn initialize(lz: NodeOpt<'_>, state: NodeOpt<'_>, detach: u64) -> Result<*mut PgNode, SiftError> {
    let hp = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_HEAP);
    let ntb = fd_get(lz.as_ptr(), FD_SIFTSTARLAZY_SPEC_NTB);
    let ql = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_QUAL);
    let sl = unsafe { pg_try_call(|| (table_slot_create(hp.cast(), core::ptr::null_mut())).cast::<PgNode>()) }?;
    let bsl = if (ntb as i64) > 0 {
        unsafe { pg_try_call(|| (table_slot_create(hp.cast(), core::ptr::null_mut())).cast::<PgNode>()) }?
    } else {
        core::ptr::null_mut()
    };
    fd_set_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_SLOT, sl);
    fd_set_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_BEST_SLOT, bsl);
    fd_set(lz.as_ptr(), FD_SIFTSTARLAZY_MEMO_CAP, 64);
    fd_set(lz.as_ptr(), FD_SIFTSTARLAZY_MEMO_ARENA_CAP, 1024);
    if !ql.is_null() {
        let ec = unsafe { pg_try_call(|| (CreateStandaloneExprContext()).cast::<PgNode>()) }?;
        let es = fd_ptr(state.as_ptr(), FD_PLANSTATE_STATE);
        let pli = fd_ptr(es, FD_ESTATE_ES_PARAM_LIST_INFO);
        fd_set_ptr(ec, FD_EXPRCONTEXT_ECXT_SCANTUPLE, sl);
        fd_set_ptr(ec, FD_EXPRCONTEXT_ECXT_PARAM_LIST_INFO, pli);
        fd_set_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_ECONTEXT, ec);
    }
    let memo = pg::alloc_zero(64 * struct_size(SZ_LAZYMEMOENTRY))?;
    let arena = pg::alloc(1024)?;
    fd_set_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_MEMO, memo);
    fd_set_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_MEMO_ARENA, arena);
    if detach != 0 {
        unsafe { pg_try_call(|| sift_agg_exec_detach_bypassed(state.as_ptr().cast())) }?;
    }
    Ok(fd_addr(lz.as_ptr(), FD_SIFTSTARLAZY_RD_SHAPE))
}
pub(crate) fn close(lz: *mut PgNode) -> Result<(), SiftError> {
    let isc = fd_ptr(lz, FD_SIFTSTARLAZY_ISCAN);
    let risc = fd_ptr(lz, FD_SIFTSTARLAZY_RANGE_ISCAN);
    let sl = fd_ptr(lz, FD_SIFTSTARLAZY_SLOT);
    let bsl = fd_ptr(lz, FD_SIFTSTARLAZY_BEST_SLOT);
    let ec = fd_ptr(lz, FD_SIFTSTARLAZY_ECONTEXT);
    let ci = fd_get(lz, FD_SIFTSTARLAZY_CLOSE_INDEX);
    let ix = fd_ptr(lz, FD_SIFTSTARLAZY_INDEX);
    let cx = fd_ptr(lz, FD_SIFTSTARLAZY_CX);
    unsafe {
        pg_try_call(|| {
            if !isc.is_null() {
                index_endscan(isc.cast());
            }
            if !risc.is_null() {
                index_endscan(risc.cast());
            }
            if !sl.is_null() {
                ExecDropSingleTupleTableSlot(sl.cast());
            }
            if !bsl.is_null() {
                ExecDropSingleTupleTableSlot(bsl.cast());
            }
            if !ec.is_null() {
                FreeExprContext(ec.cast(), true);
            }
            if ci != 0 && !ix.is_null() {
                index_close(ix.cast(), 1);
            }
        })
    }?;
    unsafe {
        pg_try_call(|| {
            MemoryContextDelete(cx.cast());
        })
    }?;
    Ok(())
}
pub(crate) fn rescan(lz: NodeOpt<'_>, keys: NodeOpt<'_>, count: u64, range: i64) -> Result<(), SiftError> {
    let cx = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_CX);
    let hp = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_HEAP);
    let ix = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_INDEX);
    let snap = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_SNAPSHOT);
    let iss = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_ISS_PS);
    let lim = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_LIMIT_PS);
    let bsl = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_BEST_SLOT);
    let fd_sp = if range != 0 { FD_SIFTSTARLAZY_RANGE_ISCAN } else { FD_SIFTSTARLAZY_ISCAN };
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
    let mut sc = crate::pg::node_ptr(fd_get(lz.as_ptr(), fd_sp));
    if sc.is_null() {
        sc = inlines::sift_index_beginscan(hp, ix, snap.cast(), count as i64)?;
        fd_set(lz.as_ptr(), fd_sp, (sc) as usize as u64);
        inlines::sift_index_scan_set_instrument(sc, iss)?;
    }
    unsafe {
        pg_try_call(|| {
            index_rescan(sc.cast(), keys.as_ptr().cast(), (count) as i32, core::ptr::null_mut(), (0) as i32);
        })
    }?;
    drop(_mcxt);
    for ps in [iss, lim] {
        if !ps.is_null() {
            let ins = fd_ptr(ps, FD_PLANSTATE_INSTRUMENT);
            if !ins.is_null() {
                let nl = f64::from_bits(fd_get(ins, FD_INSTRUMENTATION_NLOOPS)) + 1.0;
                fd_set(ins, FD_INSTRUMENTATION_NLOOPS, nl.to_bits());
            }
        }
    }
    if !bsl.is_null() {
        pg::clear_tuple(bsl)?;
    }
    Ok(())
}
pub(crate) fn next_slot(lz: NodeOpt<'_>, range: u64, direction: u64) -> Result<u64, SiftError> {
    let cx = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_CX);
    let isc = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_ISCAN);
    let risc = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_RANGE_ISCAN);
    let sl = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_SLOT);
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
    let ok = unsafe {
        pg_try_call(|| {
            u64::from(index_getnext_slot((if range != 0 { risc } else { isc }).cast(), (direction) as i32, sl.cast()))
        })
    }?;
    Ok(ok)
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
            let sv = unsafe { &*text.as_ptr().cast::<ApStrView2>() };
            (unsafe {
                pg_try_call(|| {
                    (cstring_to_text_with_len((strview_bytes(sv).cast_mut()).cast(), (u64::from(sv.len)) as i32))
                        .cast::<PgNode>()
                })
            }?) as usize as u64
        }
        _ => value,
    };
    unsafe {
        pg_try_call(|| {
            ScanKeyInit(
                key.as_ptr().cast(),
                (attribute) as i16,
                (strategy & 0xFFFF) as u16,
                (strategy >> 16) as u32,
                d,
            );
        })
    }?;
    fd_set(key.as_ptr(), FD_SCANKEYDATA_SK_COLLATION, collation as u64);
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
    let c = p2u(fd_addr(lz.as_ptr(), FD_SIFTSTARLAZY_RD_PAY)) + (k as u64) * struct_size(SZ_STARCELL);
    let sr = row.as_ptr();
    let pi = p2u(fd_addr(sr, FD_SIFTSTARROW_PAY_I)) + (k as u64) * 8;
    let pp = p2u(fd_addr(sr, FD_SIFTSTARROW_PAY_P)) + (k as u64) * 8;
    let pl = p2u(fd_addr(sr, FD_SIFTSTARROW_PAY_LEN)) + (k as u64) * 4;
    let pn = p2u(fd_addr(sr, FD_SIFTSTARROW_PAY_NULL)) + (k as u64);
    unsafe {
        crate::plan::scope::scan_shell::put_cell_impl(
            &*crate::pg::node_ptr(c).cast(),
            sa.value as usize,
            sa.is_null != 0,
            false,
            false,
            crate::pg::node_ptr(pi).cast(),
            crate::pg::node_ptr(pp).cast(),
            crate::pg::node_ptr(pl).cast(),
            crate::pg::node_ptr(pn).cast(),
        )
    }?;
    Ok(())
}
pub(crate) fn copy_tid(slot: *mut PgNode, dest: *mut PgNode) -> Result<(), SiftError> {
    let src = fd_addr(slot, FD_TUPLETABLESLOT_TTS_TID);
    unsafe { sift_pg_base::guard::copy_opt(src.cast::<u8>(), dest.cast::<u8>(), 6) };
    Ok(())
}
pub(crate) fn save_tid(lz: NodeOpt<'_>) -> Result<(), SiftError> {
    let sl = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_SLOT);
    let bsl = fd_ptr(lz.as_ptr(), FD_SIFTSTARLAZY_BEST_SLOT);
    unsafe {
        sift_pg_base::guard::copy_opt(
            fd_addr(sl, FD_TUPLETABLESLOT_TTS_TID).cast::<u8>(),
            fd_addr(bsl, FD_TUPLETABLESLOT_TTS_TID).cast::<u8>(),
            6,
        )
    };
    Ok(())
}
pub(crate) fn cell_flags(lz: NodeOpt<'_>, index: u64) -> Result<u64, SiftError> {
    let ssz = struct_size(SZ_STARCELL);
    let kc = fd_addr(lz.as_ptr(), FD_SIFTSTARLAZY_RD_KEY).wrapping_byte_add((index * ssz) as usize);
    let pc = fd_addr(lz.as_ptr(), FD_SIFTSTARLAZY_RD_PAY).wrapping_byte_add((index * ssz) as usize);
    let kcls = fd_get(kc, FD_STARCELL_CLS);
    let knat = fd_get(kc, FD_STARCELL_NATIVE);
    let pcls = fd_get(pc, FD_STARCELL_CLS);
    Ok((kcls & 0xFFFF_FFFF) | (knat << 8) | ((pcls & 0xFFFF_FFFF) << 16))
}
pub(crate) fn allocate(context: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    pg::context_zero(context.as_ptr(), struct_size(SZ_SIFTSTARLAZY))
}
pub(crate) fn first_row(first: NodeOpt<'_>, quals: NodeOpt<'_>) -> Result<[*mut PgNode; 4], SiftError> {
    let ps = fd_ptr(first.as_ptr(), FD_SIFTAGGFIRSTROW_PS);
    let hp = fd_ptr(first.as_ptr(), FD_SIFTAGGFIRSTROW_HEAP);
    let ql = fd_ptr(first.as_ptr(), FD_SIFTAGGFIRSTROW_QUAL);
    let es = fd_ptr(ps, FD_PLANSTATE_STATE);
    let qcx = fd_ptr(es, FD_ESTATE_ES_QUERY_CXT);
    let snap = fd_ptr(es, FD_ESTATE_ES_SNAPSHOT);
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(qcx.cast()) };
    if ql.is_null() {
        let nq = unsafe { pg_try_call(|| (ExecInitQual(quals.as_ptr().cast(), ps.cast())).cast::<PgNode>()) }?;
        fd_set_ptr(first.as_ptr(), FD_SIFTAGGFIRSTROW_QUAL, nq);
    }
    let ec = unsafe { pg_try_call(|| (CreateExprContext(es.cast())).cast::<PgNode>()) }?;
    let s1 = unsafe { pg_try_call(|| (table_slot_create(hp.cast(), core::ptr::null_mut())).cast::<PgNode>()) }?;
    let s2a = pg::single_slot(inspect::relation_desc(hp), 0)?;
    let sc = inlines::sift_table_beginscan(hp, snap.cast(), 0, ptr::null_mut())?;
    Ok([ec, s1, s2a, sc])
}
pub(crate) fn bind_pipe(
    pipe: NodeOpt<'_>,
    dimension: NodeOpt<'_>,
    found: NodeOpt<'_>,
    index: u64,
    parts: u64,
    part: u64,
) -> Result<(), SiftError> {
    arr_rw(fd_addr(pipe.as_ptr(), FD_SIFTAGGPIPE_DIM), 8, index, true, (dimension.as_ptr()) as usize as u64);
    arr_rw(fd_addr(pipe.as_ptr(), FD_SIFTAGGPIPE_FOUND), 8, index, true, (found.as_ptr()) as usize as u64);
    arr_rw(fd_addr(pipe.as_ptr(), FD_SIFTAGGPIPE_NPARTS), 4, index, true, parts);
    arr_rw(fd_addr(pipe.as_ptr(), FD_SIFTAGGPIPE_PART), 4, index, true, part);
    Ok(())
}
pub(crate) fn strategy(relation: NodeOpt<'_>, operator: u64, index: u64) -> Result<u64, SiftError> {
    let opf = arr_rw(field_pointer(relation.as_ptr(), FD_RELATIONDATA_RD_OPFAMILY), 4, index, false, 0);
    pg::operator_strategy(operator, opf)
}
