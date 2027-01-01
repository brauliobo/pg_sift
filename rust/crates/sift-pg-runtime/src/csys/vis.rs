//! Which rows of a heap a snapshot sees, from the visibility map where it can answer.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostRel, HostSlot, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice, write_error};
use sift_pg_base::host_result;
use sift_shm::vis::{
    VIS_RANGE_MAP_PAGES, VisPageCache, VmPass, mask_past_heap, set_bit_range, vm_bytes_to_pagemask, vm_slice_allvisible,
};
pub const VM_MAPSIZE: usize = 8192 - 24;
pub const VM_MAP_WORDS: usize = VM_MAPSIZE / 8;
pub use crate::common::SIFT_SB_SHIFT;
pub const VM_BYTES_PER_SB: usize = SIFT_SB_PAGES / 4;
const VM_MEMO_MAX: usize = 4;
#[derive(Copy, Clone, Default)]
struct VmMemoEntry {
    relid: u32,
    nblocks: u32,
    visible: u32,
    clean: u32,
}
struct VmMemo {
    entries: [VmMemoEntry; VM_MEMO_MAX],
    len: usize,
    on: bool,
}
impl VmMemo {
    const fn new() -> Self {
        Self { entries: [VmMemoEntry { relid: 0, nblocks: 0, visible: 0, clean: 0 }; VM_MEMO_MAX], len: 0, on: false }
    }
}
sift_pg_base::pg_backend_local! {
    static VM_MEMO: RefCell<VmMemo> = const { RefCell::new(VmMemo::new()) };
}
pub use sift_pg_base::abi::engine::{CSiftVis, SiftVisNextFn};
pub type SiftTidTestFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;
pub use crate::abi::consts::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
use crate::crt::host::pg_syms::sift_tbl_is_table;
use crate::crt::vis_dsm::{self as host};

pub type RowMask = [u64; SIFT_OFFMASK_WORDS];

/// A buffer that stays pinned until the value is dropped.
struct VisBufPin(i32);

impl VisBufPin {
    fn new(buffer: i32) -> Option<Self> {
        (buffer != INVALID_BUFFER).then(|| Self(buffer))
    }

    fn into_buffer(self) -> i32 {
        core::mem::ManuallyDrop::new(self).0
    }
}

impl Drop for VisBufPin {
    fn drop(&mut self) {
        host::vis_host_release_buf(self.0);
    }
}

fn let_go(buffer: &mut i32) {
    drop(VisBufPin::new(core::mem::replace(buffer, INVALID_BUFFER)));
}

fn keep_visible(rows: &mut RowMask, visible: &[u64]) -> c_int {
    rows.iter_mut().zip(visible).for_each(|(rows, visible)| *rows &= visible);
    rows.iter().map(|rows| rows.count_ones() as c_int).sum()
}

pub extern "C" fn sift_vis_scope(on: bool) {
    VM_MEMO.with_borrow_mut(|memo| (memo.on, memo.len) = (on, 0));
}

/// The page `mapblk` of the visibility map, pinned.
///
/// # Safety
/// `heap` must be an open relation whose map has the page.
unsafe fn map_page<'a>(heap: &HostRel, mapblk: u32) -> Result<(i32, &'a [u8]), SiftError> {
    let (mut buffer, mut contents) = (INVALID_BUFFER, ptr::null());
    // SAFETY: as the caller promises; the contents stay while the buffer is pinned.
    unsafe {
        host_result!(host::sift_vis_host_read_vm_buf(heap.as_ptr(), mapblk, &mut buffer, &mut contents))?;
        Ok((buffer, opt_slice(contents, VM_MAPSIZE)))
    }
}

/// How many of the first `nblocks` pages are all visible, and in how many groups of pages all are.
///
/// # Safety
/// `heap` must be an open relation.
pub unsafe fn count(heap: *mut HostRel, nblocks: u32) -> Result<(u32, u32), SiftError> {
    #[repr(align(8))]
    struct NoMap([u8; VM_MAPSIZE]);
    static NO_MAP: NoMap = NoMap([0; VM_MAPSIZE]);
    // SAFETY: as the caller promises.
    let relid = unsafe { host::sift_vis_host_relid(heap) };
    let known = VM_MEMO.with_borrow(|memo| {
        let entries = memo.entries.iter().take(memo.len).filter(|_| memo.on);
        entries.clone().find(|e| e.relid == relid && e.nblocks == nblocks).map(|e| (e.visible, e.clean))
    });
    if let Some(known) = known {
        return Ok(known);
    }
    // SAFETY: as the caller promises.
    let map_pages = host_out(0, |out, eb| unsafe { host::sift_vis_host_vm_nblocks(heap, out, eb) })?;
    let nbytes = (nblocks as usize).div_ceil(4);
    let mut pass = VmPass::new();
    for (mapblk, from) in (0..nbytes).step_by(VM_MAPSIZE).enumerate() {
        // SAFETY: as the caller promises, and the map has the page.
        let page = if (mapblk as u32) < map_pages { Some(unsafe { map_page(&*heap, mapblk as u32) }?) } else { None };
        let (_pin, bytes) = page.map_or((None, &NO_MAP.0[..]), |(buffer, bytes)| (VisBufPin::new(buffer), bytes));
        let bytes = &bytes[..(nbytes - from).min(VM_MAPSIZE)];
        let is_last = from + bytes.len() == nbytes;
        let whole = if is_last { (bytes.len() - 1) / 8 } else { VM_MAP_WORDS };
        // SAFETY: every bit pattern is a word, and the contents of a page are aligned to 8 bytes.
        let (before, words, _) = unsafe { bytes[..whole * 8].align_to::<u64>() };
        debug_assert!(before.is_empty());
        pass.run_words(words);
        if is_last {
            pass.finish_tail_word(&bytes[whole * 8..], nblocks - ((from + whole * 8) * 4) as u32);
        }
    }
    pass.finish();
    let (visible, clean) = (pass.visible, pass.clean);
    VM_MEMO.with_borrow_mut(|memo| {
        if memo.on && memo.len < VM_MEMO_MAX {
            memo.entries[memo.len] = VmMemoEntry { relid, nblocks, visible, clean };
            memo.len += 1;
        }
    });
    Ok((visible, clean))
}

/// Keeps the rows of a page that `test` accepts, and returns how many.
///
/// # Safety
/// `test` must accept `arg`.
pub unsafe fn filter_mask(
    blk: u32,
    rows: &mut RowMask,
    test: SiftTidTestFn,
    arg: *mut c_void,
) -> Result<c_int, SiftError> {
    let mut left = 0;
    for (i, word) in rows.iter_mut().enumerate() {
        let candidates = *word;
        for bit in (0..64).filter(|bit| candidates >> bit & 1 != 0) {
            let offset = i as u16 * 64 + bit as u16 + 1;
            // SAFETY: as the caller promises.
            if host_out(false, |out, eb| unsafe { host::sift_vis_host_tid_test(blk, offset, test, arg, out, eb) })? {
                left += 1;
            } else {
                *word &= !(1 << bit);
            }
        }
    }
    Ok(left)
}

/// Starts to look at `heap` with `snapshot`. `index` is null or an index with a directory of `dir_version`; the
/// map does not count any more once that directory has moved.
///
/// # Safety
/// `v` must be writable, and the relations and the snapshot must stay valid until [`Visibility::end`].
pub unsafe fn begin(
    v: *mut CSiftVis,
    heap: *mut HostRel,
    snapshot: *mut HostSnap,
    index: *mut HostRel,
    dir_version: u32,
) -> Result<(), SiftError> {
    // SAFETY: as the caller promises. All zero is a valid record.
    unsafe {
        sift_pg_base::zero::zero_slice(v, 1);
        let v = &mut *v;
        let mut fetch = ptr::null_mut();
        host_result!(host::sift_vis_host_begin(
            heap,
            snapshot,
            &mut v.use_vm,
            &mut v.mcxt,
            &mut fetch,
            &mut v.heap_nblocks,
            &mut v.vm_nblocks
        ))?;
        (v.heap, v.snapshot, v.index, v.dir_version, v.fetch) = (heap, snapshot, index, dir_version, fetch);
        (v.vmbuf, v.dirbuf) = (INVALID_BUFFER, INVALID_BUFFER);
    }
    Ok(())
}

/// A record that [`begin`] has filled. What it points to is valid, and this is its only user.
#[derive(Debug)]
pub struct Visibility<'a>(&'a mut CSiftVis);

impl<'a> Visibility<'a> {
    /// # Safety
    /// `v` must be null or point to a record that [`begin`] filled and that nobody else uses for `'a`. Its relations
    /// and its snapshot must still be valid, and only this module may have changed it.
    pub unsafe fn of(v: *mut CSiftVis) -> Option<Self> {
        // SAFETY: as the caller promises.
        unsafe { v.as_mut() }.map(Self)
    }

    pub fn heap(&self) -> *mut HostRel {
        self.0.heap
    }

    fn is_table(&self) -> bool {
        // SAFETY: the heap is open.
        unsafe { sift_tbl_is_table(self.0.heap) }
    }

    fn cache(&mut self) -> Option<&mut VisPageCache> {
        // SAFETY: `make_cache` made it for this record, which is borrowed.
        unsafe { self.0.pagevis.cast::<VisPageCache>().as_mut() }
    }

    fn make_cache(&mut self) -> Result<&mut VisPageCache, SiftError> {
        if self.0.pagevis.is_null() {
            // SAFETY: the memory context lives longer than the record.
            let (cache, _owned) = unsafe { sift_pg_base::pg::mcxt::pg_own_box(self.0.mcxt, VisPageCache::default()) }?;
            self.0.pagevis = cache.cast();
        }
        self.cache().ok_or_else(|| SiftError::invariant("the cache of visible rows has no memory"))
    }

    pub fn end(&mut self) -> Result<(), SiftError> {
        let_go(&mut self.0.vmbuf);
        let_go(&mut self.0.dirbuf);
        let fetch = core::mem::replace(&mut self.0.fetch, ptr::null_mut());
        if !fetch.is_null() {
            // SAFETY: `begin` made it, and the record has forgotten it.
            unsafe {
                host_result!(host::sift_vis_host_fetch_reset(fetch))?;
                host_result!(host::sift_vis_host_fetch_end(fetch))?;
            }
        }
        Ok(())
    }

    fn map(&mut self, mapblk: u32) -> Result<Option<&[u8]>, SiftError> {
        if mapblk >= self.0.vm_nblocks {
            return Ok(None);
        }
        // SAFETY: the heap is open, and the buffer stays pinned while the record is borrowed.
        unsafe {
            if self.0.vmbuf != INVALID_BUFFER && host::sift_vis_host_buf_block_num(self.0.vmbuf) == mapblk {
                return Ok(Some(opt_slice(host::sift_vis_host_buf_contents(self.0.vmbuf), VM_MAPSIZE)));
            }
            let_go(&mut self.0.vmbuf);
            let (buffer, bytes) = map_page(&*self.0.heap, mapblk)?;
            self.0.vmbuf = buffer;
            Ok(Some(bytes))
        }
    }

    fn directory_is_current(&mut self) -> Result<bool, SiftError> {
        let v = &mut *self.0;
        if !v.index.is_null() && !v.dir_moved {
            // SAFETY: the index is open.
            unsafe {
                host_result!(host::sift_vis_host_dir_check(v.index, &mut v.dirbuf, v.dir_version, &mut v.dir_moved))
            }?;
        }
        Ok(!v.dir_moved)
    }

    /// The pages of the superblock `sb` that are all visible.
    pub fn superblock(&mut self, sb: u32, pages: &mut [u64; SIFT_PAGEMASK_WORDS]) -> Result<(), SiftError> {
        pages.fill(0);
        if !self.0.use_vm {
            return Ok(());
        }
        // SAFETY: waits for a test on the backend thread.
        unsafe { host_result!(host::vis_host_test_pause()) }?;
        let mut bytes = [0u8; SIFT_PAGEMASK_WORDS * 16];
        let first = u64::from(sb) * VM_BYTES_PER_SB as u64;
        let (mapblk, from) = ((first / VM_MAPSIZE as u64) as u32, (first % VM_MAPSIZE as u64) as usize);
        let (head, tail) = bytes[..VM_BYTES_PER_SB].split_at_mut(VM_BYTES_PER_SB.min(VM_MAPSIZE - from));
        if let Some(map) = self.map(mapblk)? {
            head.copy_from_slice(&map[from..from + head.len()]);
        }
        if !tail.is_empty()
            && let Some(map) = self.map(mapblk + 1)?
        {
            tail.copy_from_slice(&map[..tail.len()]);
        }
        vm_bytes_to_pagemask(&bytes, pages);
        mask_past_heap(self.0.heap_nblocks, u64::from(sb) * SIFT_SB_PAGES as u64, pages);
        self.only_if_current(pages)
    }

    /// Clears the answer when the directory of the index has moved meanwhile.
    fn only_if_current(&mut self, answer: &mut [u64]) -> Result<(), SiftError> {
        if answer.iter().any(|&word| word != 0) && !self.directory_is_current()? {
            answer.fill(0);
        }
        Ok(())
    }

    /// Whether the map says that all pages from `lo` to `hi` are visible.
    pub fn is_range_visible(&mut self, lo: u32, hi: u32) -> Result<bool, SiftError> {
        const PAGES: u64 = VM_MAPSIZE as u64 * 4;
        if !self.0.use_vm || lo > hi || hi >= self.0.heap_nblocks {
            return Ok(false);
        }
        let (from, to) = (u64::from(lo), u64::from(hi) + 1);
        let (first, last) = (from / PAGES, (to - 1) / PAGES);
        if last - first >= VIS_RANGE_MAP_PAGES {
            return Ok(false);
        }
        for mapblk in first..=last {
            let start = mapblk * PAGES;
            let Some(map) = self.map(mapblk as u32)? else { return Ok(false) };
            if !vm_slice_allvisible(map, from.max(start) - start, to.min(start + PAGES) - start) {
                return Ok(false);
            }
        }
        self.directory_is_current()
    }

    /// Sets the bit of each of the sorted `blocks` that is all visible.
    pub fn visible_blocks(&mut self, blocks: &[u32], bits: &mut [u64]) -> Result<(), SiftError> {
        bits.fill(0);
        if !self.0.use_vm || blocks.is_empty() {
            return Ok(());
        }
        // SAFETY: waits for a test on the backend thread.
        unsafe { host_result!(host::vis_host_test_pause()) }?;
        let nblocks = self.0.heap_nblocks;
        let map_of = |blk: u32| blk / 4 / VM_MAPSIZE as u32;
        let mut at = 0;
        for same_map in blocks.chunk_by(|&a, &b| map_of(a) == map_of(b)) {
            let map = self.map(map_of(same_map[0]))?;
            for run in same_map.chunk_by(|a, b| a == b) {
                let (blk, next) = (run[0], at + run.len());
                let is_visible = |map: &[u8]| map[blk as usize / 4 % VM_MAPSIZE] >> (blk % 4 * 2) & 1 != 0;
                if blk < nblocks && map.is_some_and(is_visible) {
                    set_bit_range(bits, at as u32, next as u32);
                }
                at = next;
            }
        }
        self.only_if_current(bits)
    }

    /// Whether the heap has the page, also when it has grown meanwhile.
    fn has_page(&mut self, blk: u32) -> Result<bool, SiftError> {
        if blk >= self.0.heap_nblocks {
            let heap = self.0.heap;
            // SAFETY: the heap is open.
            self.0.heap_nblocks = host_out(0, |out, eb| unsafe { host::sift_vis_host_nblocks(heap, out, eb) })?;
        }
        Ok(blk < self.0.heap_nblocks)
    }

    /// The next page that the stream has to read, and its number in the order of the pages offered.
    fn next_page(&mut self) -> Result<Option<(u32, u64)>, SiftError> {
        let Some(next) = self.0.next else { return Ok(None) };
        let arg = self.0.next_arg;
        loop {
            let no_page = INVALID_BLOCK_NUMBER;
            // SAFETY: `stream` got the function together with its argument.
            let blk = host_out(no_page, |out, eb| unsafe { host::sift_vis_host_call_next(next, arg, out, eb) })?;
            if blk == no_page {
                return Ok(None);
            }
            self.0.stream_offered += 1;
            let number = self.0.stream_offered;
            if self.cache().is_some_and(|cache| cache.stream_try_skip(blk, number)) {
                continue;
            }
            if self.has_page(blk)? {
                return Ok(Some((blk, number)));
            }
        }
    }

    /// Reads ahead the pages that `next` names, in the order in which [`filter_page`](Self::filter_page) will ask
    /// for them. `whole` tells that it will ask for most rows of a page.
    ///
    /// # Safety
    /// `next` must accept `arg`, and `arg` and the record must stay in place until [`end_stream`](Self::end_stream).
    pub unsafe fn stream(&mut self, next: SiftVisNextFn, arg: *mut c_void, whole: bool) -> Result<(), SiftError> {
        if !self.0.stream.is_null() || self.is_table() {
            return Ok(());
        }
        let v = &mut *self.0;
        (v.next, v.next_arg, v.whole) = (Some(next), arg, whole);
        (v.stream_offered, v.stream_consumed, v.stream_eof) = (0, 0, false);
        let v = &raw mut *v;
        // SAFETY: as the caller promises.
        self.0.stream = host_out(ptr::null_mut(), |out, eb| unsafe { host::sift_vis_host_stream_begin(v, out, eb) })?;
        Ok(())
    }

    pub fn end_stream(&mut self) {
        let stream = core::mem::replace(&mut self.0.stream, ptr::null_mut());
        if stream.is_null() {
            return;
        }
        let_go(&mut self.0.stream_buffer);
        // SAFETY: `stream` made it, and the record has forgotten it.
        unsafe { host::vis_host_stream_end(stream) };
        if let Some(cache) = self.cache() {
            cache.unpin_all();
        }
    }

    /// The page that the stream has read for the next call of [`filter_page`](Self::filter_page), if it did.
    fn take_streamed(&mut self) -> Result<Option<VisBufPin>, SiftError> {
        let v = &mut *self.0;
        if v.stream.is_null() {
            return Ok(None);
        }
        v.stream_consumed += 1;
        if v.stream_buffer == INVALID_BUFFER && !v.stream_eof {
            let (mut buffer, mut number) = (INVALID_BUFFER, 0);
            let stream = v.stream;
            // SAFETY: the stream is open. It calls back for the next page, which uses the record through `v`.
            unsafe { host_result!(host::sift_vis_host_stream_next_buf(stream, &mut buffer, &mut number)) }?;
            v.stream_buffer = buffer;
            v.stream_eof = buffer == INVALID_BUFFER;
            v.stream_buffer_seq = if v.stream_eof { v.stream_buffer_seq } else { number };
        }
        if v.stream_eof || v.stream_buffer_seq != v.stream_consumed {
            return Ok(None);
        }
        Ok(VisBufPin::new(core::mem::replace(&mut v.stream_buffer, INVALID_BUFFER)))
    }

    /// Keeps the rows of the page `blk` that the snapshot sees, and returns how many.
    pub fn filter_page(&mut self, blk: u32, rows: &mut RowMask) -> Result<c_int, SiftError> {
        let streamed = self.take_streamed()?;
        if !self.has_page(blk)? {
            rows.fill(0);
            return Ok(0);
        }
        if self.is_table() {
            let (fetch, snapshot, rows) = (self.0.fetch, self.0.snapshot, rows.as_mut_ptr());
            // SAFETY: the record has the fetch state and the snapshot, and the mask has its full length.
            return host_out(0, |out, eb| unsafe {
                host::sift_vis_host_table_filter_page(fetch, snapshot, blk, rows, out, eb)
            });
        }
        let mut whole = None;
        if host::vis_host_page_cache_enabled() {
            let (consumed, wants_whole) = (self.0.stream_consumed, self.0.whole);
            let cache = self.make_cache()?;
            if let Some((slot, found)) = cache.get_or_insert(blk) {
                if cache.is_full(slot) {
                    if cache.last_skip(slot) != 0 && cache.last_skip(slot) == consumed {
                        cache.unpin_slot(slot);
                    }
                    return Ok(keep_visible(rows, cache.vis_words(slot)));
                }
                whole = (found || wants_whole).then_some(slot);
            }
        }
        let (mut visible, mask) = ([0; SIFT_OFFMASK_WORDS], rows.as_mut_ptr());
        let (v, buffer) = (&raw mut *self.0, streamed.map_or(INVALID_BUFFER, VisBufPin::into_buffer));
        // SAFETY: the record is valid, both masks have their full length, and the call gives the buffer back.
        let left = host_out(0, |out, eb| unsafe {
            host::sift_vis_host_heap_filter_page(v, blk, buffer, whole.is_some(), visible.as_mut_ptr(), mask, out, eb)
        })?;
        let (Some(slot), Some(cache)) = (whole, self.cache()) else { return Ok(left) };
        cache.set_full_mask(slot, &visible);
        Ok(keep_visible(rows, &visible))
    }

    /// Whether the snapshot sees the row at `tid`, which then is in `slot`.
    ///
    /// # Safety
    /// `tid` must point to a row pointer, and `slot` to a slot for rows of the heap.
    pub unsafe fn fetch(&mut self, tid: *mut c_void, slot: *mut HostSlot) -> Result<bool, SiftError> {
        self.0.heap_checks += 1;
        let (fetch, snapshot) = (self.0.fetch, self.0.snapshot);
        // SAFETY: as the caller promises.
        host_out(false, |out, eb| unsafe {
            host::sift_vis_host_fetch_tuple(fetch, tid.cast(), snapshot, slot, out, eb)
        })
    }
}

/// The callback of the read stream.
///
/// # Safety
/// `v` must be the record that began the stream, and the other pointers must be writable.
pub unsafe extern "C" fn sift_rs_vis_stream_next(
    v: *mut CSiftVis,
    out_blk: *mut u32,
    out_seq: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: as the caller promises.
    unsafe {
        *out_blk = INVALID_BLOCK_NUMBER;
        let next = Visibility::of(v).map_or(Ok(None), |mut v| v.next_page());
        match next {
            Ok(Some((blk, number))) => (*out_blk, *out_seq) = (blk, number),
            Ok(None) => (),
            Err(error) => return write_error(err, &error),
        }
    }
    SiftStatus::Ok
}
