use crate::abi::bm::{SIFT_COL_CUT_MAX, SIFT_COLK_GROUP};
use crate::bm25::SiftSegEntry;
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::core::batch_copy::sift_rs_cbatch_add_ver;
use crate::core::rowpack::{sift_colrow_pack, sift_colrow_unpack};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::*;
use crate::order::sort::SortKeysC;
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::SiftColValueC;
use crate::table::col::gorder::StringInfoDataC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::col::{SIFT_COLS_VAR, SIFT_COLTAG_UNKNOWN};
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub(crate) unsafe fn sift_r3_dir_segs_raw_ptr(
    dir: *mut c_void,
    nsegs_out: &mut c_int,
) -> *mut SiftSegEntry {
    unsafe {
        let hdr = dir.cast::<crate::store::types::CSiftF1DirHeader>();
        let n = i32::from(crate::store::types::CSiftF1DirHeader::nsegs(hdr));
        *nsegs_out = n;
        crate::store::types::CSiftF1DirHeader::segs_mut_ptr::<SiftSegEntry>(hdr)
    }
}
pub(crate) unsafe fn sift_r3_sort_pg_begin(
    cx: *mut HostMemCtx,
    nleaf: c_int,
    work_kb: c_int,
) -> Result<*mut c_void, sift_host::SiftError> {
    let c = unsafe { pg::sort_create(cx.cast(), i64::from(nleaf), i64::from(work_kb)) }?;
    Ok(core::ptr::with_exposed_provenance_mut(c as usize))
}
pub(crate) use pg::sort_start as sift_r3_sort_pg_ts_begin;
pub(crate) unsafe fn sift_r3_sort_pg_ts_end(
    pg_ts: *mut c_void,
    count_stats: bool,
) -> Result<(), SiftError> {
    pg::run(|err| unsafe { pg::raw::sort_end(pg_ts.cast(), count_stats, err) })
}
unsafe fn pack_sort_row(
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    k: &SortKeysC,
    buf: &mut StringInfoDataC,
) {
    unsafe {
        buf.len = 0;
        if !buf.data.is_null() {
            *buf.data = 0;
        }
        appendStringInfoSpaces(buf, 4);
        crate::pg::externs::appendBinaryStringInfo(
            ptr::from_mut(buf).cast(),
            k.ver.as_ptr().cast(),
            8,
        );
        sift_colrow_pack(ptr::from_mut(buf).cast(), schema, row);
        let sz = (buf.len as u32) << 2;
        ptr::write_unaligned(buf.data.cast::<u32>(), sz);
    }
}
pub(crate) unsafe fn sift_r3_sort_pg_put_tuple(
    pg_ts: *mut c_void,
    schema: *const SiftColSchema,
    row: &SiftColRowC,
    k: *const SortKeysC,
    buf: &mut StringInfoDataC,
) -> Result<(), SiftError> {
    unsafe {
        pack_sort_row(schema, row, &*(k), buf);
        pg::run(|err| pg::raw::sort_put(pg_ts.cast(), k.cast(), buf.data.cast(), err))
    }
}
pub(crate) unsafe fn sift_r3_sort_pg_pack_len(
    schema: *const SiftColSchema,
    row: &SiftColRowC,
    k: &SortKeysC,
    buf: &mut StringInfoDataC,
) -> u32 {
    unsafe {
        pack_sort_row(schema, row, k, buf);
        buf.len as u32
    }
}
pub(crate) use pg::sort_perform as sift_r3_sort_pg_perform;
pub(crate) unsafe fn sift_r3_sort_pg_next(
    pg_ts: *mut c_void,
    schema: *const SiftColSchema,
    rcx: *mut HostMemCtx,
    in_row: &mut SiftColRowC,
    b: *mut SiftColBatchC,
) -> Result<bool, SiftError> {
    let c = pg::run(|err| unsafe { pg::raw::sort_next(pg_ts.cast(), err) })?;
    let q = core::ptr::with_exposed_provenance::<u8>(c as usize);
    if q.is_null() {
        return Ok(false);
    }
    unsafe {
        let ver = ptr::read_unaligned(q.cast::<[u32; 2]>());
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(rcx);
        let _ = sift_colrow_unpack(q.add(8).cast(), schema, in_row);
        drop(_old_mcxt);
        crate::common::host_out((), |_, err| {
            sift_rs_cbatch_add_ver(b, in_row, ver[0], ver[1], err)
        })?;
        crate::common::host_out((), |_, err| crate::abi::bm::sift_r3_mcxt_reset(rcx, err))?;
    }
    Ok(true)
}
pub(crate) unsafe fn sift_r3_sort_pg_drop(pg_ts: *mut c_void) -> Result<(), SiftError> {
    pg::run(|err| unsafe { pg::raw::sort_drop(pg_ts.cast(), err) })
}
pub(crate) fn sift_r3_sort_spill_gate(
    rows: u64,
    nranges: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::spill_gate(rows, i64::from(nranges)) }
}
pub(crate) unsafe fn sift_r3_sort_read_keys(
    _schema: *const SiftColSchema,
    leaf: *const c_int,
    nleaf: c_int,
    row: &SiftColRowC,
    k: &mut SortKeysC,
) {
    let nl = (nleaf.max(0) as usize).min(SIFT_COL_CUT_MAX);
    unsafe {
        let leaf_sl = opt_slice(leaf, nl);
        let max_lf = leaf_sl.iter().copied().max().unwrap_or(-1);
        let vals_sl = if max_lf >= 0 {
            opt_slice(row.val, max_lf as usize + 1)
        } else {
            &[]
        };
        for (i, &lf) in leaf_sl.iter().enumerate() {
            let v = &vals_sl[lf as usize];
            let nul = v.isnull || v.overflow;
            k.isnull[i] = nul;
            k.key[i] = if nul { 0 } else { v.v as i64 };
        }
        k.isnull[nl] = false;
        let tid: CItemPointerData = row.tid;
        let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
        k.key[nl] = ((u64::from(blk) << 16) | u64::from(tid.ip_posid)) as i64;
    }
}
pub(crate) unsafe fn sift_r3_sort_row_init(
    cx: *mut HostMemCtx,
    ncols: c_int,
    row: &mut SiftColRowC,
) -> Result<(), SiftError> {
    let n = ncols.max(0) as usize;
    let val_sz = n.max(1) * core::mem::size_of::<SiftColValueC>();
    let elem_sz = (n + 1) * core::mem::size_of::<*mut SiftColValueC>();
    unsafe {
        row.val = crate::common::host_out(ptr::null_mut(), |p, err| {
            crate::col::pg_prim::sift_cpg_palloc(cx, val_sz, true, p, err)
        })?
        .cast();
        row.elem = crate::common::host_out(ptr::null_mut(), |p, err| {
            crate::col::pg_prim::sift_cpg_palloc(cx, elem_sz, true, p, err)
        })?
        .cast();
    }
    Ok(())
}
pub(crate) unsafe fn sift_r3_sort_row_scope_patch(
    schema: &SiftColSchema,
    row: &mut SiftColRowC,
    scope_leaf: c_int,
    key: i64,
    kept: *const bool,
) {
    unsafe {
        let nc = schema.ncols.max(0) as usize;
        let cols = opt_slice(schema.cols, nc);
        let vals = opt_slice_mut(row.val, nc);
        let kept_sl = opt_slice(kept, nc);
        for (id, (col, val)) in cols.iter().zip(vals.iter_mut()).enumerate() {
            if col.parent >= 0 {
                continue;
            }
            if id as i32 == scope_leaf {
                *val = SiftColValueC {
                    v: key as usize,
                    len: 0,
                    lo: 0,
                    isnull: false,
                    overflow: false,
                    xp: ptr::null(),
                    xplen: 0,
                    tag: SIFT_COLTAG_UNKNOWN,
                };
            } else if !kept_sl.is_empty()
                && !kept_sl[id]
                && col.kind != SIFT_COLK_GROUP
                && col.store != SIFT_COLS_VAR
            {
                *val = SiftColValueC {
                    v: 0,
                    len: 0,
                    lo: 0,
                    isnull: true,
                    overflow: false,
                    xp: ptr::null(),
                    xplen: 0,
                    tag: SIFT_COLTAG_UNKNOWN,
                };
            }
        }
    }
}
