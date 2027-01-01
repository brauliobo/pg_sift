use crate::cd::bridge::CSiftColDeltaAnchor;
use crate::cd::dir_cov_pg::CSiftColDeltaDirEntry as DirEntry;
pub use crate::cd::dir_cov_pg::CSiftExtent;
use crate::common::sift_col_delta_check_link;

use core::ffi::{CStr, c_char, c_int};

use core::ptr;
use sift_host::SiftError;

use crate::cd::dir_cov_pg::CSiftColDeltaPageReader;
use sift_table_f2::col_delta::trail::{TrailHost, TrailState};
use sift_table_f2::col_delta::watch_exec::WalkAnchor;
struct PgTrailHost<'a>(&'a CSiftColDeltaPageReader);
impl TrailHost for PgTrailHost<'_> {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        crate::pg::check_interrupts()
    }
    fn read_and_check_page(&mut self, blk: u32, dst: &mut [u8]) -> Result<Option<&'static CStr>, SiftError> {
        let why =
            unsafe { crate::leaf::cd_fold::cd_trail_read_blk_try(self.0, blk, dst.as_mut_ptr().cast::<c_char>())? };
        Ok(unsafe { crate::common::finish_page_check(dst, why) })
    }
    fn check_link(&self, page: &[u8], depth: i32, prev_blk: u32) -> Option<&'static CStr> {
        unsafe {
            let why = sift_col_delta_check_link(page.as_ptr(), depth, prev_blk);
            if why.is_null() { None } else { Some(CStr::from_ptr(why)) }
        }
    }
}
pub unsafe fn sift_rs_trail_open(
    part_id: u64,
    anchor: &CSiftColDeltaAnchor,
    entries: Option<&[DirEntry]>,
    dir_blks: &[u32],
    pre: Option<&TrailState>,
    reader: &CSiftColDeltaPageReader,
) -> Result<(TrailState, Option<&'static CStr>), SiftError> {
    let a = *anchor;
    let walk_a = WalkAnchor {
        magic: a.magic,
        version: a.version,
        npages: a.npages,
        delta_head_blkno: a.delta_head_blkno,
        flags: a.flags,
        pad: a.pad,
    };
    let blks = entries.map(|entries| entries.iter().map(|e| e.blkno).collect::<Vec<u32>>());
    let mut trail = TrailState::new(part_id);
    let why = trail.finish_open(&mut PgTrailHost(reader), walk_a, blks.as_deref(), dir_blks.to_vec(), pre)?;
    Ok((trail, why))
}
#[derive(Copy, Clone, Debug)]
pub struct TrailPageRead {
    pub page: *const c_char,
    pub nrec: u32,
    pub first_seq: u32,
    pub why: *const c_char,
}
impl Default for TrailPageRead {
    fn default() -> Self {
        Self { page: ptr::null(), nrec: 0, first_seq: 0, why: ptr::null() }
    }
}
pub unsafe fn sift_rs_trail_read_page(
    trail: &mut TrailState,
    idx: c_int,
    reader: &CSiftColDeltaPageReader,
) -> Result<TrailPageRead, SiftError> {
    let mut host = PgTrailHost(reader);
    let i = idx.max(0) as usize;
    match trail.read_page_at(&mut host, i)? {
        Ok(nrec) => {
            let meta = trail.meta_at(i);
            Ok(TrailPageRead {
                page: trail.page_buf.as_ptr().cast::<c_char>(),
                nrec,
                first_seq: meta.first_seq,
                why: ptr::null(),
            })
        }
        Err(why) => Ok(TrailPageRead { why: why.as_ptr(), ..TrailPageRead::default() }),
    }
}
pub fn sift_rs_trail_extents(t: &TrailState, from: usize, count: usize) -> Vec<CSiftExtent> {
    t.pages.iter().skip(from).take(count).map(|p| CSiftExtent { start: p.blk, nblocks: 1 }).collect()
}
