use crate::abi::consts::SIFT_META_FAILURES_MASK;
use crate::consts::{SIFT_BLCKSZ, SIFT_TBL_SEG_TOMB};
use crate::store::types::CSiftSegEntry;
use sift_f1_store::dir_substrate::wire::SiftSegKind;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1DirSummary {
    pub data_bytes: i64,
    pub l0_open: i32,
    pub l0_sealed: i32,
    pub l1_parts: i32,
    pub maint_failures: u32,
}
pub(crate) fn sift_rs_f1_inspect_dir_summary(segs: &[CSiftSegEntry], meta_flags: u32, is_table: bool) -> CF1DirSummary {
    let mut sum = CF1DirSummary {
        maint_failures: if is_table { 0 } else { meta_flags & SIFT_META_FAILURES_MASK },
        ..CF1DirSummary::default()
    };
    for e in segs {
        if is_table && (e.flags & SIFT_TBL_SEG_TOMB) != 0 {
            continue;
        }
        if e.kind == SiftSegKind::Immutable as u8 {
            sum.data_bytes += e.bytes as i64;
            sum.l1_parts += 1;
        } else if e.kind == SiftSegKind::WbufSealed as u8 {
            sum.l0_sealed += 1;
        } else if e.kind == SiftSegKind::WbufOpen as u8 {
            sum.l0_open += 1;
        }
    }
    sum
}
pub(crate) fn sift_rs_f1_inspect_progress_total(segs: &[CSiftSegEntry], promote: bool) -> i64 {
    let want = if promote { SiftSegKind::WbufSealed as u8 } else { SiftSegKind::Immutable as u8 };
    segs.iter().filter(|e| e.kind == want).count() as i64
}
pub fn sift_rs_f1_inspect_status_bytes(
    relation_blocks: i64,
    free_blocks: i64,
    data_bytes: i64,
    size_out: &mut i64,
    meta_out: &mut i64,
    used_out: &mut i64,
) {
    let size = relation_blocks * (SIFT_BLCKSZ as i64);
    let free = free_blocks * (SIFT_BLCKSZ as i64);
    let meta = (size - data_bytes - free).max(0);
    let used = size - free;

    *size_out = size;
    *meta_out = meta;
    *used_out = used;
}

#[derive(Debug)]
pub struct OrphanBlocks {
    pub generations: std::collections::HashSet<u64>,
    pub words: Vec<u64>,
}
impl OrphanBlocks {
    pub fn extents(&self, referenced: &[u64]) -> Vec<sift_abi::ffi::CSiftExtent> {
        let mut runs: Vec<sift_abi::ffi::CSiftExtent> = Vec::new();
        for (i, &word) in self.words.iter().enumerate() {
            let mut bits = word & !referenced.get(i).copied().unwrap_or_default();
            while bits != 0 {
                let block = i as u32 * 64 + bits.trailing_zeros();
                if let Some(last) = runs.last_mut()
                    && last.start + last.nblocks == block
                {
                    last.nblocks += 1;
                } else {
                    runs.push(sift_abi::ffi::CSiftExtent { start: block, nblocks: 1 });
                }
                bits &= bits - 1;
            }
        }
        runs
    }
}
