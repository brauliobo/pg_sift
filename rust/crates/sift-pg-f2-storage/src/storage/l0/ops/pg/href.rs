use crate::abi::sift_types::{CSiftCell, CSiftPartSpec};
use crate::f2::storage::abi::consts::{SIFT_H_ABORTED, SNAPSHOT_MVCC, XACT_ABORTED};
use crate::f2::storage::build::bl::{BuildIndex, BuildRuntime, StageRows};
use crate::f2::storage::build::metadata_hooks::sift_f2d_pdel_idx_has;
use crate::f2::storage::granule::part::write_abi::{FROZEN_XID, xid_is_normal};
use crate::f2::storage::l0::del::pend::CPendDelIndex;
use crate::f2::storage::l0::ops::href_fetch::{SIFT_XSTAT_NOT_SEEN, sift_href_sort_dedup, sift_href_unique_blocks};
use crate::f2::storage::l0::uniq::{CItemPointerData, CL0HeapRef};
use crate::f2::storage::root::rel::rel::sift_f2_rel;
use crate::f2::storage::root::stor::{StorageAccess, StorageMetadata};
use crate::host::{
    CXidCache, CXidHorizonCache, input_ptr, sift_xid_cache_init, sift_xid_cache_status, sift_xid_horizon_init,
    sift_xid_horizon_status,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostRel, HostSnap};
use sift_f2_l0::rows::{RowHead, RowKey, Rows};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::common::CFullTransactionId;
use sift_pg_table::rows::HostRow;
/* ---- `l0_ffi/href_fetch.rs` hooks ---- */
/// Rows of the heap on their way to a buffer: the one projected last, and what it takes to project them.
struct HeapRowProjector {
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

impl Drop for HeapRowProjector {
    fn drop(&mut self) {
        // SAFETY: the cursor is open until here.
        let _ = unsafe { StageRows::new(0, 1, self.cur).flush_result() };
    }
}

impl HeapRowProjector {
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
                index: input_ptr(self.f),
                info: self.rowcxt.cast(),
                state: input_ptr(ptr::from_ref(tid)),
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
    want_cols: Option<&[bool]>,
    blks: *mut u32,
    nblks: u32,
) -> Result<HeapRowProjector, SiftError> {
    unsafe {
        let f = sift_f2_rel(index);
        let mut rc = StorageAccess::new(11, 0, index);

        rc.open_result()?;
        let rowcxt = rc.result;
        let ncols = { (*f).ncols } as usize;
        let mut want_att = [false; 32];
        let mut pruned = false;
        if let Some(want_cols) = want_cols {
            let schema = crate::f2::storage::root::stor::sift_f2d_col_rel_schema(&*index);
            let natts = (*index).index().map_or(0, |i| i.columns as i32);
            for col in 0..ncols {
                if want_cols.get(col).copied().unwrap_or(false) {
                    let a = i32::from(((*schema).cols()[col]).attno);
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
        Ok(HeapRowProjector {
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
/// Appends the rows that references stand for, until `rows` takes `budget` bytes, and returns the
/// first reference left. Rows that are gone from the heap are passed over.
pub unsafe fn stage_values(
    index: *mut HostRel,
    spec: &CSiftPartSpec,
    refs: &Rows,
    budget: usize,
    rows: &mut Rows,
) -> Result<usize, SiftError> {
    unsafe {
        let mut heap = open_cur_state(index, ptr::null_mut(), true, None, ptr::null_mut(), 0)?;
        let pushed = BuildRuntime::run(2, 5).result_code == 0;
        if pushed {
            StageRows::op(2, 2).flush_result()?;
        }
        let mut take_rows = || {
            for next in 0..refs.len() {
                if rows.mem_bytes() >= budget {
                    return Ok(next);
                }
                sift_pg_base::pg::check_interrupts()?;
                let tid = CItemPointerData::from_u64(refs.tids()[next]);
                let mut fetch =
                    StageRows { result_code: 1, rows: input_ptr(&raw const tid), ..StageRows::new(0, 2, heap.cur) };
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
/// Appends the rows that `refs` stand for, those `snap` can see or, without one, all that are not aborted, except the
/// deleted ones of `deleted`. `cols` says which columns are read. Returns whether rows of an earlier flush are gone.
///
/// # Safety
/// `index` must be open and `spec` that of its parts, which has as many columns as `cols`; `snap` and `deleted` must be
/// live or null.
pub unsafe fn href_rows(
    index: &HostRel,
    spec: &CSiftPartSpec,
    snap: *mut HostSnap,
    deleted: *const CPendDelIndex,
    refs: &mut [CL0HeapRef],
    cols: Option<&[bool]>,
    mut rows: Option<&mut Rows>,
) -> Result<(bool, u64), SiftError> {
    let index = ptr::from_ref(index).cast_mut();
    // SAFETY: the caller promises it; the cursor stays open until the last row is projected.
    unsafe {
        let refs = visible_refs(snap, deleted, refs)?;
        let gone = snap.is_null() && !deleted.is_null();
        if refs.is_empty() {
            return Ok((gone, 0));
        }
        let active = BuildRuntime::run(2, 5);
        let pushed = active.result_code == 0 && (active.count == 0 || active.detail != 0);
        if pushed {
            StageRows::op(2, 2).flush_result()?;
        }
        let mut blks = vec![0; refs.len()];
        let nblks = sift_href_unique_blocks(refs.as_ptr(), refs.len() as u32, blks.as_mut_ptr());
        let mut heap = open_cur_state(index, snap, false, cols, blks.as_mut_ptr(), nblks)?;
        let mut found = 0;
        for href in &*refs {
            let mut fetch = StageRows { rows: input_ptr(&raw const href.ctid), ..StageRows::new(0, 2, heap.cur) };
            fetch.flush_result()?;
            if fetch.count == 0 {
                continue;
            }
            if let Some(rows) = rows.as_deref_mut() {
                let own = StorageMetadata::run_oid(5, 0, href.xmin).mode != 0;
                let xmin = if fetch.detail != 0 { FROZEN_XID } else { href.xmin };
                let head = RowHead { tid: href.ctid.to_u64(), xmin, cmin: if own { fetch.oid } else { 0 }, subxid: 0 };
                heap.project(&href.ctid, false, |heap| {
                    rows.push(head, heap.key, &HostRow::new(spec, heap.cells.as_ptr(), heap.elem.as_ptr().cast()))
                })?;
            }
            found += 1;
        }
        drop(heap);
        if pushed {
            BuildRuntime::run(1, 13);
        }
        Ok((gone || snap.is_null() && found < refs.len(), found as u64))
    }
}

/// The references whose rows are to be fetched, in the order of the heap and one for each address.
unsafe fn visible_refs(
    snap: *mut HostSnap,
    deleted: *const CPendDelIndex,
    refs: &mut [CL0HeapRef],
) -> Result<&mut [CL0HeapRef], SiftError> {
    // SAFETY: the caller of `href_rows` promises live arguments, and each cache is set up before it is asked.
    unsafe {
        let mvcc = !snap.is_null() && {
            let mut kind = StorageMetadata::new(4, 0, snap);
            kind.inspect();
            kind.mode == SNAPSHOT_MVCC
        };
        let (mut seen, mut horizon) = (CXidCache::new_zeroed(), CXidHorizonCache::new_zeroed());
        if mvcc {
            sift_xid_cache_init(&mut seen, snap);
        } else {
            sift_xid_horizon_init(&mut horizon, CFullTransactionId { value: 0 });
        }
        let mut is_there = |xid| {
            if mvcc {
                !matches!(sift_xid_cache_status(&mut seen, xid), XACT_ABORTED | SIFT_XSTAT_NOT_SEEN)
            } else {
                sift_xid_horizon_status(&mut horizon, xid) != SIFT_H_ABORTED
            }
        };
        let mut count = 0;
        for at in 0..refs.len() {
            let href = refs[at];
            let there = !xid_is_normal(href.xmin) || is_there(href.xmin);
            if there && (deleted.is_null() || !sift_f2d_pdel_idx_has(deleted.cast(), href.ctid.to_u64())) {
                refs[count] = href;
                count += 1;
            }
        }
        let count = sift_href_sort_dedup(&mut refs[..count]) as usize;
        Ok(&mut refs[..count])
    }
}
