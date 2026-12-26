//! Part 1 throwing leaf op dispatcher (`OP_*` 1..199).
//!
//! Translates symbolic `OP_*` opcodes to the compacted `sift_crt_leaf_op`
//! primitives in `core_rt_pg.c` / `core_rt_pg_sql.c`, implementing multi-step
//! runtime, IO, writer, stream-reader, parbuild, and init orchestration in Rust.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::pg_syms::{
    ACCESS_SHARE_LOCK, FreeErrorData, RELATION_RELATION_ID, index_close, sift_catalog, table_close,
};
use super::{
    OP_BMS_ADD, OP_BUFFILE_CREATE, OP_BUFFILE_SEEK, OP_CACHE_EVICT_ALL, OP_CACHE_EVICT_ONE,
    OP_CACHE_OLDEST, OP_CHECK_DIRECT, OP_COL_F1_TRACK_STEP, OP_COL_NOTE_FAILURE,
    OP_DATUM_CSTR_TEXT, OP_DATUM_HEAP_FORM, OP_DATUM_NUM_U64, OP_DATUM_NUMERIC_IN,
    OP_DATUM_NUMERIC_SUB, OP_DATUM_RESULT_ROW, OP_DATUM_TEXT_ARR_CSV, OP_DEFAULT_BTREE_OC,
    OP_DER_REQUEST, OP_DER_RESTART_SUBXACT, OP_DER_WANTS_RESTART, OP_EXPLAIN_CLOSE_GRP,
    OP_EXPLAIN_INDEX_STATS, OP_EXPLAIN_OPEN_GRP, OP_EXPLAIN_PROP_FLOAT, OP_EXPLAIN_PROP_INT,
    OP_EXPLAIN_PROP_TEXT, OP_EXPLAIN_PROP_UINT, OP_EXTEND_ZEROED_BAS, OP_F2_MAINT_STEP,
    OP_F2_QUAR_INFO, OP_F2_RESCAN_REL, OP_LIM_DEFAULTS_ARR, OP_MAINT_REQ_WORKER, OP_MCXT_ALLOC,
    OP_MCXT_ALLOC_ALIGNED, OP_MCXT_ALLOC_OWNER, OP_MCXT_ALLOC_ZERO, OP_MCXT_CREATE_ALLOCSET,
    OP_MCXT_CREATE_CACHE_IN, OP_MCXT_CREATE_CACHE_ROOT, OP_MCXT_CREATE_GEN, OP_MCXT_CREATE_SLAB,
    OP_MCXT_REPALLOC_HUGE, OP_META_PEEK_BLK0, OP_PALLOC, OP_PALLOC0, OP_PROG_GATE_BUILD,
    OP_PROG_GATE_MAINT, OP_PROG_NOTICE, OP_PROG_PHASE_INPUTS, OP_PROG_PHASE_TOTAL,
    OP_PROG_RES_BOUND, OP_PROG_ROW_VIS_SYS, OP_PROG_TEST_OPEN, OP_PSTRDUP, OP_QUOTE_IDENT,
    OP_REL_NBLOCKS, OP_REPALLOC, OP_RESCAN_BEGIN_SCAN, OP_RESCAN_END_TX, OP_RESCAN_SUBXACT_ONE,
    OP_RESOWNER_ENTER, OP_SR_MULTI_WAVE, OP_SRF_INIT, OP_SRUN_TEST_PHASE, OP_SW_ALLOC_LOCAL,
    OP_TEST_DISK_FULL, OP_TUPLESTORE_PUT, OP_VERIFY_CALL_VISIT, OP_VERIFY_DIR_READ,
    OP_VERIFY_FREELIST, OP_VERIFY_GATE19, OP_VERIFY_HWM, OP_VERIFY_READ_VIEW, OP_VERIFY_SEG_EXT,
    OP_VERIFY_STORE_REM, OP_VERIFY_WBUF_LANES, OP_VERIFY_WBUF_NEXT, OP_WT_BEGIN, SiftCrtLeafArgs,
    leaf_sub, leaf_sub_shift, set_pg_err, sift_crt_leaf_op, sift_crt_leaf_query,
};

use sift_abi::format::SIFT_PAGE_PAYLOAD;
/// Helper invoked inside subxact by `sift_crt_cb(30)` to rescan one relation.
pub(crate) unsafe fn rescan_one_body(relid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut oa = SiftCrtLeafArgs::default();
    oa.i[0] = 1; // try_relation_open
    oa.u[0] = u64::from(relid);
    oa.i[1] = i64::from(ACCESS_SHARE_LOCK);
    // SAFETY: opens relation, peeks format (skipping empty/F1 tables), invokes rescan, closes.
    unsafe {
        st_try!(sift_crt_leaf_op(205, &mut oa, err));
        let rel = oa.ret as usize as *mut c_void;
        if rel.is_null() {
            return SiftStatus::Ok;
        }
        let mut peek = crate::crt::meta_peek::CMetaPeek::default();
        let mut pa = SiftCrtLeafArgs::default();
        pa.p[0] = rel;
        pa.p[1] = (&raw mut peek).cast();
        let st = match dispatch_op_part1(OP_META_PEEK_BLK0, &mut pa, err) {
            SiftStatus::Ok => {
                if peek.major == crate::crt::meta_peek::SIFT_FORMAT2_MAJOR {
                    let mut ra = SiftCrtLeafArgs::default();
                    ra.i[0] = 4; // sift_f2_rescan_rel
                    ra.p[0] = rel;
                    sift_crt_leaf_op(63, &mut ra, err)
                } else {
                    SiftStatus::Ok
                }
            }
            err_st => err_st,
        };
        super::pg_syms::relation_close(rel, ACCESS_SHARE_LOCK);
        st
    }
}

#[inline]
unsafe fn leaf(op: u32, a: &mut SiftCrtLeafArgs, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: invokes C `sift_crt_leaf_op`.
    unsafe { sift_crt_leaf_op(op, a, err) }
}

unsafe fn verify_read_checked_page(
    rel: *mut c_void,
    blk: u32,
    gen_id: u64,
    ptype: i64,
    buf: &mut [u8; SIFT_PAGE_PAYLOAD],
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    let mut ra = SiftCrtLeafArgs::default();
    ra.p[0] = rel;
    ra.p[1] = buf.as_mut_ptr().cast();
    ra.u[0] = u64::from(blk);
    ra.u[1] = gen_id;
    ra.i[0] = ptype;
    // SAFETY: reads and validates page via compacted `case 51`.
    let st = unsafe { leaf(51, &mut ra, err) };
    if st == SiftStatus::Ok {
        Ok(ra.u[2] as usize)
    } else {
        Err(st)
    }
}

pub(crate) unsafe fn scan_pg_class(
    err: *mut SiftErrBuf,
    mut on_row: impl FnMut(&[u8; 144]) -> Result<(), SiftStatus>,
) -> SiftStatus {
    // SAFETY: scans `pg_class` via `table_open`/`table_beginscan_catalog`/`heap_getnext`/`table_endscan`.
    unsafe {
        let pg_class = match super::leaf_open_rel(2, RELATION_RELATION_ID, ACCESS_SHARE_LOCK, err) {
            Ok(r) => r,
            Err(st) => return st,
        };
        let mut ba = SiftCrtLeafArgs::default();
        ba.p[0] = pg_class;
        st_try!(leaf_sub(264, 1, &mut ba, err));
        let scan = ba.ret as usize as *mut c_void;
        let mut row_buf = [0u8; 144];
        loop {
            let mut na = SiftCrtLeafArgs::default();
            na.p[0] = scan;
            na.p[1] = row_buf.as_mut_ptr().cast();
            let st = leaf_sub(264, 2, &mut na, err);
            if st != SiftStatus::Ok {
                let mut ea = SiftCrtLeafArgs::default();
                ea.p[0] = scan;
                let _ = leaf_sub(264, 3, &mut ea, err);
                table_close(pg_class, ACCESS_SHARE_LOCK);
                return st;
            }
            if na.ret == 0 {
                break;
            }
            if let Err(st2) = on_row(&row_buf) {
                let mut ea = SiftCrtLeafArgs::default();
                ea.p[0] = scan;
                let _ = leaf_sub(264, 3, &mut ea, err);
                table_close(pg_class, ACCESS_SHARE_LOCK);
                return st2;
            }
        }
        let mut ea = SiftCrtLeafArgs::default();
        ea.p[0] = scan;
        st_try!(leaf_sub(264, 3, &mut ea, err));
        table_close(pg_class, ACCESS_SHARE_LOCK);
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn open_index_lock(
    indexoid: u32,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut oa = SiftCrtLeafArgs::default();
    oa.u[0] = u64::from(indexoid);
    oa.i[1] = i64::from(lock);
    // SAFETY: calls `index_open` via `case 39, i[0] = 3`.
    let st = unsafe { leaf_sub(39, 3, &mut oa, err) };
    if st == SiftStatus::Ok {
        Ok(oa.ret as usize as *mut c_void)
    } else {
        Err(st)
    }
}

/// Dispatches Part 1 throwing leaf ops (`OP_*` 1..199).
///
/// # Safety
/// Caller must populate `a` according to `op`'s contract and provide valid `err`.
pub(crate) unsafe fn dispatch_op_part1(
    op: u32,
    a: &mut SiftCrtLeafArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: each arm enforces the exact C-ABI and `SIFT_HOST_TRY` boundary contract.
    unsafe {
        match op {
            // ---- Alloc & MemoryContext ----
            OP_PALLOC => {
                a.p[0] = ptr::null_mut();
                a.i[0] = 0;
                leaf(4, a, err)
            }
            OP_PALLOC0 => {
                a.p[0] = ptr::null_mut();
                a.i[0] = 1;
                leaf(4, a, err)
            }
            OP_REPALLOC => leaf_sub(4, 4, a, err),
            OP_MCXT_ALLOC => leaf_sub(4, 0, a, err),
            OP_MCXT_ALLOC_ZERO => leaf_sub(4, 1, a, err),
            OP_MCXT_REPALLOC_HUGE => leaf_sub(4, 2, a, err),
            OP_MCXT_ALLOC_ALIGNED => leaf_sub(4, 3, a, err),
            OP_MCXT_ALLOC_OWNER => leaf_sub(4, 6, a, err),
            OP_PSTRDUP => leaf_sub(4, 5, a, err),
            OP_MCXT_CREATE_ALLOCSET => leaf_sub(10, 0, a, err),
            OP_MCXT_CREATE_GEN => leaf_sub(10, 1, a, err),
            OP_MCXT_CREATE_CACHE_ROOT => leaf_sub(10, 2, a, err),
            OP_MCXT_CREATE_CACHE_IN => leaf_sub(10, 3, a, err),
            OP_MCXT_CREATE_SLAB => leaf(14, a, err),

            // ---- BMS / Cache / ResOwner / BufFile / SRF / Datum / Explain / Progress ----
            OP_BMS_ADD => leaf_sub(15, 0, a, err),
            OP_CACHE_OLDEST => leaf_sub(15, 1, a, err),
            OP_CACHE_EVICT_ONE => leaf_sub(15, 2, a, err),
            OP_CACHE_EVICT_ALL => leaf_sub(15, 3, a, err),
            OP_RESOWNER_ENTER => leaf(19, a, err),
            OP_BUFFILE_CREATE => leaf(20, a, err),
            OP_BUFFILE_SEEK => leaf_sub_shift(21, 0, a, err),
            OP_QUOTE_IDENT => leaf_sub(21, 1, a, err),
            OP_SRF_INIT => leaf_sub(21, 2, a, err),
            OP_TUPLESTORE_PUT => leaf_sub(21, 3, a, err),
            OP_PROG_TEST_OPEN => leaf_sub(21, 4, a, err),
            OP_RESCAN_END_TX => leaf_sub(21, 5, a, err),
            OP_SW_ALLOC_LOCAL => leaf_sub(21, 6, a, err),
            OP_DEFAULT_BTREE_OC => leaf_sub(21, 8, a, err),
            OP_EXTEND_ZEROED_BAS => leaf_sub(21, 9, a, err),
            OP_CHECK_DIRECT => leaf_sub(21, 10, a, err),
            OP_DATUM_CSTR_TEXT => leaf_sub(25, 0, a, err),
            OP_DATUM_NUM_U64 => leaf_sub(25, 1, a, err),
            OP_DATUM_TEXT_ARR_CSV => leaf_sub(25, 2, a, err),
            OP_DATUM_NUMERIC_SUB => leaf_sub(25, 3, a, err),
            OP_DATUM_NUMERIC_IN => leaf_sub(25, 4, a, err),
            OP_DATUM_RESULT_ROW => leaf_sub(25, 5, a, err),
            OP_DATUM_HEAP_FORM => leaf_sub(235, 1, a, err),
            OP_LIM_DEFAULTS_ARR => leaf_sub(240, 0, a, err),
            OP_PROG_PHASE_INPUTS => {
                let mut ia = SiftCrtLeafArgs::default();
                ia.i[0] = 1;
                ia.p[0] = a.p[0];
                st_try!(leaf(240, &mut ia, err));
                if !a.p[1].is_null() {
                    ptr::copy_nonoverlapping(a.p[0].cast::<u8>(), a.p[1].cast::<u8>(), 656);
                }
                SiftStatus::Ok
            }
            OP_PROG_RES_BOUND => {
                let res_id = a.i[0];
                a.i[0] = 2;
                a.i[1] = res_id;
                leaf(240, a, err)
            }
            OP_EXPLAIN_OPEN_GRP => leaf_sub(33, 0, a, err),
            OP_EXPLAIN_CLOSE_GRP => leaf_sub(33, 1, a, err),
            OP_EXPLAIN_PROP_TEXT => leaf_sub(33, 2, a, err),
            OP_EXPLAIN_PROP_INT => leaf_sub_shift(33, 3, a, err),
            OP_EXPLAIN_PROP_UINT => leaf_sub(33, 4, a, err),
            OP_EXPLAIN_PROP_FLOAT => leaf_sub_shift(33, 5, a, err),
            OP_EXPLAIN_INDEX_STATS => {
                let st_ptr = a.p[0];
                let idx = match open_index_lock(a.u[0] as u32, ACCESS_SHARE_LOCK, err) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                let am =
                    super::leaf_queries::dispatch_q_part2(super::Q_SQL_REL_AM, idx, ptr::null(), 0)
                        as u32;
                let cat = &*sift_catalog();
                let mut sa = SiftCrtLeafArgs::default();
                sa.p[0] = idx;
                sa.p[1] = st_ptr;
                let st = if am == cat.am {
                    sa.i[0] = 0;
                    leaf(39, &mut sa, err)
                } else if am == cat.col_am {
                    sa.i[0] = if super::io_meta::sift_meta_is_f2(idx) {
                        1
                    } else {
                        2
                    };
                    leaf(39, &mut sa, err)
                } else {
                    a.ret = 0;
                    index_close(idx, ACCESS_SHARE_LOCK);
                    return SiftStatus::Ok;
                };
                index_close(idx, ACCESS_SHARE_LOCK);
                if st == SiftStatus::Ok {
                    a.ret = 1;
                }
                st
            }
            OP_PROG_PHASE_TOTAL => leaf(40, a, err),
            OP_PROG_GATE_MAINT => {
                a.i[1] = a.u[0] as i64;
                a.i[0] = 0;
                leaf(42, a, err)
            }
            OP_PROG_GATE_BUILD => leaf_sub_shift(42, 0, a, err),
            OP_VERIFY_GATE19 => leaf_sub(42, 1, a, err),
            OP_SRUN_TEST_PHASE => leaf_sub_shift(42, 2, a, err),
            OP_TEST_DISK_FULL => leaf_sub(42, 3, a, err),
            OP_PROG_NOTICE => leaf(44, a, err),
            OP_PROG_ROW_VIS_SYS => leaf(45, a, err),

            // ---- Verify / MetaPeek / Rescan ----
            OP_VERIFY_HWM => {
                a.p[1] = ptr::null_mut();
                leaf(50, a, err)
            }
            OP_VERIFY_FREELIST => leaf(50, a, err),
            OP_VERIFY_SEG_EXT | OP_VERIFY_WBUF_LANES => {
                let seg = &*a.p[1].cast::<crate::crt::verify::CSegEntry>();
                let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
                let ptype = if op == OP_VERIFY_SEG_EXT { 3 } else { 6 };
                let used = match verify_read_checked_page(
                    a.p[0],
                    seg.header_blk,
                    seg.gen_id,
                    ptype,
                    &mut page_buf,
                    err,
                ) {
                    Ok(u) => u,
                    Err(st) => return st,
                };
                if op == OP_VERIFY_WBUF_LANES {
                    if used < 104 {
                        return set_pg_err(
                            err,
                            super::pg_sqlstate(b"XX002"),
                            &std::format!(
                                "Write buffer header block {} is truncated.",
                                seg.header_blk
                            ),
                            None,
                            None,
                        );
                    }
                    let heads = core::slice::from_raw_parts_mut(a.p[2].cast::<u32>(), 8);
                    for (l, h) in heads.iter_mut().enumerate() {
                        *h = *page_buf.as_ptr().add(8 + l * 12).cast::<u32>();
                    }
                    return SiftStatus::Ok;
                }
                let n = *page_buf.as_ptr().add(128).cast::<u32>();
                let lf = *page_buf.as_ptr().add(44).cast::<u32>();
                let ln = *page_buf.as_ptr().add(48).cast::<u32>();
                let need = 132 + (n as usize) * 8;
                if n > 1000 || used < need {
                    return set_pg_err(
                        err,
                        super::pg_sqlstate(b"XX002"),
                        &std::format!(
                            "Segment header block {} lists {} extents in {} bytes.",
                            seg.header_blk,
                            n,
                            used
                        ),
                        None,
                        None,
                    );
                }
                let ext = match super::palloc_copy_bytes(
                    page_buf.as_ptr().add(132),
                    (n.max(1) as usize) * 8,
                    err,
                ) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                a.p[2] = ext;
                a.u[0] = u64::from(n);
                a.u[1] = u64::from(lf);
                a.u[2] = u64::from(ln);
                SiftStatus::Ok
            }
            OP_VERIFY_WBUF_NEXT => {
                let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
                let mut ra = SiftCrtLeafArgs::default();
                ra.p[0] = a.p[0];
                ra.p[1] = page_buf.as_mut_ptr().cast();
                ra.u[0] = a.u[0];
                ra.u[1] = a.u[1];
                ra.i[0] = 7; // SIFT_PT_WBUFDATA
                st_try!(leaf(51, &mut ra, err));
                a.ret = u64::from(*page_buf.as_ptr().cast::<u32>());
                SiftStatus::Ok
            }
            OP_VERIFY_STORE_REM => leaf_sub(55, 0, a, err),
            OP_REL_NBLOCKS => leaf_sub(55, 1, a, err),
            OP_VERIFY_CALL_VISIT => leaf_sub(55, 2, a, err),
            OP_VERIFY_READ_VIEW => leaf_sub(56, 1, a, err),
            OP_VERIFY_DIR_READ => leaf_sub(56, 0, a, err),
            OP_META_PEEK_BLK0 => {
                let rel = a.p[0];
                let out_peek = a.p[1].cast::<crate::crt::meta_peek::CMetaPeek>();
                let mut nblks_a = SiftCrtLeafArgs::default();
                nblks_a.p[0] = rel;
                nblks_a.i[0] = 1;
                st_try!(leaf(55, &mut nblks_a, err));
                if nblks_a.ret == 0 {
                    *out_peek = crate::crt::meta_peek::CMetaPeek {
                        status: crate::crt::meta_peek::SIFT_FMT_EMPTY,
                        ..Default::default()
                    };
                    return SiftStatus::Ok;
                }
                let held =
                    sift_pg_f2_storage::manifest::legacy_fsm::mf_rt_read::sift_struct_read_meta(
                        rel,
                    );
                let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
                let mut ra = SiftCrtLeafArgs::default();
                ra.p[0] = rel;
                ra.p[1] = page_buf.as_mut_ptr().cast();
                ra.u[0] = 0;
                ra.i[0] = i64::from(held);
                ra.i[1] = 1; // block0 peek mode
                st_try!(leaf(51, &mut ra, err));
                let peek = super::io_meta::sift_crt_meta_peek_page(
                    ra.u[0] != 0,
                    ra.u[1] != 0,
                    ra.u[2] as u16,
                    ra.u[3] as u32,
                    page_buf.as_ptr(),
                );
                *out_peek = peek;
                if held == 0 {
                    let mut o = [0u32; 5];
                    sift_crt_leaf_query(54, rel, o.as_mut_ptr().cast(), 0);
                    let loc = sift_abi::ffi::CRelFileLocator {
                        spc_oid: o[1],
                        db_oid: o[2],
                        rel_number: o[3],
                    };
                    let plan_peek: sift_pg_f2_storage::storage::meta::plan::CMetaPeek =
                        ptr::read((&raw const peek).cast());
                    sift_pg_f2_storage::storage::meta::plan::sift_col_meta_plan_cache_put_peek(
                        (&raw const loc).cast(),
                        plan_peek,
                    );
                }
                SiftStatus::Ok
            }
            OP_COL_NOTE_FAILURE => leaf_sub(63, 0, a, err),
            OP_COL_F1_TRACK_STEP => leaf_sub(63, 1, a, err),
            OP_F2_MAINT_STEP => leaf_sub(63, 2, a, err),
            OP_F2_QUAR_INFO => leaf_sub(63, 3, a, err),
            OP_F2_RESCAN_REL => leaf_sub(63, 4, a, err),
            OP_DER_REQUEST => leaf_sub(63, 5, a, err),
            OP_MAINT_REQ_WORKER => leaf_sub(63, 6, a, err),
            OP_DER_WANTS_RESTART => {
                a.ret = u64::from(super::pg_syms::sift_derived_wants_restart(a.p[0]));
                SiftStatus::Ok
            }
            OP_RESCAN_BEGIN_SCAN => {
                let mut sa = SiftCrtLeafArgs::default();
                st_try!(leaf_sub(264, 0, &mut sa, err));
                let cat = &*sift_catalog();
                let mut oids = std::vec::Vec::<u32>::new();
                st_try!(scan_pg_class(err, |row_buf| {
                    let oid = *row_buf.as_ptr().cast::<u32>();
                    let relam = *row_buf.as_ptr().add(84).cast::<u32>();
                    let rk = *row_buf
                        .as_ptr()
                        .add(crate::table::pg_leaf::dispatch::pg_off::get(
                            crate::table::pg_leaf::dispatch::pg_off::CLASS_RELKIND,
                        ));
                    if (rk == b'i' && (relam == cat.col_am || relam == cat.am))
                        || ((rk == b'r' || rk == b'm') && relam == cat.tbl_am)
                    {
                        oids.push(oid);
                    }
                    Ok(())
                }));
                let n = oids.len();
                a.p[0] = match super::palloc_copy_bytes(oids.as_ptr().cast(), n * 4, err) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                a.u[0] = n as u64;
                SiftStatus::Ok
            }
            OP_RESCAN_SUBXACT_ONE => {
                let mut sa = SiftCrtLeafArgs::default();
                sa.p[0] = a.u[0] as usize as *mut c_void;
                sa.u[0] = 30;
                st_try!(leaf(72, &mut sa, err));
                if !sa.p[3].is_null() {
                    FreeErrorData(sa.p[3]);
                }
                SiftStatus::Ok
            }
            OP_DER_RESTART_SUBXACT => {
                let mut sa = SiftCrtLeafArgs::default();
                sa.p[0] = a.p[0];
                sa.u[0] = 31;
                st_try!(leaf(72, &mut sa, err));
                if !sa.p[3].is_null() {
                    FreeErrorData(sa.p[3]);
                    a.ret = 0;
                } else {
                    a.ret = sa.u[1];
                }
                SiftStatus::Ok
            }

            OP_WT_BEGIN..=OP_SR_MULTI_WAVE => super::leaf_op_io::dispatch_op_io(op, a, err),
            _ => super::leaf_op_rt::dispatch_op_rt(op, a, err),
        }
    }
}
