use super::*;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::inlines;
use crate::plan::host::{inspect, invoke, pg};
use core::ffi::c_void;
pub(crate) fn sort_support(
    lz: *mut sift_abi::PgNode,
    index: u64,
    operator: u64,
    collation: u64,
    nulls_first: u64,
) -> Result<(), SiftError> {
    unsafe {
        let ssz = struct_size(SZ_SORTSUPPORTDATA) as usize;
        let ssup = (fd_addr(lz, FD_SIFTSTARLAZY_TB_SSUP)
            .cast::<u8>()
            .add(index as usize * ssz))
        .cast::<c_void>();
        ptr::write_bytes(ssup.cast::<u8>(), 0, ssz);
        let cx = fd_ptr(lz, FD_SIFTSTARLAZY_CX);
        fd_set_ptr(ssup.cast(), FD_SORTSUPPORTDATA_SSUP_CXT, cx);
        fd_set(ssup.cast(), FD_SORTSUPPORTDATA_SSUP_COLLATION, collation);
        fd_set(
            ssup.cast(),
            FD_SORTSUPPORTDATA_SSUP_NULLS_FIRST,
            u64::from(nulls_first != 0),
        );
        invoke::void_u32_ptr(
            PrepareSortSupportFromOrderingOp as *mut sift_abi::PgNode,
            operator,
            ssup.cast(),
        )?;
        Ok(())
    }
}
pub(crate) fn initialize(
    lz: *mut sift_abi::PgNode,
    state: *mut sift_abi::PgNode,
    detach: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let hp = fd_ptr(lz, FD_SIFTSTARLAZY_HEAP);
    let ntb = fd_get(lz, FD_SIFTSTARLAZY_SPEC_NTB);
    let ql = fd_ptr(lz, FD_SIFTSTARLAZY_QUAL);
    let sl = invoke::ptr_ptr_ptr(
        table_slot_create as *mut sift_abi::PgNode,
        hp,
        core::ptr::null_mut(),
    )?;
    let bsl = if (ntb as i64) > 0 {
        invoke::ptr_ptr_ptr(
            table_slot_create as *mut sift_abi::PgNode,
            hp,
            core::ptr::null_mut(),
        )?
    } else {
        core::ptr::null_mut::<sift_abi::PgNode>().cast()
    };
    fd_set_ptr(lz, FD_SIFTSTARLAZY_SLOT, sl);
    fd_set_ptr(lz, FD_SIFTSTARLAZY_BEST_SLOT, bsl);
    fd_set(lz, FD_SIFTSTARLAZY_MEMO_CAP, 64);
    fd_set(lz, FD_SIFTSTARLAZY_MEMO_ARENA_CAP, 1024);
    if !ql.is_null() {
        let ec = invoke::ptr(CreateStandaloneExprContext as *mut sift_abi::PgNode)?;
        let es = fd_ptr(state, FD_PLANSTATE_STATE);
        let pli = fd_ptr(es, FD_ESTATE_ES_PARAM_LIST_INFO);
        fd_set_ptr(ec, FD_EXPRCONTEXT_ECXT_SCANTUPLE, sl);
        fd_set_ptr(ec, FD_EXPRCONTEXT_ECXT_PARAM_LIST_INFO, pli);
        fd_set_ptr(lz, FD_SIFTSTARLAZY_ECONTEXT, ec);
    }
    let memo = pg::alloc_zero(64 * struct_size(SZ_LAZYMEMOENTRY))?;
    let arena = pg::alloc(1024)?;
    fd_set_ptr(lz, FD_SIFTSTARLAZY_MEMO, memo);
    fd_set_ptr(lz, FD_SIFTSTARLAZY_MEMO_ARENA, arena);
    if detach != 0 {
        invoke::void_ptr(
            sift_agg_exec_detach_bypassed as *mut sift_abi::PgNode,
            state,
        )?;
    }
    Ok(fd_addr(lz, FD_SIFTSTARLAZY_RD_SHAPE))
}
pub(crate) fn close(lz: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let isc = fd_ptr(lz, FD_SIFTSTARLAZY_ISCAN);
    let risc = fd_ptr(lz, FD_SIFTSTARLAZY_RANGE_ISCAN);
    let sl = fd_ptr(lz, FD_SIFTSTARLAZY_SLOT);
    let bsl = fd_ptr(lz, FD_SIFTSTARLAZY_BEST_SLOT);
    let ec = fd_ptr(lz, FD_SIFTSTARLAZY_ECONTEXT);
    let ci = fd_get(lz, FD_SIFTSTARLAZY_CLOSE_INDEX);
    let ix = fd_ptr(lz, FD_SIFTSTARLAZY_INDEX);
    let cx = fd_ptr(lz, FD_SIFTSTARLAZY_CX);
    if !isc.is_null() {
        invoke::void_ptr(index_endscan as *mut sift_abi::PgNode, isc)?;
    }
    if !risc.is_null() {
        invoke::void_ptr(index_endscan as *mut sift_abi::PgNode, risc)?;
    }
    if !sl.is_null() {
        invoke::void_ptr(ExecDropSingleTupleTableSlot as *mut sift_abi::PgNode, sl)?;
    }
    if !bsl.is_null() {
        invoke::void_ptr(ExecDropSingleTupleTableSlot as *mut sift_abi::PgNode, bsl)?;
    }
    if !ec.is_null() {
        invoke::void_ptr_bool(FreeExprContext as *mut sift_abi::PgNode, ec, 1)?;
    }
    if ci != 0 && !ix.is_null() {
        invoke::void_ptr_u32(index_close as *mut sift_abi::PgNode, ix, 1)?;
    }
    invoke::void_ptr(MemoryContextDelete as *mut sift_abi::PgNode, cx)?;
    Ok(())
}
pub(crate) fn rescan(
    lz: *mut sift_abi::PgNode,
    keys: *mut sift_abi::PgNode,
    count: u64,
    range: i64,
) -> Result<(), SiftError> {
    let cx = fd_ptr(lz, FD_SIFTSTARLAZY_CX);
    let hp = fd_ptr(lz, FD_SIFTSTARLAZY_HEAP);
    let ix = fd_ptr(lz, FD_SIFTSTARLAZY_INDEX);
    let snap = fd_ptr(lz, FD_SIFTSTARLAZY_SNAPSHOT);
    let iss = fd_ptr(lz, FD_SIFTSTARLAZY_ISS_PS);
    let lim = fd_ptr(lz, FD_SIFTSTARLAZY_LIMIT_PS);
    let bsl = fd_ptr(lz, FD_SIFTSTARLAZY_BEST_SLOT);
    let fd_sp = if range != 0 {
        FD_SIFTSTARLAZY_RANGE_ISCAN
    } else {
        FD_SIFTSTARLAZY_ISCAN
    };
    let old = pg::switch(cx);
    let mut sc = fd_get(lz, fd_sp) as usize as *mut sift_abi::PgNode;
    if sc.is_null() {
        sc = inlines::sift_index_beginscan(hp, ix, snap.cast(), count as i64)?;
        fd_set(lz, fd_sp, (sc) as usize as u64);
        inlines::sift_index_scan_set_instrument(sc, iss)?;
    }
    invoke::void_ptr_ptr_int_ptr_int(
        index_rescan as *mut sift_abi::PgNode,
        sc,
        keys,
        count,
        core::ptr::null_mut(),
        0,
    )?;
    let _ = pg::switch(old);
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
pub(crate) fn next_slot(
    lz: *mut sift_abi::PgNode,
    range: u64,
    direction: u64,
) -> Result<u64, SiftError> {
    let cx = fd_ptr(lz, FD_SIFTSTARLAZY_CX);
    let isc = fd_ptr(lz, FD_SIFTSTARLAZY_ISCAN);
    let risc = fd_ptr(lz, FD_SIFTSTARLAZY_RANGE_ISCAN);
    let sl = fd_ptr(lz, FD_SIFTSTARLAZY_SLOT);
    let old = pg::switch(cx);
    let ok = invoke::bool_ptr_int_ptr(
        index_getnext_slot as *mut sift_abi::PgNode,
        if range != 0 { risc } else { isc },
        direction,
        sl,
    )?;
    let _ = pg::switch(old);
    Ok(ok)
}
pub(crate) fn scan_key(
    key: *mut sift_abi::PgNode,
    text: *mut sift_abi::PgNode,
    attribute: u64,
    strategy: u64,
    type_id: u64,
    value: u64,
    collation: i64,
) -> Result<(), SiftError> {
    let ty = type_id as u32;
    let d = match ty {
        21 => value as i16 as u16 as u64,
        23 => value as i32 as u32 as u64,
        25 | 1043 | 1042 => {
            let sv = unsafe { &*text.cast::<ApStrView2>() };
            (invoke::ptr_ptr_int(
                cstring_to_text_with_len as *mut sift_abi::PgNode,
                strview_bytes(sv).cast_mut(),
                u64::from(sv.len),
            )?) as usize as u64
        }
        _ => value,
    };
    invoke::void_ptr_i16_u16_u32_u64(
        ScanKeyInit as *mut sift_abi::PgNode,
        key,
        attribute,
        strategy & 0xFFFF,
        strategy >> 16,
        d,
    )?;
    fd_set(key, FD_SCANKEYDATA_SK_COLLATION, collation as u64);
    Ok(())
}
pub(crate) fn write_payload(
    lz: *mut sift_abi::PgNode,
    slot: *mut sift_abi::PgNode,
    row: *mut sift_abi::PgNode,
    attribute: u64,
    index: u64,
) -> Result<(), SiftError> {
    let sa = pg::slot_attr(slot, attribute as i64)?;
    let k = index as usize;
    let c = p2u(fd_addr(lz, FD_SIFTSTARLAZY_RD_PAY)) + (k as u64) * struct_size(SZ_STARCELL);
    let sr = row;
    let pi = p2u(fd_addr(sr, FD_SIFTSTARROW_PAY_I)) + (k as u64) * 8;
    let pp = p2u(fd_addr(sr, FD_SIFTSTARROW_PAY_P)) + (k as u64) * 8;
    let pl = p2u(fd_addr(sr, FD_SIFTSTARROW_PAY_LEN)) + (k as u64) * 4;
    let pn = p2u(fd_addr(sr, FD_SIFTSTARROW_PAY_NULL)) + (k as u64);
    invoke::void_ptr_u64_bool_bool_bool_ptr_ptr_ptr_ptr(
        sift_star_put_cell as *mut sift_abi::PgNode,
        c as usize as *mut sift_abi::PgNode,
        sa.value,
        sa.is_null,
        0,
        0,
        pi as usize as *mut sift_abi::PgNode,
        pp as usize as *mut sift_abi::PgNode,
        pl as usize as *mut sift_abi::PgNode,
        pn as usize as *mut sift_abi::PgNode,
    )?;
    Ok(())
}
pub(crate) fn copy_tid(
    slot: *mut sift_abi::PgNode,
    dest: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let src = fd_addr(slot, FD_TUPLETABLESLOT_TTS_TID);
    unsafe { ptr::copy_nonoverlapping(src.cast::<u8>(), dest.cast::<u8>(), 6) };
    Ok(())
}
pub(crate) fn save_tid(lz: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let sl = fd_ptr(lz, FD_SIFTSTARLAZY_SLOT);
    let bsl = fd_ptr(lz, FD_SIFTSTARLAZY_BEST_SLOT);
    unsafe {
        ptr::copy_nonoverlapping(
            fd_addr(sl, FD_TUPLETABLESLOT_TTS_TID).cast::<u8>(),
            fd_addr(bsl, FD_TUPLETABLESLOT_TTS_TID).cast::<u8>(),
            6,
        )
    };
    Ok(())
}
pub(crate) fn cell_flags(lz: *mut sift_abi::PgNode, index: u64) -> Result<u64, SiftError> {
    let ssz = struct_size(SZ_STARCELL);
    let kc = fd_addr(lz, FD_SIFTSTARLAZY_RD_KEY).wrapping_byte_add((index * ssz) as usize);
    let pc = fd_addr(lz, FD_SIFTSTARLAZY_RD_PAY).wrapping_byte_add((index * ssz) as usize);
    let kcls = fd_get(kc, FD_STARCELL_CLS);
    let knat = fd_get(kc, FD_STARCELL_NATIVE);
    let pcls = fd_get(pc, FD_STARCELL_CLS);
    Ok((kcls & 0xFFFF_FFFF) | (knat << 8) | ((pcls & 0xFFFF_FFFF) << 16))
}
pub(crate) fn allocate(context: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::context_zero(context, struct_size(SZ_SIFTSTARLAZY))?)
}
pub(crate) fn first_row(
    first: *mut sift_abi::PgNode,
    quals: *mut sift_abi::PgNode,
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let ps = fd_ptr(first, FD_SIFTAGGFIRSTROW_PS);
    let hp = fd_ptr(first, FD_SIFTAGGFIRSTROW_HEAP);
    let ql = fd_ptr(first, FD_SIFTAGGFIRSTROW_QUAL);
    let es = fd_ptr(ps, FD_PLANSTATE_STATE);
    let qcx = fd_ptr(es, FD_ESTATE_ES_QUERY_CXT);
    let snap = fd_ptr(es, FD_ESTATE_ES_SNAPSHOT);
    let old = pg::switch(qcx);
    if ql.is_null() {
        let nq = invoke::ptr_ptr_ptr(ExecInitQual as *mut sift_abi::PgNode, quals, ps)?;
        fd_set_ptr(first, FD_SIFTAGGFIRSTROW_QUAL, nq);
    }
    let ec = invoke::ptr_ptr(CreateExprContext as *mut sift_abi::PgNode, es)?;
    let s1 = invoke::ptr_ptr_ptr(
        table_slot_create as *mut sift_abi::PgNode,
        hp,
        core::ptr::null_mut(),
    )?;
    let s2a = pg::single_slot(inspect::relation_desc(hp), 0)?;
    let sc = inlines::sift_table_beginscan(hp, snap.cast(), 0, ptr::null_mut())?;
    let _ = pg::switch(old);
    Ok([ec, s1, s2a, sc])
}
pub(crate) fn bind_pipe(
    pipe: *mut sift_abi::PgNode,
    dimension: *mut sift_abi::PgNode,
    found: *mut sift_abi::PgNode,
    index: u64,
    parts: u64,
    part: u64,
) -> Result<(), SiftError> {
    arr_rw(
        fd_addr(pipe, FD_SIFTAGGPIPE_DIM),
        8,
        index,
        true,
        (dimension) as usize as u64,
    );
    arr_rw(
        fd_addr(pipe, FD_SIFTAGGPIPE_FOUND),
        8,
        index,
        true,
        (found) as usize as u64,
    );
    arr_rw(fd_addr(pipe, FD_SIFTAGGPIPE_NPARTS), 4, index, true, parts);
    arr_rw(fd_addr(pipe, FD_SIFTAGGPIPE_PART), 4, index, true, part);
    Ok(())
}
pub(crate) fn strategy(
    relation: *mut sift_abi::PgNode,
    operator: u64,
    index: u64,
) -> Result<u64, SiftError> {
    let opf = arr_rw(
        field_pointer(relation, FD_RELATIONDATA_RD_OPFAMILY),
        4,
        index,
        false,
        0,
    );
    let oa = pg::operator_strategy(operator, opf)?;
    Ok(oa)
}
