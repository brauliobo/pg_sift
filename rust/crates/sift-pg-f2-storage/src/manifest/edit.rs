//! Locked pages of a relation, and changes of them in one WAL record.

use super::page::Page;
use super::pg_io::{BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, CSiftXlog, GENERIC_XLOG_FULL_IMAGE, XLOG_PAGE_LIMIT};
use crate::manifest::core_f2_wrap::{
    sift_f2_pg_blk_new_try, sift_f2_pg_blk_read_try, sift_f2_pg_buf_blkno, sift_f2_pg_buf_page,
    sift_f2_pg_buf_unlock_release, sift_f2_pg_col_meta_lock_try, sift_f2_pg_xlog_abort, sift_f2_pg_xlog_register_try,
    sift_f2_pg_xlog_release_except, sift_f2_pg_xlog_start_try,
};
use core::ffi::c_int;
use core::{mem, ptr};
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BUFFER;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum Lock {
    Share = BUFFER_LOCK_SHARE,
    Exclusive = BUFFER_LOCK_EXCLUSIVE,
}

/// A pinned and locked page. Dropping it unlocks and unpins.
#[derive(Debug)]
pub struct PgBuf {
    buf: i32,
    page: *mut Page,
    lock: Lock,
}

impl PgBuf {
    pub fn read(rel: &HostRel, blk: u32, lock: Lock) -> Result<Self, SiftError> {
        let mut buf = INVALID_BUFFER;
        // SAFETY: `rel` is open, and both results are places of this function.
        let page = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
            sift_f2_pg_blk_read_try(rel.as_ptr(), blk, lock as c_int, &mut buf, output, eb)
        })?;
        Ok(Self { buf, page: page.cast(), lock })
    }

    /// A new page, zeroed and locked exclusively.
    pub fn new_blk(rel: &HostRel, blk: u32) -> Result<Self, SiftError> {
        // SAFETY: `rel` is open.
        let (buf, page) = sift_f2_pg_blk_new_try(rel, blk)?;
        Ok(Self { buf, page: page.cast(), lock: Lock::Exclusive })
    }

    /// The metapage of the index.
    pub fn lock_meta(rel: &HostRel, lock: Lock) -> Result<Self, SiftError> {
        let mut buf = INVALID_BUFFER;
        // SAFETY: `rel` is open, and both results are places of this function.
        let page = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
            sift_f2_pg_col_meta_lock_try(rel.as_ptr(), lock as c_int, &mut buf, output, eb)
        })?;
        Ok(Self { buf, page: page.cast(), lock })
    }

    /// # Safety
    /// This backend pinned and locked `buf` exclusively, and hands both over.
    pub unsafe fn from_raw(buf: i32) -> Self {
        // SAFETY: the caller holds the pin.
        Self { buf, page: unsafe { sift_f2_pg_buf_page(buf) }.cast(), lock: Lock::Exclusive }
    }

    /// The buffer number. The caller now has the lock and the pin.
    pub fn into_raw(self) -> i32 {
        mem::ManuallyDrop::new(self).buf
    }

    pub const fn raw(&self) -> i32 {
        self.buf
    }

    pub const fn page(&self) -> &Page {
        // SAFETY: the pin keeps the page in place, and the lock keeps writers out.
        unsafe { &*self.page }
    }

    /// The page, for a change that is logged otherwise than by a [`PgXlog`].
    pub(crate) fn page_mut(&mut self) -> Result<&mut Page, SiftError> {
        if self.lock != Lock::Exclusive {
            return Err(SiftError::invariant("A page needs an exclusive lock to change."));
        }
        // SAFETY: the pin keeps the page in place, and the lock keeps everyone else out.
        Ok(unsafe { &mut *self.page })
    }

    pub fn block(&self) -> u32 {
        // SAFETY: the buffer is pinned.
        unsafe { sift_f2_pg_buf_blkno(self.buf) }
    }
}

impl Drop for PgBuf {
    fn drop(&mut self) {
        // SAFETY: this value owns the lock and the pin.
        unsafe { sift_f2_pg_buf_unlock_release(self.buf) };
    }
}

/// A page of a [`PgXlog`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PageSlot(usize);

/// A change of up to [`XLOG_PAGE_LIMIT`] pages in one generic WAL record. Dropping it gives the change up.
#[derive(Debug)]
pub struct PgXlog<'b> {
    raw: CSiftXlog,
    kept: Option<&'b mut PgBuf>,
}

impl<'b> PgXlog<'b> {
    pub fn start(rel: &HostRel) -> Result<Self, SiftError> {
        Self::open(rel, None)
    }

    /// The change can include `kept`, which stays locked behind it.
    pub fn start_keeping(rel: &HostRel, kept: &'b mut PgBuf) -> Result<Self, SiftError> {
        Self::open(rel, Some(kept))
    }

    fn open(rel: &HostRel, kept: Option<&'b mut PgBuf>) -> Result<Self, SiftError> {
        let mut raw = CSiftXlog::default();
        // SAFETY: `rel` is open.
        unsafe { sift_f2_pg_xlog_start_try(rel.as_ptr(), &mut raw) }?;
        Ok(Self { raw, kept })
    }

    fn add(&mut self, buf: i32, lock: Lock, flags: c_int) -> Result<PageSlot, SiftError> {
        if lock != Lock::Exclusive {
            return Err(SiftError::invariant("A page needs an exclusive lock to change."));
        }
        if self.is_full() && self.slot_of(buf).is_none() {
            return Err(SiftError::invariant(format!("A WAL record holds at most {XLOG_PAGE_LIMIT} pages.")));
        }
        // SAFETY: the record is open and the buffer is locked. A buffer that is already in it keeps its page.
        unsafe { sift_f2_pg_xlog_register_try(&mut self.raw, buf, flags, ptr::null_mut()) }?;
        self.slot_of(buf).ok_or_else(|| SiftError::invariant("The WAL record lost a page."))
    }

    fn slot_of(&self, buf: i32) -> Option<PageSlot> {
        self.raw.buf[..self.len()].iter().position(|&held| held == buf).map(PageSlot)
    }

    /// Takes an exclusively locked page into the change.
    pub fn register(&mut self, buf: PgBuf) -> Result<PageSlot, SiftError> {
        let slot = self.add(buf.buf, buf.lock, 0)?;
        let _ = buf.into_raw();
        Ok(slot)
    }

    /// As [`register`](Self::register), for a page whose old content does not matter.
    pub fn register_new(&mut self, buf: PgBuf) -> Result<PageSlot, SiftError> {
        let slot = self.add(buf.buf, buf.lock, GENERIC_XLOG_FULL_IMAGE)?;
        let _ = buf.into_raw();
        Ok(slot)
    }

    /// Takes the kept page into the change.
    pub fn register_kept(&mut self) -> Result<PageSlot, SiftError> {
        self.add_kept(0)
    }

    /// As [`register_kept`](Self::register_kept), for a page whose old content does not matter.
    pub fn register_kept_new(&mut self) -> Result<PageSlot, SiftError> {
        self.add_kept(GENERIC_XLOG_FULL_IMAGE)
    }

    fn add_kept(&mut self, flags: c_int) -> Result<PageSlot, SiftError> {
        let kept = self.kept.as_deref().map(|kept| (kept.buf, kept.lock));
        let (buf, lock) = kept.ok_or_else(|| SiftError::invariant("The WAL record keeps no page."))?;
        self.add(buf, lock, flags)
    }

    /// The kept page as it was before the change.
    pub fn kept(&self) -> Result<&Page, SiftError> {
        self.kept.as_deref().map(PgBuf::page).ok_or_else(|| SiftError::invariant("The WAL record keeps no page."))
    }

    /// Reads and locks the page for a change, unless the change has it already.
    pub fn change(&mut self, rel: &HostRel, blk: u32) -> Result<PageSlot, SiftError> {
        match self.find(blk) {
            Some(slot) => Ok(slot),
            None => self.register(PgBuf::read(rel, blk, Lock::Exclusive)?),
        }
    }

    pub fn find(&self, blk: u32) -> Option<PageSlot> {
        // SAFETY: every page of the change is pinned.
        self.raw.buf[..self.len()].iter().position(|&buf| unsafe { sift_f2_pg_buf_blkno(buf) } == blk).map(PageSlot)
    }

    pub fn len(&self) -> usize {
        self.raw.n as usize
    }

    pub fn is_empty(&self) -> bool {
        self.raw.n == 0
    }

    pub fn is_full(&self) -> bool {
        self.raw.n == XLOG_PAGE_LIMIT
    }

    fn image(&self, slot: PageSlot) -> *mut Page {
        self.raw.page[..self.len()][slot.0].cast()
    }

    pub fn page(&self, slot: PageSlot) -> &Page {
        // SAFETY: `slot` names a page of this change, whose image only the change reaches.
        unsafe { &*self.image(slot) }
    }

    pub fn page_mut(&mut self, slot: PageSlot) -> &mut Page {
        // SAFETY: as for `page`.
        unsafe { &mut *self.image(slot) }
    }

    /// Several pages of the change at once.
    pub fn pages_mut<const N: usize>(&mut self, slots: [PageSlot; N]) -> Result<[&mut Page; N], SiftError> {
        if (1..N).any(|at| slots[..at].contains(&slots[at])) {
            return Err(SiftError::invariant("A change takes one page twice."));
        }
        let images = slots.map(|slot| self.image(slot));
        // SAFETY: as for `page`; the images are apart, since the slots are and the record holds a buffer once.
        Ok(images.map(|image| unsafe { &mut *image }))
    }

    fn release(&mut self) {
        sift_f2_pg_xlog_release_except(&mut self.raw, self.kept.as_deref().map_or(INVALID_BUFFER, |kept| kept.buf));
    }

    pub fn finish(mut self) -> Result<(), SiftError> {
        crate::manifest::rt::io_meta::finish_xlog(&mut self.raw)?;
        self.release();
        Ok(())
    }

    /// Gives the change up.
    pub fn abort(self) {}
}

impl Drop for PgXlog<'_> {
    fn drop(&mut self) {
        if !self.raw.state.is_null() || self.raw.n > 0 {
            sift_f2_pg_xlog_abort(&mut self.raw);
            self.release();
        }
    }
}

/// Changes the metapage of the index in a WAL record of its own.
pub fn edit_index_meta(
    rel: &HostRel,
    meta: PgBuf,
    change: impl FnOnce(&mut SiftColMetaPageData),
) -> Result<(), SiftError> {
    let mut x = PgXlog::start(rel)?;
    let meta = x.register(meta)?;
    x.page_mut(meta).edit_index_meta(change);
    x.finish()
}
