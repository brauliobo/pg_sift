use crate::cd::bridge::CPlaced;
use core::ffi::{c_int, c_void};
use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
use sift_pg_base::c::sift_host_mem_budget_bytes;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::{SpillFile, SpillPos};
use sift_table_f2::col_delta::chain::PlacedRow;
use sift_table_f2::col_delta::fold_btree::{FOLD_PAGE_WIRE_BYTES, FoldBTree, FoldSpillBackend};
#[derive(Debug, Default)]
pub struct PgFoldSpill {
    file: Option<SpillFile>,
}
impl PgFoldSpill {
    fn ensure_file(&mut self) -> Result<&SpillFile, SiftError> {
        if let Some(ref f) = self.file {
            return Ok(f);
        }
        Ok(self.file.insert(SpillFile::for_query()?))
    }
}
impl FoldSpillBackend for PgFoldSpill {
    fn write_page(&mut self, spill_idx: u32, raw: &[u8]) -> Result<(), SiftError> {
        let f = self.ensure_file()?;
        f.seek(SpillPos::after(u64::from(spill_idx) * FOLD_PAGE_WIRE_BYTES as u64))?;
        f.write(raw)
    }
    fn read_page(&mut self, spill_idx: u32, raw: &mut [u8]) -> Result<(), SiftError> {
        let f = self.ensure_file()?;
        f.seek(SpillPos::after(u64::from(spill_idx) * FOLD_PAGE_WIRE_BYTES as u64))?;
        f.read(raw)
    }
}
type PgFoldStore = FoldBTree<PgFoldSpill>;
pub fn sift_rs_fold_store_new() -> *mut c_void {
    let slice = unsafe { sift_host_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM as u8, 1, 1) } / 16;
    let cap = (slice / SIFT_RS_BLCKSZ).clamp(1, 256) as u32;
    Box::into_raw(Box::new(PgFoldStore::new(cap, PgFoldSpill::default()))).cast()
}
pub unsafe fn sift_rs_fold_store_visits(ptr: *const PgFoldStore, searches: &mut u64, splits: &mut u64) {
    let (found, split) = unsafe { ptr.as_ref() }.map_or((0, 0), |s| (s.searches, s.splits));
    (*searches, *splits) = (found, split);
}
pub unsafe fn sift_rs_fold_store_free(ptr: *mut PgFoldStore) {
    unsafe { sift_pg_base::guard::drop_raw_box(ptr) };
}
pub unsafe fn sift_rs_fold_store_want_add(ptr: *mut PgFoldStore, tid: u64) -> Result<bool, sift_host::SiftError> {
    let Some(store) = (unsafe { ptr.as_mut() }) else {
        return Ok(false);
    };
    store.want_add(tid)
}
pub unsafe fn sift_rs_fold_store_lookup(
    ptr: *mut PgFoldStore,
    tid: u64,
    pg_out: &mut u64,
    g_out: &mut u32,
    r_out: &mut u16,
    found_out: &mut bool,
) -> Result<(), SiftError> {
    let Some(store) = (unsafe { ptr.as_mut() }) else {
        *found_out = false;
        return Ok(());
    };
    match store.lookup_placed(tid)? {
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
pub unsafe fn sift_rs_fold_store_leaf_keys(
    ptr: *mut PgFoldStore,
    leaf_id: u32,
    want_out: *mut u64,
    cap: c_int,
    n_out: &mut c_int,
    next_out: &mut u32,
) -> Result<(), SiftError> {
    let (Some(store), dst) = (unsafe { (ptr.as_mut(), opt_slice_mut(want_out, cap.max(0) as usize)) }) else {
        return Ok(());
    };
    let (keys, next) = store.leaf_keys(leaf_id)?;
    let n = keys.len().min(dst.len());
    dst[..n].copy_from_slice(&keys[..n]);
    *n_out = n as i32;
    *next_out = next;
    Ok(())
}
fn placed_row(p: &CPlaced) -> PlacedRow {
    PlacedRow { tid: p.tid, part_gen: p.part_gen, granule_id: p.granule_id, row: p.row }
}
pub unsafe fn sift_rs_fold_store_leaf_apply(
    ptr: *mut PgFoldStore,
    leaf_id: u32,
    placed: &[CPlaced],
    twice_out: &mut bool,
) -> Result<(), SiftError> {
    let Some(store) = (unsafe { ptr.as_mut() }) else {
        return Ok(());
    };
    let mut rows: Vec<PlacedRow> = placed.iter().map(placed_row).collect();
    *twice_out = store.leaf_apply_placed(leaf_id, &mut rows)?;
    Ok(())
}
