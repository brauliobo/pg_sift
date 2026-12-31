use crate::abi::sift_types::{CSiftCell, CSiftPartSpec};
use crate::f2::storage::abi::consts::{SIFT_H_ABORTED, SIFT_XSTAT_COMMITTED, SNAPSHOT_MVCC, XACT_ABORTED};
use crate::f2::storage::build::bl::{BuildIndex, BuildRuntime, StageRows};
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::build::metadata_hooks::sift_f2d_pdel_idx_has;
use crate::f2::storage::l0::ops::href_fetch::{
    CHrefTuple, href_prefilter_direct, href_resolve_direct, sift_href_sort_dedup, sift_href_unique_blocks,
};
use crate::f2::storage::l0::rowbuf::{CRowBuf, sift_r3_rowbuf_add};
use crate::f2::storage::l0::uniq::{CItemPointerData, CL0HeapRef};
use crate::f2::storage::root::rel::rel::sift_f2_rel;
use crate::f2::storage::root::stor::{StorageAccess, StorageMetadata, stor_rel_info};
use crate::host::{CXidCache, sift_xid_cache_init, sift_xid_cache_status};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_l0::rows::{RowHead, RowKey, Rows};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_core::sys::common::CFullTransactionId;
use sift_pg_table::rows::HostRow;
/* ---- `l0_ffi/href_fetch.rs` hooks ---- */
/// Rows of the heap on their way to a buffer: the one projected last, and what it takes to project them.
struct HeapRows {
    index: *mut HostRel,
    cur: *mut c_void,
    values: *mut c_void,
    isnull: *mut bool,
    f: *const crate::f2::storage::abi::structs::CSiftF2Rel,
    rowcxt: *mut sift_abi::HostMemCtx,
    cells: Vec<CSiftCell>,
    elem: Vec<*mut CSiftCell>,
    key: RowKey,
}

impl Drop for HeapRows {
    fn drop(&mut self) {
        // SAFETY: the cursor is open until here.
        let _ = unsafe { StageRows::new(0, 1, self.cur).flush_result() };
    }
}

impl HeapRows {
    /// Projects the row at `tid`, which was fetched last, and hands it to `take`. `staged` rows have a key already.
    unsafe fn project(
        &mut self,
        tid: &CItemPointerData,
        staged: bool,
        take: impl FnOnce(&Self) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        unsafe {
            StageRows::new(0, 3, self.cur).flush_result()?;
            self.cells.fill(CSiftCell::default());
            self.elem.fill(ptr::null_mut());
            self.key = [0; size_of::<RowKey>()];
            let mut build = BuildIndex {
                kind: 1,
                mode: if staged { 2 } else { 0 },
                heap: self.index.cast(),
                index: crate::host::input_ptr(self.f),
                info: self.rowcxt.cast(),
                state: crate::host::input_ptr(ptr::from_ref(tid)),
                slot: self.values.cast(),
                fetch: self.isnull.cast(),
                context: self.cells.as_mut_ptr().cast(),
                snapshot: self.elem.as_mut_ptr().cast(),
                worker: self.key.as_mut_ptr().cast(),
                ..Default::default()
            };
            build.build_result()?;
            let taken = take(self);
            crate::f2::storage::build::du::reset_mcxt(self.rowcxt);
            StageRows::new(0, 4, self.cur).flush_result()?;
            taken
        }
    }
}

unsafe fn open_cur_state(
    index: *mut HostRel,
    snap: *mut HostSnap,
    snap_any: bool,
    want_cols: *const bool,
    blks: *mut u32,
    nblks: u32,
) -> Result<HeapRows, SiftError> {
    unsafe {
        let f = sift_f2_rel(index);
        let mut rc = StorageAccess::new(11, 0, index);

        rc.open_result()?;
        let rowcxt = rc.result;
        let ncols = { (*f).ncols } as usize;
        let mut want_att = [false; 32];
        let mut pruned = false;
        if !want_cols.is_null() {
            let schema = crate::f2::storage::root::stor::sift_f2d_col_rel_schema(index);
            let natts = stor_rel_info(index, ptr::null_mut()).count;
            for col in 0..ncols {
                if *want_cols.add(col) {
                    let a = i32::from((*(*schema).cols.add(col)).attno);
                    if a >= 1 && a <= natts {
                        want_att[(a - 1) as usize] = true;
                    }
                }
            }
            for a in 0..natts as usize {
                if !want_att[a] {
                    pruned = true;
                    break;
                }
            }
        }
        let mut or = StageRows {
            result_code: i32::from(snap_any),
            count: i32::from(pruned),
            oid: nblks,
            rows: snap.cast(),
            ..StageRows::new(0, 0, index)
        };
        or.page = if pruned { want_att.as_mut_ptr().cast() } else { ptr::null_mut() };
        or.buffer = blks.cast();

        or.flush_result()?;
        Ok(HeapRows {
            index,
            cur: or.source,
            values: or.target.cast(),
            isnull: or.entry.cast(),
            f,
            rowcxt: rowcxt.cast(),
            cells: vec![sift_pg_base::zero::FromZeros::new_zeroed(); ncols.max(1)],
            elem: vec![ptr::null_mut(); ncols.max(1)],
            key: [0; size_of::<RowKey>()],
        })
    }
}
/// Appends the rows that the references from `first` on stand for, until `rows` takes `budget` bytes, and returns the
/// first reference left. Rows that are gone from the heap are passed over.
pub unsafe fn stage_values(
    index: *mut HostRel,
    spec: &CSiftPartSpec,
    refs: &Rows,
    first: usize,
    budget: usize,
    rows: &mut Rows,
) -> Result<usize, SiftError> {
    unsafe {
        let mut heap = open_cur_state(index, ptr::null_mut(), true, ptr::null(), ptr::null_mut(), 0)?;
        let pushed = BuildRuntime::run(2, 5).result_code == 0;
        if pushed {
            StageRows::op(2, 2).flush_result()?;
        }
        let mut take_rows = || {
            for next in first..refs.len() {
                if rows.mem_bytes() >= budget {
                    return Ok(next);
                }
                sift_pg_base::pg::check_interrupts()?;
                let tid = CItemPointerData::from_u64(refs.tids()[next]);
                let mut fetch = StageRows {
                    result_code: 1,
                    rows: crate::host::input_ptr(&raw const tid),
                    ..StageRows::new(0, 2, heap.cur)
                };
                fetch.flush_result()?;
                if fetch.count != 0 {
                    let (xmin, cmin, subxid) = (refs.xmins()[next], refs.cmins()[next], refs.subxids()[next]);
                    let head = RowHead { tid: refs.tids()[next], xmin, cmin, subxid };
                    heap.project(&tid, true, |heap| {
                        let row = HostRow::new(spec, heap.cells.as_ptr(), heap.elem.as_ptr().cast());
                        rows.push(head, refs.keys()[next], &row)
                    })?;
                }
            }
            Ok::<_, SiftError>(refs.len())
        };
        let taken = take_rows();
        drop(heap);
        if pushed {
            BuildRuntime::run(1, 13);
        }
        taken
    }
}
pub unsafe fn sift_r3_l0h_href_rows_try(
    index: *mut HostRel,
    snap: *mut HostSnap,
    px: *const c_void,
    refs: *mut CL0HeapRef,
    n_in: u32,
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    want_cols: *const bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mvcc = if snap.is_null() {
                false
            } else {
                let mut sr = StorageMetadata::new(4, 0, snap);

                sr.inspect();
                sr.mode == SNAPSHOT_MVCC
            };
            let mut xc: CXidCache = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut hc: crate::host::CXidHorizonCache = sift_pg_base::zero::FromZeros::new_zeroed();
            if mvcc {
                sift_xid_cache_init(&mut xc, snap);
            } else {
                crate::host::sift_xid_horizon_init(&mut hc, CFullTransactionId { value: 0 });
            }
            if snap.is_null() && !px.is_null() {
                (*rb.cast::<CRowBuf>()).dropped_refs = true;
            }
            let n1 = href_prefilter_direct(
                opt_slice_mut(refs, n_in as usize),
                mvcc,
                |xid| {
                    Ok(if mvcc {
                        sift_xid_cache_status(&mut xc, xid)
                    } else if crate::host::sift_xid_horizon_status(&mut hc, xid) == SIFT_H_ABORTED {
                        XACT_ABORTED
                    } else {
                        SIFT_XSTAT_COMMITTED
                    })
                },
                |r| {
                    if px.is_null() {
                        return Ok(false);
                    }
                    let tid = &r.ctid;
                    let t64 = ((u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo)) << 16 | u64::from(tid.ip_posid);
                    Ok(sift_f2d_pdel_idx_has(px.cast(), t64))
                },
            )?;
            let n = sift_href_sort_dedup(opt_slice_mut(refs, n1 as usize));
            if n > 0 {
                let sr = BuildRuntime::run(2, 5);
                let pushed = sr.result_code == 0 && (sr.count == 0 || sr.detail != 0);
                if pushed {
                    StageRows::op(2, 2).flush_result()?;
                }
                let mut blks = vec![0u32; n as usize];
                let nblks = sift_href_unique_blocks(refs, n, blks.as_mut_ptr());
                let mut st = open_cur_state(index, snap, false, want_cols, blks.as_mut_ptr(), nblks)?;
                let cur = st.cur;
                let resolved = href_resolve_direct(
                    opt_slice_mut(refs, n as usize),
                    |href| {
                        let mut fr = StageRows::new(0, 2, cur);
                        let tid = href.ctid;
                        fr.rows = crate::host::input_ptr(&raw const tid);
                        fr.flush_result()?;
                        if fr.count != 0 {
                            Ok(Some(CHrefTuple { frozen: fr.detail != 0, _pad: [0; 3], cmin: fr.oid }))
                        } else {
                            Ok(None)
                        }
                    },
                    |xid| StorageMetadata::run_oid(5, 0, xid).mode != 0,
                    |href, xmin, cmin| {
                        let tid = href.ctid;
                        st.project(&tid, false, |row| {
                            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*rb.cast::<CRowBuf>()).cx.cast());
                            let (cells, elem) = (row.cells.as_ptr(), row.elem.as_ptr().cast());
                            sift_r3_rowbuf_add(rb.cast(), tid.to_u64(), xmin, cmin, 0, row.key.as_ptr(), cells, elem)
                        })
                    },
                )?;
                if resolved < n && snap.is_null() {
                    (*rb.cast::<CRowBuf>()).dropped_refs = true;
                }
                drop(st);
                if pushed {
                    BuildRuntime::run(1, 13);
                }
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
