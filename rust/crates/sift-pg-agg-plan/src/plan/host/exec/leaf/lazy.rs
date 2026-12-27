use super::*;
use crate::plan::host::client::field_pointer;
use crate::plan::host::inlines::read_fields;
use crate::plan::host::{inspect, invoke, pg};
pub(crate) fn sort_support(
    lz: *mut c_void,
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
        let cx = fd_get(lz, FD_SIFTSTARLAZY_CX);
        fd_set_batch(
            ssup,
            [
                (FD_SORTSUPPORTDATA_SSUP_CXT, cx),
                (FD_SORTSUPPORTDATA_SSUP_COLLATION, collation),
                (
                    FD_SORTSUPPORTDATA_SSUP_NULLS_FIRST,
                    u64::from(nulls_first != 0),
                ),
            ],
        );
        invoke::call!(
            PrepareSortSupportFromOrderingOp,
            void_u32_ptr,
            operator,
            p2u(ssup)
        )?;
        Ok(())
    }
}
pub(crate) fn initialize(
    lz: *mut c_void,
    state: *mut c_void,
    detach: u64,
) -> Result<*mut c_void, SiftError> {
    read_fields!(
        lz,
        hp = FD_SIFTSTARLAZY_HEAP,
        ntb = FD_SIFTSTARLAZY_SPEC_NTB,
        ql = FD_SIFTSTARLAZY_QUAL
    );
    let sl = invoke::call!(table_slot_create, ptr_ptr_ptr, hp, 0)?;
    let bsl = if (ntb as i64) > 0 {
        invoke::call!(table_slot_create, ptr_ptr_ptr, hp, 0)?
    } else {
        0
    };
    fd_set_batch(
        lz,
        [
            (FD_SIFTSTARLAZY_SLOT, sl),
            (FD_SIFTSTARLAZY_BEST_SLOT, bsl),
            (FD_SIFTSTARLAZY_MEMO_CAP, 64),
            (FD_SIFTSTARLAZY_MEMO_ARENA_CAP, 1024),
        ],
    );
    if ql != 0 {
        let ec = invoke::call!(CreateStandaloneExprContext, ptr)?;
        let es = fd_get(state, FD_PLANSTATE_STATE);
        let pli = fd_get(u2p(es), FD_ESTATE_ES_PARAM_LIST_INFO);
        fd_set(u2p(ec), FD_EXPRCONTEXT_ECXT_SCANTUPLE, sl);
        fd_set(u2p(ec), FD_EXPRCONTEXT_ECXT_PARAM_LIST_INFO, pli);
        fd_set(lz, FD_SIFTSTARLAZY_ECONTEXT, ec);
    }
    let memo = pg::alloc_zero(64 * struct_size(SZ_LAZYMEMOENTRY))?;
    let arena = pg::alloc(1024)?;
    fd_set(lz, FD_SIFTSTARLAZY_MEMO, p2u(memo));
    fd_set(lz, FD_SIFTSTARLAZY_MEMO_ARENA, p2u(arena));
    if detach != 0 {
        invoke::call!(sift_agg_exec_detach_bypassed, void_ptr, p2u(state))?;
    }
    Ok(fd_addr(lz, FD_SIFTSTARLAZY_RD_SHAPE))
}
pub(crate) fn close(lz: *mut c_void) -> Result<(), SiftError> {
    read_fields!(
        lz,
        isc = FD_SIFTSTARLAZY_ISCAN,
        risc = FD_SIFTSTARLAZY_RANGE_ISCAN,
        sl = FD_SIFTSTARLAZY_SLOT,
        bsl = FD_SIFTSTARLAZY_BEST_SLOT,
        ec = FD_SIFTSTARLAZY_ECONTEXT,
        ci = FD_SIFTSTARLAZY_CLOSE_INDEX,
        ix = FD_SIFTSTARLAZY_INDEX,
        cx = FD_SIFTSTARLAZY_CX
    );
    if isc != 0 {
        invoke::call!(index_endscan, void_ptr, isc)?;
    }
    if risc != 0 {
        invoke::call!(index_endscan, void_ptr, risc)?;
    }
    if sl != 0 {
        invoke::call!(ExecDropSingleTupleTableSlot, void_ptr, sl)?;
    }
    if bsl != 0 {
        invoke::call!(ExecDropSingleTupleTableSlot, void_ptr, bsl)?;
    }
    if ec != 0 {
        invoke::call!(FreeExprContext, void_ptr_bool, ec, 1)?;
    }
    if ci != 0 && ix != 0 {
        invoke::call!(index_close, void_ptr_u32, ix, 1)?;
    }
    invoke::call!(MemoryContextDelete, void_ptr, cx)?;
    Ok(())
}
pub(crate) fn rescan(
    lz: *mut c_void,
    keys: *mut c_void,
    count: u64,
    range: i64,
) -> Result<(), SiftError> {
    read_fields!(
        lz,
        cx = FD_SIFTSTARLAZY_CX,
        hp = FD_SIFTSTARLAZY_HEAP,
        ix = FD_SIFTSTARLAZY_INDEX,
        snap = FD_SIFTSTARLAZY_SNAPSHOT,
        iss = FD_SIFTSTARLAZY_ISS_PS,
        lim = FD_SIFTSTARLAZY_LIMIT_PS,
        bsl = FD_SIFTSTARLAZY_BEST_SLOT
    );
    let fd_sp = if range != 0 {
        FD_SIFTSTARLAZY_RANGE_ISCAN
    } else {
        FD_SIFTSTARLAZY_ISCAN
    };
    let old = pg::switch(u2p(cx));
    let mut sc = fd_get(lz, fd_sp);
    if sc == 0 {
        sc = p2u(crate::plan::host::inlines::sift_index_beginscan(
            u2p(hp),
            u2p(ix),
            u2p(snap).cast(),
            count as i64,
        )?);
        fd_set(lz, fd_sp, sc);
        crate::plan::host::inlines::sift_index_scan_set_instrument(u2p(sc), u2p(iss))?;
    }
    invoke::call!(
        index_rescan,
        void_ptr_ptr_int_ptr_int,
        sc,
        p2u(keys),
        count,
        0,
        0
    )?;
    let _ = pg::switch(old);
    for ps in [iss, lim] {
        if ps != 0 {
            let ins = fd_get(u2p(ps), FD_PLANSTATE_INSTRUMENT);
            if ins != 0 {
                let nl = f64::from_bits(fd_get(u2p(ins), FD_INSTRUMENTATION_NLOOPS)) + 1.0;
                fd_set(u2p(ins), FD_INSTRUMENTATION_NLOOPS, nl.to_bits());
            }
        }
    }
    if bsl != 0 {
        pg::clear_tuple(u2p(bsl))?;
    }
    Ok(())
}
pub(crate) fn next_slot(lz: *mut c_void, range: u64, direction: u64) -> Result<u64, SiftError> {
    read_fields!(
        lz,
        cx = FD_SIFTSTARLAZY_CX,
        isc = FD_SIFTSTARLAZY_ISCAN,
        risc = FD_SIFTSTARLAZY_RANGE_ISCAN,
        sl = FD_SIFTSTARLAZY_SLOT
    );
    let old = pg::switch(u2p(cx));
    let ok = invoke::call!(
        index_getnext_slot,
        bool_ptr_int_ptr,
        if range != 0 { risc } else { isc },
        direction,
        sl
    )?;
    let _ = pg::switch(old);
    Ok(ok)
}
pub(crate) fn scan_key(
    key: *mut c_void,
    text: *mut c_void,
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
            invoke::call!(
                cstring_to_text_with_len,
                ptr_ptr_int,
                p2u(strview_bytes(sv)),
                u64::from(sv.len)
            )?
        }
        _ => value,
    };
    invoke::call!(
        ScanKeyInit,
        void_ptr_i16_u16_u32_u64,
        p2u(key),
        attribute,
        strategy & 0xFFFF,
        strategy >> 16,
        d
    )?;
    fd_set(key, FD_SCANKEYDATA_SK_COLLATION, collation as u64);
    Ok(())
}
pub(crate) fn write_payload(
    lz: *mut c_void,
    slot: *mut c_void,
    row: *mut c_void,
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
    invoke::call!(
        sift_star_put_cell,
        void_ptr_u64_bool_bool_bool_ptr_ptr_ptr_ptr,
        c,
        sa.value,
        sa.is_null,
        0,
        0,
        pi,
        pp,
        pl,
        pn
    )?;
    Ok(())
}
pub(crate) fn copy_tid(slot: *mut c_void, dest: *mut c_void) -> Result<(), SiftError> {
    let src = fd_addr(slot, FD_TUPLETABLESLOT_TTS_TID);
    unsafe { ptr::copy_nonoverlapping(src.cast::<u8>(), dest.cast::<u8>(), 6) };
    Ok(())
}
pub(crate) fn save_tid(lz: *mut c_void) -> Result<(), SiftError> {
    let [sl, bsl] = fd_batch(lz, [FD_SIFTSTARLAZY_SLOT, FD_SIFTSTARLAZY_BEST_SLOT]);
    unsafe {
        ptr::copy_nonoverlapping(
            fd_addr(u2p(sl), FD_TUPLETABLESLOT_TTS_TID).cast::<u8>(),
            fd_addr(u2p(bsl), FD_TUPLETABLESLOT_TTS_TID).cast::<u8>(),
            6,
        )
    };
    Ok(())
}
pub(crate) fn cell_flags(lz: *mut c_void, index: u64) -> Result<u64, SiftError> {
    let ssz = struct_size(SZ_STARCELL);
    let kc = fd_addr(lz, FD_SIFTSTARLAZY_RD_KEY).wrapping_byte_add((index * ssz) as usize);
    let pc = fd_addr(lz, FD_SIFTSTARLAZY_RD_PAY).wrapping_byte_add((index * ssz) as usize);
    let [kcls, knat] = fd_batch(kc, [FD_STARCELL_CLS, FD_STARCELL_NATIVE]);
    let pcls = fd_get(pc, FD_STARCELL_CLS);
    Ok((kcls & 0xFFFF_FFFF) | (knat << 8) | ((pcls & 0xFFFF_FFFF) << 16))
}
pub(crate) fn allocate(context: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(pg::context_zero(context, struct_size(SZ_SIFTSTARLAZY))?)
}
pub(crate) fn first_row(
    first: *mut c_void,
    quals: *mut c_void,
) -> Result<[*mut c_void; 4], SiftError> {
    read_fields!(
        first,
        ps = FD_SIFTAGGFIRSTROW_PS,
        hp = FD_SIFTAGGFIRSTROW_HEAP,
        ql = FD_SIFTAGGFIRSTROW_QUAL
    );
    let es = fd_get(u2p(ps), FD_PLANSTATE_STATE);
    let [qcx, snap] = fd_batch(u2p(es), [FD_ESTATE_ES_QUERY_CXT, FD_ESTATE_ES_SNAPSHOT]);
    let old = pg::switch(u2p(qcx));
    if ql == 0 {
        let nq = invoke::call!(ExecInitQual, ptr_ptr_ptr, p2u(quals), ps)?;
        fd_set(first, FD_SIFTAGGFIRSTROW_QUAL, nq);
    }
    let ec = u2p(invoke::call!(CreateExprContext, ptr_ptr, es)?);
    let s1 = u2p(invoke::call!(table_slot_create, ptr_ptr_ptr, hp, 0)?);
    let s2a = pg::single_slot(inspect::relation_desc(u2p(hp)), 0)?;
    let sc = crate::plan::host::inlines::sift_table_beginscan(
        u2p(hp),
        u2p(snap).cast(),
        0,
        ptr::null_mut(),
    )?;
    let _ = pg::switch(old);
    Ok([ec, s1, s2a, sc])
}
pub(crate) fn bind_pipe(
    pipe: *mut c_void,
    dimension: *mut c_void,
    found: *mut c_void,
    index: u64,
    parts: u64,
    part: u64,
) -> Result<(), SiftError> {
    arr_rw(
        fd_addr(pipe, FD_SIFTAGGPIPE_DIM),
        8,
        index,
        true,
        p2u(dimension),
    );
    arr_rw(
        fd_addr(pipe, FD_SIFTAGGPIPE_FOUND),
        8,
        index,
        true,
        p2u(found),
    );
    arr_rw(fd_addr(pipe, FD_SIFTAGGPIPE_NPARTS), 4, index, true, parts);
    arr_rw(fd_addr(pipe, FD_SIFTAGGPIPE_PART), 4, index, true, part);
    Ok(())
}
pub(crate) fn strategy(relation: *mut c_void, operator: u64, index: u64) -> Result<u64, SiftError> {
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
