use crate::cd::dir_cov_pg::CSiftColDeltaPageReader;
use crate::leaf::CSiftF2PgIo;
use crate::leaf::cd_disk::*;
use crate::leaf::dispatch::cd::*;
use core::ffi::CStr;
use sift_abi::pg::BLCKSZ;
use sift_f2_wire::page::page_seal;
impl CSiftColDeltaPageReader {
    /// Reads a page of a chain, or of its directory, and tells why it cannot be used, if it cannot.
    ///
    /// # Safety
    /// The callbacks and the context of the reader are live.
    pub unsafe fn read_page(
        &self,
        directory: bool,
        blk: u32,
        page: &mut [u8],
    ) -> Result<Option<&'static CStr>, SiftError> {
        assert!(page.len() >= BLCKSZ, "a delta page does not fit the buffer");
        let read = if directory { self.read_dir } else { self.read };
        let (p1, p3) = (read as *mut c_void, page.as_mut_ptr().cast());
        let mut io = CSiftF2PgIo { a: 0, p1, p2: self.ctx, p3, b: blk, ..Default::default() };
        crate::leaf::cd_callback_op(&mut io)?;
        Ok((!io.cp1.is_null()).then(|| unsafe { CStr::from_ptr(io.cp1.cast()) }))
    }
}
pub unsafe fn cdd_extract_blk_try(
    rel: &sift_abi::HostRel,
    blk: u32,
    ord: u16,
    tmp: &mut [CSiftCdCoverage],
) -> Result<u32, SiftError> {
    unsafe {
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        (sift_f2_pg_blk_read_try(rel.as_ptr(), blk, BUFFER_LOCK_SHARE, &mut buf, &mut page))?;
        let n = sift_cddir_cov_extract_page(
            sift_pg_base::guard::opt_slice(page.cast(), sift_abi::SIFT_RS_BLCKSZ),
            ord,
            tmp,
        ) as u32;
        sift_f2_pg_buf_unlock_release(buf);
        Ok(n)
    }
}
pub fn cdd_inc_v2_neg_hits() {
    cd_test_cddir_v2_neg_hit();
}
/* ---- Disk writer (`SiftColDeltaDiskChain`) ---- */
fn disk_release_blks_quiet(rel: Option<&sift_abi::HostRel>, blks: &[u32]) {
    let Some(rel) = rel.filter(|_| !blks.is_empty()) else { return };
    let ext: Vec<CSiftExtent> = blks.iter().map(|&b| CSiftExtent { start: b, nblocks: 1 }).collect();
    unsafe { sift_fsm_release_quiet(Some(rel), ext.as_ptr(), ext.len() as i32, 0) };
}
pub unsafe fn cd_disk_release_and_free(d: &mut DiskChainRs, is_abort: bool) {
    let blks = if is_abort { if d.committed { &[][..] } else { &d.alloc_blks } } else { &d.replace_blks };
    disk_release_blks_quiet(unsafe { d.rel.as_ref() }, blks);
    d.alloc_blks.clear();
    d.replace_blks.clear();
}
fn expect_cd_page(
    rel: &sift_abi::HostRel,
    page: &[u8; sift_abi::pg::BLCKSZ],
    blk: u32,
    ptype: u16,
    pid: u32,
    kind: &str,
) -> Result<u32, SiftError> {
    unsafe { sift_f2_pg_page_expect_try(rel.as_ptr(), page.as_ptr().cast_mut(), blk, ptype, 0, pid) }?;
    let info = cd_page_inspect(page);
    if !info.sum_ok {
        return Err(cd_corrupt_err(rel, &format!("Block {blk} of the {kind} does not match its checksum.")));
    }
    Ok(info.used)
}
struct LockedDir {
    buf: i32,
    page: *const [u8; sift_abi::pg::BLCKSZ],
}
impl Drop for LockedDir {
    fn drop(&mut self) {
        unlock_buf_opt(&mut self.buf);
    }
}
impl LockedDir {
    fn read(rel: &HostRel, blk: u32, pid: u32, mode: c_int) -> Result<Self, SiftError> {
        let (mut buf, mut page) = (0, ptr::null_mut());
        unsafe { sift_f2_pg_blk_read_try(rel.as_ptr(), blk, mode, &mut buf, &mut page)? };
        let locked = Self { buf, page: page.cast() };
        expect_cd_page(rel, locked.bytes(), blk, SIFT_PT_COL_DELTA_DIR, pid, "column delta directory")?;
        let why = unsafe { sift_cddir_page_check(page.cast()) };
        if !why.is_null() {
            let ws = unsafe { core::ffi::CStr::from_ptr(why) }.to_string_lossy();
            return Err(cd_corrupt_err(rel, &format!("{ws} (partition {pid}).")));
        }
        Ok(locked)
    }
    fn bytes(&self) -> &[u8; sift_abi::pg::BLCKSZ] {
        unsafe { &*self.page }
    }
}
pub(super) fn cddir_newest_data_rs(rel: &HostRel, pid: u32, dh: u32) -> Result<u32, SiftError> {
    use sift_table_f2::col_delta::dir_cov::{DIR_ENTRY_SIZE, DIR_HDR_SIZE, DirHdr, PAGE_DATA_OFF};
    let page = LockedDir::read(rel, dh, pid, BUFFER_LOCK_SHARE)?;
    let data = &page.bytes()[PAGE_DATA_OFF..];
    let hdr = DirHdr::decode_le(data);
    let offset = DIR_HDR_SIZE + (hdr.nentries as usize - 1) * DIR_ENTRY_SIZE;
    Ok(sift_table_f2::col_delta::disk::DirEntryItem::decode_le(&data[offset..offset + DIR_ENTRY_SIZE]).blkno)
}
pub(crate) fn append_in_place_rs(
    d: &mut DiskChainRs,
    head: u32,
    dir_head: u32,
    b: &mut CSiftColDeltaBatch,
    next: u64,
    whole: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let (rel, pid) = (&*d.rel, (*d.entry).part_id as u32);
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        (sift_f2_pg_blk_read_try(rel.as_ptr(), head, BUFFER_LOCK_EXCLUSIVE, &mut buf, &mut page))?;
        let (mut dbuf, mut part) = (0i32, CSiftColDeltaBatch::default());
        let b_ptr = ptr::from_mut(b);
        let mut batch: *const CSiftColDeltaBatch = b_ptr;
        let res = (|| -> Result<bool, SiftError> {
            let used = expect_cd_page(rel, &*page.cast(), head, SIFT_PT_COL_DELTA, pid, "column delta chain")?;
            let h_flags = page.add(SIFT_PAGE_HDR_SIZE + 4).cast::<u16>().read_unaligned();
            let h_mask = page.add(SIFT_PAGE_HDR_SIZE + 20).cast::<u32>().read_unaligned();
            d.chain_mask = if (h_flags & SIFT_CDPG_CHAIN_MASK) != 0 { h_mask } else { u32::MAX };
            let room = sift_rs_cd_page_append_room(h_flags, used);
            let nbytes = (*b_ptr).nbytes;
            if (*b_ptr).nentries == 0 || (whole && nbytes > room) {
                return Ok(false);
            }
            if dir_head != INVALID_BLOCK_NUMBER {
                let mut dpage = ptr::null_mut();
                (sift_f2_pg_blk_read_try(rel.as_ptr(), dir_head, BUFFER_LOCK_EXCLUSIVE, &mut dbuf, &mut dpage))?;
                if !sift_rs_cddir_cov_can_widen_last(
                    sift_pg_base::guard::opt_slice(dpage.cast(), sift_abi::SIFT_RS_BLCKSZ),
                    opt_slice((*b_ptr).bytes, nbytes.min(room) as usize),
                ) {
                    return Ok(false);
                }
            }
            if nbytes > room {
                sift_col_delta_batch_split(b_ptr, room, next, ptr::from_mut(&mut part));
                if part.nentries == 0 {
                    return Ok(false);
                }
                batch = &part;
            }
            sift_col_delta_xlog_append(rel.as_ptr().cast(), buf, dbuf, batch);
            d.chain_mask |= cd_chain_mask((*batch).attnum_bloom);
            cd_bump_part_append_counters(rel, pid);
            if !whole {
                let to_free = if ptr::eq(batch, b_ptr) { b_ptr } else { ptr::from_mut(&mut part) };
                sift_col_delta_batch_free(to_free);
            }
            Ok(true)
        })();
        if dbuf != 0 {
            sift_f2_pg_buf_unlock_release(dbuf);
        }
        sift_f2_pg_buf_unlock_release(buf);
        res
    }
}
pub(crate) struct DirPageGenSpec<'a> {
    pub(crate) rel: &'a HostRel,
    pub(crate) blk: u32,
    pub(crate) gen_id: u64,
    pub(crate) pid: u32,
    pub(crate) next: u32,
    pub(crate) pb: u32,
    pub(crate) pfx: u32,
    pub(crate) entries: &'a [CSiftColDeltaDirEntry],
    pub(crate) v2: bool,
    pub(crate) coverage: &'a [CSiftCdCoverage],
    pub(crate) lo: u64,
    pub(crate) hi: u64,
}
pub(crate) fn fmt_dir_pg_gen(
    DirPageGenSpec { rel, blk, gen_id, pid, next, pb, pfx, entries, v2, coverage, lo, hi }: DirPageGenSpec<'_>,
) -> Result<(), SiftError> {
    unsafe {
        cd_visit_id(10);
        with_cd_xlog_page(rel, true, blk, |page| {
            if v2 {
                sift_cddir_cov_page_init(page, gen_id, pid, next, pb);
            } else {
                sift_cddir_page_init(page.as_mut_ptr().cast(), gen_id, pid, next, pb);
            }
            set_dir_prefix(page, Some(pfx));
            if v2 {
                sift_cddir_cov_page_append(
                    page,
                    entries,
                    coverage,
                    pb,
                    (CFullTransactionId { value: lo }, CFullTransactionId { value: hi }),
                );
            } else {
                sift_cddir_page_append_batch(
                    page.as_mut_ptr().cast(),
                    entries.as_ptr(),
                    entries.len() as c_int,
                    pb,
                    lo,
                    hi,
                );
            }
        })
    }
}
pub(crate) fn set_dir_prefix(page: &mut [u8; sift_abi::SIFT_RS_BLCKSZ], prefix: Option<u32>) {
    use sift_table_f2::col_delta::dir_cov::{DirHdr, PAGE_DATA_OFF};
    let mut hdr = DirHdr::decode_le(&page[PAGE_DATA_OFF..]);
    if let Some(mask) = prefix {
        hdr.flags |= SIFT_CDDIR_CHAIN_MASK;
        hdr.chain_mask = mask;
    } else {
        hdr.flags &= !SIFT_CDDIR_CHAIN_MASK;
        hdr.chain_mask = INVALID_BLOCK_NUMBER;
    }
    hdr.encode_le(&mut page[PAGE_DATA_OFF..]);
}
fn lock_tail_buf_rs(rel: &sift_abi::HostRel, tb: u32, pid: u32) -> Result<i32, SiftError> {
    unsafe {
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        (sift_f2_pg_blk_read_try(rel.as_ptr(), tb, BUFFER_LOCK_EXCLUSIVE, &mut buf, &mut page))?;
        let w = sift_part_tail_page_check(rel, page.cast(), tb, pid, 0);
        if !w.is_null() {
            sift_f2_pg_buf_unlock_release(buf);
            let ws = core::ffi::CStr::from_ptr(w).to_string_lossy();
            return Err(cd_corrupt_err(rel, &format!("Block {tb}: {ws} (partition {pid}).")));
        }
        Ok(buf)
    }
}
pub(crate) struct DiskDirCtx<'a> {
    pub(crate) rel: &'a HostRel,
    tail_blk: u32,
    pub(crate) pid: u32,
    head: Option<LockedDir>,
    tbuf: i32,
}
#[inline]
fn unlock_buf_opt(buf: &mut i32) {
    if *buf != 0 {
        unsafe { sift_f2_pg_buf_unlock_release(*buf) };
        *buf = 0;
    }
}
impl<'a> DiskDirCtx<'a> {
    pub(crate) fn new(rel: &'a HostRel, pid: u32, tail_blk: u32) -> Self {
        Self { rel, pid, tail_blk, head: None, tbuf: 0 }
    }
    pub(crate) fn lock_head(&mut self, blk: u32, share: bool) -> Result<&[u8], SiftError> {
        let mode = if share { BUFFER_LOCK_SHARE } else { BUFFER_LOCK_EXCLUSIVE };
        self.head = Some(LockedDir::read(self.rel, blk, self.pid, mode)?);
        self.page()
    }
    pub(crate) fn page(&self) -> Result<&[u8], SiftError> {
        let head = self.head.as_ref().ok_or_else(|| SiftError::invariant("directory head is not locked"))?;
        Ok(head.bytes())
    }
    pub(crate) fn unlock_head(&mut self) {
        self.head = None;
    }
    pub(crate) fn unlock_tail(&mut self) {
        unlock_buf_opt(&mut self.tbuf);
    }
    pub(crate) fn cleanup(&mut self, created: &[u32]) {
        self.unlock_tail();
        self.unlock_head();
        disk_release_blks_quiet(Some(self.rel), created);
        sift_fsm_note_orphans(&crate::leaf::file_locator(self.rel));
    }
    pub(crate) fn append(
        &mut self,
        xl: &CSiftXlCddirAppend,
        entries: &[CSiftColDeltaDirEntry],
        coverage: &[CSiftCdCoverage],
    ) -> Result<(), SiftError> {
        let head = self.head.take().ok_or_else(|| SiftError::invariant("directory head is not locked"))?;
        let tail = lock_tail_buf_rs(self.rel, self.tail_blk, self.pid)?;
        unsafe {
            sift_cddir_xlog_append(
                self.rel.as_ptr().cast(),
                (head.buf, tail),
                xl,
                ptr::null(),
                entries.as_ptr().cast(),
                (coverage.as_ptr().cast(), coverage.len() as u32),
            );
            sift_f2_pg_buf_unlock_release(tail);
        }
        Ok(())
    }
    pub(crate) fn append_unpublished(
        &mut self,
        entries: &[CSiftColDeltaDirEntry],
        coverage: Option<&[CSiftCdCoverage]>,
        prev: u32,
        lo: u64,
        hi: u64,
    ) -> Result<(), SiftError> {
        let mut head = self.head.take().ok_or_else(|| SiftError::invariant("directory head is not locked"))?;
        with_cd_xlog_page(self.rel, false, head.buf as u32, |page| unsafe {
            let p = page.as_mut_ptr().cast::<c_char>();
            if let Some(cov) = coverage {
                sift_cddir_cov_page_append(
                    page,
                    entries,
                    cov,
                    prev,
                    (CFullTransactionId { value: lo }, CFullTransactionId { value: hi }),
                );
            } else {
                sift_cddir_page_append_batch(p, entries.as_ptr(), entries.len() as c_int, prev, lo, hi);
            }
            if cd_test_flag(c"legacy_delta_header") {
                set_dir_prefix(page, None);
                page_seal(page);
            }
        })?;
        head.buf = 0;
        Ok(())
    }
    pub(crate) fn alloc_meta(&self) -> u32 {
        unsafe { sift_fsm_alloc_meta_page(self.rel) }
    }
    pub(crate) fn reserve_gens(&self, count: u32) -> u64 {
        unsafe { sift_manifest_new_gen(self.rel.as_ptr(), count) }
    }
    pub(crate) fn lock_tail(&mut self) -> Result<(), SiftError> {
        self.tbuf = lock_tail_buf_rs(self.rel, self.tail_blk, self.pid)?;
        Ok(())
    }
    pub(crate) fn commit_tail(
        &mut self,
        blk: u32,
        xl: &CSiftXlCddirAppend,
        nh: &CSiftXlCddirNewHdr,
        entries: &[CSiftColDeltaDirEntry],
        coverage: &[CSiftCdCoverage],
    ) -> Result<(), SiftError> {
        let buf = cd_blk_new(self.rel, blk)?;
        unsafe {
            sift_cddir_xlog_append(
                self.rel.as_ptr().cast(),
                (buf, self.tbuf),
                xl,
                nh,
                entries.as_ptr().cast(),
                (coverage.as_ptr().cast(), coverage.len() as u32),
            );
            self.unlock_tail();
            sift_f2_pg_buf_unlock_release(buf);
        }
        Ok(())
    }
}
