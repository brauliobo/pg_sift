use crate::common::{tbl_pg_val, tbl_pg_void};
use crate::f2::api_dml_scan::item_ptr_bound_pack;
use crate::f2::leaf::xid_status_flags;
use crate::row::leaf::row_op_impl;
use crate::row::pack::{SiftRowPackBlockEntryC, SiftRowPackBlockEntryV2C, SiftRowPackColC, SiftRowPackHdrC};
use crate::row::pack_read::{sift_rs_row_pack_decode_block, sift_rs_row_pack_row, sift_rs_row_pack_validate_head};
use crate::row::state::{
    PG_TM_BEING_MODIFIED, PG_TM_DELETED, PG_TM_INVISIBLE, PG_TM_SELF_MODIFIED, PG_TM_UPDATED, SiftRowStateC,
    SiftRsRowStateJudgeArgs, SiftRsRowSysattrFinalizeArgs, sift_rs_row_state_judge, sift_rs_row_succ_followable,
    sift_rs_row_sysattr_finalize, sift_rs_row_version_apply,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::c::limit_of;
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice};
use sift_table_f2::row::{SIFT_ROW_PACK_ROWS, SIFT_ROW_PACK_VER};
#[derive(Copy, Clone, Debug)]
pub struct CRowOp {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub u64_0: u64,
    pub u64_1: u64,
    pub u32_0: u32,
    pub u32_1: u32,
    pub i0: c_int,
    pub i1: c_int,
    pub b0: bool,
    pub b1: bool,
    pub b2: bool,
    pub b3: bool,
}
impl Default for CRowOp {
    fn default() -> Self {
        Self {
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            p3: ptr::null_mut(),
            u64_0: 0,
            u64_1: 0,
            u32_0: 0,
            u32_1: 0,
            i0: 0,
            i1: 0,
            b0: false,
            b1: false,
            b2: false,
            b3: false,
        }
    }
}
use self::row_op_impl as row_op;
/* ---- SEC_ROW_PACK direct exports & orchestration ---- */
fn read_sec_bytes(
    rel: &sift_abi::HostRel,
    part: &sift_abi::handles::SiftPart,
    se: &crate::types::CSecDirEntry,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    let mut io = CRowOp {
        p0: rel.as_ptr().cast(),
        p1: ptr::from_ref(part).cast_mut().cast(),
        p2: ptr::from_ref(se).cast_mut().cast(),
        p3: dst.as_mut_ptr().cast(),
        u64_0: off,
        u64_1: dst.len() as u64,
        ..Default::default()
    };
    row_op(2, &mut io)
}
pub fn row_pack_read_block_rs<'cx>(
    cx: McxtRef<'cx>,
    rel: &sift_abi::HostRel,
    part: &sift_abi::handles::SiftPart,
    blk: u32,
) -> Result<PgSlice<'cx, u8>, SiftError> {
    unsafe {
        let mut sec_io = CRowOp { p0: ptr::from_ref(part).cast_mut().cast(), ..Default::default() };
        row_op(1, &mut sec_io)?;

        let sec_len = sec_io.u64_0;
        let ncols = sec_io.i0;
        let hdr_sz = size_of::<SiftRowPackHdrC>();
        if sec_len < hdr_sz as u64 {
            return Err(SiftError::corrupt_data("sift: a row pack is shorter than its header"));
        }
        let se = &*sec_io.p1.cast::<crate::types::CSecDirEntry>();
        let mut hdr = crate::row::pack::SiftRowPackHdrC::default();
        let hdr_bytes = sift_pg_base::guard::opt_slice_mut((&raw mut hdr).cast::<u8>(), hdr_sz);
        read_sec_bytes(rel, part, se, 0, hdr_bytes)?;
        let v2 = hdr.version == SIFT_ROW_PACK_VER;
        let meta_len = hdr_sz + (ncols.max(0) as usize) * size_of::<SiftRowPackColC>();
        let head_len = meta_len + if v2 { size_of::<u32>() } else { 0 };
        if sec_len < head_len as u64 {
            sift_rs_row_pack_validate_head(
                sift_pg_base::guard::opt_slice((&raw const hdr).cast(), hdr_sz),
                ncols,
                sec_len,
                blk,
            )?;
        }
        let mut head = vec![0u8; head_len];
        read_sec_bytes(rel, part, se, 0, &mut head)?;
        sift_rs_row_pack_validate_head(&head, ncols, sec_len, blk)?;
        let mut ev2 = crate::row::pack::SiftRowPackBlockEntryV2C::default();
        if v2 {
            let esz = size_of::<SiftRowPackBlockEntryV2C>();
            let eb_slice = sift_pg_base::guard::opt_slice_mut((&raw mut ev2).cast::<u8>(), esz);
            read_sec_bytes(rel, part, se, u64::from(hdr.dir_off) + u64::from(blk) * (esz as u64), eb_slice)?;
        } else {
            let esz = size_of::<SiftRowPackBlockEntryC>();
            let eb_slice = sift_pg_base::guard::opt_slice_mut((&raw mut ev2.base).cast::<u8>(), esz);
            read_sec_bytes(rel, part, se, u64::from(hdr.dir_off) + u64::from(blk) * (esz as u64), eb_slice)?;
        }
        let comp_len = ev2.base.comp_len;
        let payload_off = hdr.data_off.saturating_add(u64::from(ev2.base.off_qwords) * 8);
        let mut payload = Vec::new();
        if comp_len > 0 && payload_off.saturating_add(u64::from(comp_len)) <= sec_len {
            payload.resize(comp_len as usize, 0);
            read_sec_bytes(rel, part, se, payload_off, &mut payload)?;
        }
        sift_rs_row_pack_decode_block(cx, &head[hdr_sz..meta_len], &ev2, v2, (hdr.data_off, sec_len), &payload)
    }
}
pub fn row_pack_check_rs(
    rel: &sift_abi::HostRel,
    part: &sift_abi::handles::SiftPart,
    nrows: u64,
) -> Result<(), SiftError> {
    unsafe {
        let mut sec_io = CRowOp { p0: ptr::from_ref(part).cast_mut().cast(), ..Default::default() };
        row_op(1, &mut sec_io)?;
        let sec_len = sec_io.u64_0;
        let hdr_sz = size_of::<SiftRowPackHdrC>();
        if sec_len < hdr_sz as u64 {
            return Err(SiftError::corrupt_data("sift: a row pack is shorter than its header"));
        }
        let se = &*sec_io.p1.cast::<crate::types::CSecDirEntry>();
        let mut hdr = crate::row::pack::SiftRowPackHdrC::default();
        let hdr_bytes = sift_pg_base::guard::opt_slice_mut((&raw mut hdr).cast::<u8>(), hdr_sz);
        read_sec_bytes(rel, part, se, 0, hdr_bytes)?;
        let expect_blks = nrows.div_ceil(SIFT_ROW_PACK_ROWS as u64);
        if u64::from(hdr.nrows) != nrows || u64::from(hdr.nblocks) != expect_blks {
            return Err(SiftError::corrupt_data(format!(
                "sift: a row pack of {} rows in {} blocks is not the {nrows} rows of its part",
                hdr.nrows, hdr.nblocks
            )));
        }
        let mut seen = 0u64;
        for blk in 0..hdr.nblocks {
            let cx = McxtRef::from_raw(ptr::null_mut());
            let b = row_pack_read_block_rs(cx, rel, part, blk)?;
            sift_pg_base::pg::check_interrupts()?;
            let block = crate::row::pack_read::RowPackBlock::read(&b)?;
            let bnrows = block.nrows;
            for r in 0..bnrows {
                sift_rs_row_pack_row(cx, block, r)?;
            }
            seen += u64::from(bnrows);
        }
        if seen != nrows {
            return Err(SiftError::corrupt_data(format!(
                "sift: the blocks of a row pack hold {seen} rows, its part {nrows}"
            )));
        }
        Ok(())
    }
}
/* ---- F2 Row State direct exports & orchestration ---- */
pub(crate) use crate::row::leaf::row_state_at_inner;
pub unsafe fn sift_row_state_at(rel: &sift_abi::HostRel, tid: u64, loc: &crate::types::CSiftF2Loc) -> SiftRowStateC {
    unsafe { tbl_pg_val(rel.as_ptr(), || row_state_at_inner(rel, tid, Some(loc))) }
}
pub unsafe fn read_row_state_inner(rel: &sift_abi::HostRel, tid: u64) -> Result<SiftRowStateC, SiftError> {
    unsafe { row_state_at_inner(rel, tid, None) }
}
pub unsafe fn sift_row_sysattr_read(rel: &sift_abi::HostRel, tid: u64, snap: &sift_abi::HostSnap) -> SiftRowStateC {
    unsafe {
        tbl_pg_val(rel.as_ptr(), || {
            let mut rs = crate::row::state::SiftRowStateC::default();
            let mut io = CRowOp {
                p0: rel.as_ptr().cast(),
                p1: snap.as_ptr().cast(),
                p2: (&raw mut rs).cast(),
                u64_0: tid,
                ..Default::default()
            };
            row_op(5, &mut io)?;
            sift_rs_row_sysattr_finalize(SiftRsRowSysattrFinalizeArgs {
                s: &mut rs,
                held_locker: io.u32_0,
                seen_found: io.b0,
                seen_xid: io.u32_1,
                seen_cid: io.i0 as u32,
                newest_found: io.b1,
                newest_xid: (io.u64_0 & 0xFFFF_FFFF) as u32,
                newest_cid: (io.u64_0 >> 32) as u32,
            });
            Ok(rs)
        })
    }
}
pub unsafe fn sift_row_version_at(
    rel: &sift_abi::HostRel,
    tid: u64,
    snap: &sift_abi::HostSnap,
    loc: &crate::types::CSiftF2Loc,
    mut base: SiftRowStateC,
) -> SiftRowStateC {
    unsafe {
        tbl_pg_val(rel.as_ptr(), || {
            let mut io = CRowOp {
                p0: rel.as_ptr().cast(),
                p1: snap.as_ptr().cast(),
                p2: ptr::from_ref(loc).cast_mut().cast(),
                u64_0: tid,
                ..Default::default()
            };
            row_op(6, &mut io)?;
            sift_rs_row_version_apply(&mut base, io.b0, io.u32_0, io.u32_1);
            Ok(base)
        })
    }
}
pub extern "C" fn sift_tbl_f2_tuple_get_latest_tid(
    scan: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::TableScanDescData>>,
    tid: Option<&mut CItemPointerData>,
) {
    let (Some(scan), Some(tid)) = (scan, tid) else { return };
    unsafe {
        let rel = (*scan.as_ptr()).rs_rd.cast::<c_void>();
        let snap = (*scan.as_ptr()).rs_snapshot.cast::<c_void>();
        tbl_pg_void(rel.cast(), || {
            let mut fio = CRowOp { p0: rel, ..Default::default() };
            row_op(7, &mut fio)?;
            let mut cur = item_ptr_bound_pack(*tid);
            let max_tries = limit_of(c"chain_tries", 1_048_576).max(1) as u64;
            for _ in 0..max_tries {
                let rs = read_row_state_inner(&*rel.cast(), cur)?;
                if !rs.found || !rs.has_succ {
                    break;
                }
                let mut vio = CRowOp { p0: snap, u32_0: rs.xmax, u32_1: rs.cmax, ..Default::default() };
                row_op(8, &mut vio)?;
                if !vio.b0 || !sift_rs_row_succ_followable(true, rs.succ) {
                    break;
                }
                cur = rs.succ;
            }
            let masked = cur & ((1u64 << 48) - 1);
            *tid = CItemPointerData::new((masked >> 16) as u32, (masked & 0xFFFF) as u16);
            Ok(())
        });
    }
}
pub fn sift_row_state_result(
    rs: &SiftRowStateC,
    cid: u32,
    tmfd: &mut crate::leaf::lock::TM_FailureData,
    tid: u64,
) -> c_int {
    let s = *rs;
    let flags = if s.found { xid_status_flags(s.xmin, s.xmax) } else { 0 };
    let xmin_cur = (flags & 1) != 0;
    let xmin_ip = (flags & 2) != 0;
    let xmin_com = (flags & 4) != 0;
    let xmax_cur = (flags & 8) != 0;
    let xmax_ip = (flags & 16) != 0;
    let (mut out_xmax, mut out_cmax, mut out_ctid) = (0u32, 0u32, 0u64);
    let res = sift_rs_row_state_judge(SiftRsRowStateJudgeArgs {
        rs,
        cid,
        tid,
        xmin_is_cur: xmin_cur,
        xmin_in_prog: xmin_ip,
        xmin_committed: xmin_com,
        xmax_is_cur: xmax_cur,
        xmax_in_prog: xmax_ip,
        out_xmax: &mut out_xmax,
        out_cmax: &mut out_cmax,
        out_ctid: &mut out_ctid,
    });
    if res == PG_TM_SELF_MODIFIED
        || res == PG_TM_BEING_MODIFIED
        || res == PG_TM_UPDATED
        || res == PG_TM_DELETED
        || (res == PG_TM_INVISIBLE && s.xmax != 0 && xmax_cur)
    {
        if out_xmax != 0 {
            (tmfd.xmax, tmfd.cmax) = (out_xmax, out_cmax);
        }
        if res == PG_TM_UPDATED || (res == PG_TM_DELETED && s.found) {
            tmfd.ctid = CItemPointerData::from_u64(out_ctid).into();
        }
    }
    res
}
pub unsafe fn row_delta_ack_inner(rel: &sift_abi::HostRel, tid: u64, cid: u32) -> Result<bool, SiftError> {
    let mut io = CRowOp { p0: rel.as_ptr().cast(), u64_0: tid, u32_0: cid, ..Default::default() };
    row_op(10, &mut io)?;
    Ok(io.b0)
}
pub unsafe fn row_part_count_inner(rel: &sift_abi::HostRel) -> Result<u32, SiftError> {
    let mut io = CRowOp { p0: rel.as_ptr().cast(), ..Default::default() };
    row_op(11, &mut io)?;
    Ok(io.u32_0)
}
pub unsafe fn sift_row_dead_to_all(
    rel: &sift_abi::HostRel,
    vistest: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::GlobalVisState>>,
    tid: u64,
) -> (bool, u32) {
    unsafe {
        tbl_pg_val(rel.as_ptr(), || {
            let rs = read_row_state_inner(rel, tid)?;
            if !rs.found || rs.xmax == 0 {
                return Ok((false, rs.xmax));
            }
            let mut dio = CRowOp {
                p0: vistest.map_or(ptr::null_mut(), |v| v.as_ptr().cast()),
                u32_0: rs.xmax,
                ..Default::default()
            };
            row_op(12, &mut dio)?;
            Ok((dio.b0, rs.xmax))
        })
    }
}
pub extern "C" fn sift_tbl_f2_index_delete_tuples(
    rel: Option<&sift_abi::HostRel>,
    delstate: Option<&mut sift_abi::handles::TmIndexDeleteOp>,
) -> u32 {
    let (Some(rel), Some(delstate)) = (rel, delstate) else { return 0 };
    unsafe { tbl_pg_val(rel.as_ptr(), || crate::row::leaf::index_delete_tuples_inner(rel, delstate)) }
}
