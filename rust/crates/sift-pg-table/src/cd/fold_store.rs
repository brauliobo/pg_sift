use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
use sift_pg_base::c::sift_host_mem_budget_bytes;

use sift_pg_base::pg::{SpillFile, SpillPos};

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
pub type PgFoldStore = FoldBTree<PgFoldSpill>;
pub fn sift_rs_fold_store_new() -> PgFoldStore {
    let slice = unsafe { sift_host_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM as u8, 1, 1) } / 16;
    let cap = (slice / SIFT_RS_BLCKSZ).clamp(1, 256) as u32;
    PgFoldStore::new(cap, PgFoldSpill::default())
}
