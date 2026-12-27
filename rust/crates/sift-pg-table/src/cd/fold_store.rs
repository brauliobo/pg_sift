use crate::cd::bridge::CPlaced;
use crate::common::{host_call, host_err};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostBufFile, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
use sift_pg_base::c::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write, sift_host_mem_budget_bytes,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_f2::col_delta::chain::PlacedRow;
use sift_table_f2::col_delta::fold_btree::{FOLD_PAGE_WIRE_BYTES, FoldBTree, FoldSpillBackend};
struct PgFoldSpill {
    file: *mut HostBufFile,
}
impl Drop for PgFoldSpill {
    fn drop(&mut self) {
        if !self.file.is_null() {
            unsafe { sift_host_buffile_close(self.file) };
            self.file = ptr::null_mut();
        }
    }
}
impl PgFoldSpill {
    fn ensure_file(&mut self) -> Result<*mut HostBufFile, SiftError> {
        if self.file.is_null() {
            let mut f = ptr::null_mut();
            let mut eb = SiftErrBuf::default();
            let st = unsafe { sift_host_buffile_create_temp(false, &mut f, &mut eb) };
            if st != SiftStatus::Ok || f.is_null() {
                return Err(host_err(st, &eb));
            }
            self.file = f;
        }
        Ok(self.file)
    }
    fn seek(&mut self, f: *mut HostBufFile, spill_idx: u32) -> Result<(), SiftError> {
        let off = (spill_idx as i64) * (FOLD_PAGE_WIRE_BYTES as i64);
        host_call(|eb| unsafe { sift_host_buffile_seek(f, 0, off, 0, eb) })?;
        Ok(())
    }
}
impl FoldSpillBackend for PgFoldSpill {
    fn write_page(&mut self, spill_idx: u32, raw: &[u8]) -> Result<(), SiftError> {
        let f = self.ensure_file()?;
        self.seek(f, spill_idx)?;
        host_call(|eb| unsafe { sift_host_buffile_write(f, raw.as_ptr(), raw.len(), eb) })?;
        Ok(())
    }
    fn read_page(&mut self, spill_idx: u32, raw: &mut [u8]) -> Result<(), SiftError> {
        let f = self.ensure_file()?;
        self.seek(f, spill_idx)?;
        host_call(|eb| unsafe {
            sift_host_buffile_read_exact(f, raw.as_mut_ptr(), raw.len(), eb)
        })?;
        Ok(())
    }
}
type PgFoldStore = FoldBTree<PgFoldSpill>;
pub fn sift_rs_fold_store_new() -> *mut c_void {
    let slice = unsafe { sift_host_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM as u8, 1, 1) } / 16;
    let cap = (slice / SIFT_RS_BLCKSZ).clamp(1, 256) as u32;
    Box::into_raw(Box::new(PgFoldStore::new(
        cap,
        PgFoldSpill {
            file: ptr::null_mut(),
        },
    )))
    .cast::<c_void>()
}
pub unsafe fn sift_rs_fold_store_visits(ptr: *const c_void, searches: &mut u64, splits: &mut u64) {
    let store = unsafe { ptr.cast::<PgFoldStore>().as_ref() };
    let (found, split) = store.map_or((0, 0), |s| (s.searches, s.splits));
    (*searches, *splits) = (found, split);
}
pub unsafe fn sift_rs_fold_store_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        let _ = unsafe { Box::from_raw(ptr.cast::<PgFoldStore>()) };
    }
}
pub unsafe fn sift_rs_fold_store_want_add(
    ptr: *mut c_void,
    tid: u64,
    added_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let Some(store) = ptr.cast::<PgFoldStore>().as_mut() else {
                return Ok(());
            };
            let added = store.want_add(tid)?;
            *added_out = added;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_fold_store_lookup(
    ptr: *mut c_void,
    tid: u64,
    pg_out: *mut u64,
    g_out: *mut u32,
    r_out: *mut u16,
    found_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let Some(store) = ptr.cast::<PgFoldStore>().as_mut() else {
            *found_out = false;
            return Ok(());
        };
        let res = store.lookup_placed(tid)?;
        match res {
            Some((pg, g, r)) => {
                *pg_out = pg;
                *g_out = g;
                *r_out = r;
                *found_out = true;
            }
            None => *found_out = false,
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_fold_store_leaf_keys(
    ptr: *mut c_void,
    leaf_id: u32,
    want_out: *mut u64,
    cap: c_int,
    n_out: &mut c_int,
    next_out: &mut u32,
) -> Result<(), SiftError> {
    let (Some(store), dst) = (unsafe {
        (
            ptr.cast::<PgFoldStore>().as_mut(),
            opt_slice_mut(want_out, cap.max(0) as usize),
        )
    }) else {
        return Ok(());
    };
    let (keys, next) = store.leaf_keys(leaf_id)?;
    let n = keys.len().min(dst.len());
    dst[..n].copy_from_slice(&keys[..n]);
    *n_out = n as c_int;
    *next_out = next;
    Ok(())
}
fn placed_row(p: &CPlaced) -> PlacedRow {
    PlacedRow {
        tid: p.tid,
        part_gen: p.part_gen,
        granule_id: p.granule_id,
        row: p.row,
    }
}
pub unsafe fn sift_rs_fold_store_leaf_apply(
    ptr: *mut c_void,
    leaf_id: u32,
    placed: *const CPlaced,
    nplaced: c_int,
    twice_out: &mut bool,
) -> Result<(), SiftError> {
    let (Some(store), raw) = (unsafe {
        (
            ptr.cast::<PgFoldStore>().as_mut(),
            opt_slice(placed, nplaced.max(0) as usize),
        )
    }) else {
        return Ok(());
    };
    let mut rows: Vec<PlacedRow> = raw.iter().map(placed_row).collect();
    let twice = store.leaf_apply_placed(leaf_id, &mut rows)?;
    *twice_out = twice;
    Ok(())
}
