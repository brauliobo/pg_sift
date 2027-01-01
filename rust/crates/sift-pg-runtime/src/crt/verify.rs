use super::{CFullTransactionId, INVALID_BLOCK_NUMBER, MAX_BLOCK_NUMBER, fxid_is_valid};
use crate::abi::consts::SIFT_SEG_VALRUN;
use crate::abi::consts::{FIRST_DATA_BLKNO, SIFT_LANES, SIFT_PT_SEGHEADER, SIFT_PT_WBUFDATA};
use crate::crt::host::io_meta::SnapInfo;
pub(crate) use crate::crt::host::io_meta::{
    DirView, ExtentVisit, palloc_extents, sift_r3_host_store_removable, sift_r3_host_verify_call_visit,
    sift_r3_host_verify_freelist_walk, sift_r3_host_verify_gate19, sift_r3_host_verify_hwm,
    sift_r3_host_verify_page_in_flight, sift_r3_host_verify_read_seg_extents, sift_r3_host_verify_read_wbuf_lanes,
    sift_r3_host_verify_rel_nblocks, sift_r3_host_verify_wbuf_next, snap_info,
};
use crate::f1::store::host::SIFT_METAPAGE_BLKNO;
use core::ffi::{CStr, c_char, c_void};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::write_error;
use sift_pg_base::pg::check_interrupts;
use std::collections::HashSet;
const SIFT_PT_DIRROOT: u16 = 10;
const SIFT_PT_DIRLEAF: u16 = 11;
pub use sift_abi::ffi::CSiftExtent as CExtent;
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CFreeExtent {
    pub start: u32,
    pub nblocks: u32,
    pub safexid: CFullTransactionId,
}
pub use sift_pg_base::abi::engine::CSegEntry;
pub type CExtentVisitFn = Option<unsafe extern "C" fn(*mut c_void, *const c_char, u64, u32, u64, bool)>;
struct BlockBitset {
    words: Vec<u64>,
}
impl BlockBitset {
    fn new() -> Self {
        Self { words: Vec::new() }
    }
    #[inline]
    fn contains(&self, b: u32) -> bool {
        let w = (b as usize) >> 6;
        if w >= self.words.len() {
            return false;
        }
        (self.words[w] & (1u64 << (b & 63))) != 0
    }
    #[inline]
    fn insert(&mut self, b: u32) {
        let w = (b as usize) >> 6;
        if w >= self.words.len() {
            self.words.resize(w + 1, 0);
        }
        self.words[w] |= 1u64 << (b & 63);
    }
    fn insert_range(&mut self, start: u32, n: u64) {
        if n == 0 {
            return;
        }
        let end = start as usize + n as usize - 1;
        let end_w = end >> 6;
        if end_w >= self.words.len() {
            self.words.resize(end_w + 1, 0);
        }
        for b in (start as usize)..=end {
            self.words[b >> 6] |= 1u64 << (b & 63);
        }
    }
    fn to_pg_bms(&self) -> Result<*mut c_void, SiftError> {
        let mut bms = core::ptr::null_mut();
        for (wi, &word) in self.words.iter().enumerate() {
            let mut w = word;
            while w != 0 {
                let bit = w.trailing_zeros();
                let b = (wi as u32) * 64 + bit;
                // SAFETY: the set is null or one that PostgreSQL made here.
                bms = unsafe { crate::crt::host::pg::sift_crt_pg_bms_add(bms, u64::from(b))? };
                w &= w - 1;
            }
        }
        Ok(bms.cast())
    }
}
struct BlockMap<'a> {
    index: &'a HostRel,
    hwm: u32,
    set: BlockBitset,
    visit: ExtentVisit,
    pending: bool,
    err: Option<SiftError>,
}
fn mark(m: &mut BlockMap<'_>, start: u32, n: u64, what: &CStr, gen_id: u64) -> Result<(), SiftError> {
    {
        let name = what.to_str().unwrap_or_default();
        check_interrupts()?;
        if n == 0 || u64::from(start) + n > u64::from(m.hwm) {
            return Err(SiftError::corrupt_index(format!(
                "The {name} of generation {gen_id} (blocks {start}+{n}) lies past the high-water mark {}.",
                m.hwm
            )));
        }
        for offset in 0..n {
            let b = start + offset as u32;
            if m.set.contains(b) {
                let msg = if gen_id == 0 {
                    format!("Block {b} is referenced twice ({name}).")
                } else {
                    format!("Block {b} is referenced twice ({name} of generation {gen_id}).")
                };
                return Err(SiftError::corrupt_index(msg));
            }
        }
        m.set.insert_range(start, n);
        sift_r3_host_verify_call_visit(m.visit, what, gen_id, start, n, m.pending)?;
        Ok(())
    }
}
unsafe extern "C" fn mark_freelist_cb(blk: u32, exts: *const CFreeExtent, n: u32, arg: *mut c_void) -> bool {
    unsafe {
        let m = &mut *arg.cast::<BlockMap<'_>>();
        if let Err(e) = mark(m, blk, 1, c"free list page", 0) {
            m.err = Some(e);
            return false;
        }
        for &fe in sift_pg_base::guard::opt_slice(exts, n as usize) {
            let mut pending = false;
            if fxid_is_valid(fe.safexid.value) {
                match sift_r3_host_store_removable(m.index, fe.safexid.value) {
                    Ok(rem) => pending = !rem,
                    Err(e) => {
                        m.err = Some(e);
                        return false;
                    }
                }
            }
            m.pending = pending;
            if let Err(e) = mark(m, fe.start, u64::from(fe.nblocks), c"free extent", 0) {
                m.err = Some(e);
                m.pending = false;
                return false;
            }
        }
        m.pending = false;
        true
    }
}
fn mark_immutable(m: &mut BlockMap<'_>, s: &CSegEntry) -> Result<(), SiftError> {
    mark(m, s.header_blk, 1, c"segment header", s.gen_id)?;
    let (extents, live_first, live_npages) = sift_r3_host_verify_read_seg_extents(m.index, s)?;
    for e in extents {
        mark(m, e.start, u64::from(e.nblocks), c"segment extent", s.gen_id)?;
    }
    if live_npages > 0 {
        mark(m, live_first, u64::from(live_npages), c"liveness run", s.gen_id)?;
    }
    Ok(())
}
fn mark_wbuf(m: &mut BlockMap<'_>, s: &CSegEntry) -> Result<(), SiftError> {
    mark(m, s.header_blk, 1, c"write buffer header", s.gen_id)?;
    let mut heads = [INVALID_BLOCK_NUMBER; SIFT_LANES];
    sift_r3_host_verify_read_wbuf_lanes(m.index, s, &mut heads)?;
    for &head in &heads {
        let mut blk = head;
        loop {
            if blk > MAX_BLOCK_NUMBER {
                break;
            }
            if blk >= m.hwm {
                m.hwm = sift_r3_host_verify_hwm(m.index)?;
            }
            mark(m, blk, 1, c"write buffer page", s.gen_id)?;
            blk = sift_r3_host_verify_wbuf_next(m.index, blk, s.gen_id)?;
        }
    }
    Ok(())
}
fn referenced_blocks(index: &HostRel, info: &SnapInfo<'_>, visit: ExtentVisit) -> Result<BlockBitset, SiftError> {
    let hwm = sift_r3_host_verify_hwm(index)?;
    let mut m = BlockMap { index, hwm, set: BlockBitset::new(), visit, pending: false, err: None };
    for s in info.segs {
        check_interrupts()?;
        if s.kind == SIFT_SEG_IMMUTABLE {
            mark_immutable(&mut m, s)?;
        } else {
            mark_wbuf(&mut m, s)?;
        }
    }
    m.hwm = sift_r3_host_verify_hwm(index)?;
    mark(&mut m, SIFT_METAPAGE_BLKNO, 2, c"metapage and directory", 0)?;
    for &page in info.chain {
        mark(&mut m, page, 1, c"directory chain page", 0)?;
    }
    // SAFETY: the callback gets the map it was given.
    unsafe { sift_r3_host_verify_freelist_walk(index, mark_freelist_cb, ((&raw mut m).cast::<c_void>()).cast())? };
    match m.err {
        Some(e) => Err(e),
        None => Ok(m.set),
    }
}
pub unsafe fn sift_rs_r3_store_immutable_extents(
    index: *mut HostRel,
    s: *const CSegEntry,
    out_nextents: *mut i32,
    out_ext: *mut *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let s = &*s;
        let copied = sift_r3_host_verify_read_seg_extents(&*index, s).and_then(|(mut extents, first, npages)| {
            extents.push(CExtent { start: s.header_blk, nblocks: 1 });
            if npages > 0 {
                extents.push(CExtent { start: first, nblocks: npages });
            }
            Ok((palloc_extents(&extents, 0)?, extents.len()))
        });
        match copied {
            Ok((copy, n)) => {
                *out_nextents = n as i32;
                *out_ext = copy;
                SiftStatus::Ok
            }
            Err(e) => write_error(err, &e),
        }
    }
}
pub(crate) unsafe fn sift_rs_r3_store_extent_map(
    index: *mut HostRel,
    visit: CExtentVisitFn,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C passes an open index, a function and its argument.
    unsafe {
        let index = &*index;
        let res = DirView::published(index)
            .and_then(|view| referenced_blocks(index, &view.info(), ExtentVisit { f: visit, arg }).map(|_| ()));
        match res {
            Ok(()) => SiftStatus::Ok,
            Err(e) => write_error(err, &e),
        }
    }
}
pub unsafe fn sift_rs_r3_store_segment_blocks_since(
    index: *mut HostRel,
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    before: *const c_void,
    out_bms: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let index = &*index;
        let hwm = match sift_r3_host_verify_hwm(index) {
            Ok(v) => v,
            Err(e) => return write_error(err, &e),
        };
        let (before, now) = (snap_info(&*before.cast()), snap_info(&*snap));
        let listed: HashSet<u64> = before.segs.iter().map(|s| s.gen_id).collect();
        let mut m = BlockMap {
            index,
            hwm,
            set: BlockBitset::new(),
            visit: ExtentVisit { f: None, arg: core::ptr::null_mut() },
            pending: false,
            err: None,
        };
        for s in now.segs {
            if !listed.contains(&s.gen_id) {
                let res = if s.kind == SIFT_SEG_IMMUTABLE { mark_immutable(&mut m, s) } else { mark_wbuf(&mut m, s) };
                if let Err(e) = res {
                    return write_error(err, &e);
                }
            }
        }
        match m.set.to_pg_bms() {
            Ok(bms) => {
                *out_bms = bms;
                SiftStatus::Ok
            }
            Err(e) => write_error(err, &e),
        }
    }
}
pub unsafe fn sift_rs_r3_store_orphans(
    index: *mut HostRel,
    seen: *mut *mut c_void,
    out_bms: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let index = &*index;
        match orphans(index) {
            Ok((view, set)) => match set.to_pg_bms() {
                Ok(bms) => {
                    let any = set.words.iter().any(|&w| w != 0);
                    if !seen.is_null() {
                        *seen = if any { view.into_raw().cast() } else { core::ptr::null_mut() };
                    }
                    *out_bms = bms;
                    SiftStatus::Ok
                }
                Err(e) => write_error(err, &e),
            },
            Err(e) => write_error(err, &e),
        }
    }
}
/// The blocks that no segment, directory or free list names and that no writer is filling.
fn orphans(index: &HostRel) -> Result<(DirView<'_>, BlockBitset), SiftError> {
    let view = DirView::copy(index)?;
    let mut set = BlockBitset::new();
    {
        let info = view.info();
        let referenced = referenced_blocks(index, &info, ExtentVisit { f: None, arg: core::ptr::null_mut() })?;
        let buffers: HashSet<u64> =
            info.segs.iter().filter(|s| s.kind != SIFT_SEG_IMMUTABLE).map(|s| s.gen_id).collect();
        for b in FIRST_DATA_BLKNO..info.hwm {
            check_interrupts()?;
            if referenced.contains(b) {
                continue;
            }
            let in_flight = match sift_r3_host_verify_page_in_flight(index, b)? {
                Some((SIFT_PT_DIRROOT | SIFT_PT_DIRLEAF, generation)) => generation > u64::from(info.version),
                Some((SIFT_PT_SEGHEADER..=SIFT_PT_WBUFDATA, generation)) => {
                    generation >= info.next_gen || buffers.contains(&generation)
                }
                _ => false,
            };
            if !in_flight {
                set.insert(b);
            }
        }
    }
    Ok((view, set))
}
pub unsafe fn sift_rs_r3_store_block_extents(
    set: *const c_void,
    out_n: *mut i32,
    out_ext: *mut *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut exts: Vec<CExtent> = Vec::new();
        for x in sift_pg_base::pg::ast::bms_iter(set.cast()) {
            let blk = x as u32;
            if let Some(last) = exts.last_mut()
                && last.start + last.nblocks == blk
            {
                last.nblocks += 1;
                continue;
            }
            exts.push(CExtent { start: blk, nblocks: 1 });
        }
        match palloc_extents(&exts, 1) {
            Ok(copy) => {
                *out_n = exts.len() as i32;
                *out_ext = copy;
                SiftStatus::Ok
            }
            Err(e) => write_error(err, &e),
        }
    }
}
pub(crate) unsafe fn sift_rs_r3_store_verify(index: *mut HostRel, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        match verify_store(&*index) {
            Ok(()) => SiftStatus::Ok,
            Err(e) => write_error(err, &e),
        }
    }
}
fn verify_store(index: &HostRel) -> Result<(), SiftError> {
    let view = DirView::published(index)?;
    sift_r3_host_verify_gate19()?;
    let nblocks = sift_r3_host_verify_rel_nblocks(index)?;
    let info = view.info();
    if nblocks < info.hwm {
        return Err(SiftError::corrupt_index(format!(
            "Relation has {nblocks} blocks, below the high-water mark {}.",
            info.hwm
        )));
    }
    let mut seen = HashSet::with_capacity(info.segs.len());
    for (i, s) in info.segs.iter().enumerate() {
        if s.kind < SIFT_SEG_IMMUTABLE || s.kind > SIFT_SEG_VALRUN || s.gen_id == 0 || s.gen_id >= info.next_gen {
            return Err(SiftError::corrupt_index(format!(
                "Directory entry {i} has kind {} generation {} (next {}).",
                s.kind, s.gen_id, info.next_gen
            )));
        }
        if !seen.insert(s.gen_id) {
            return Err(SiftError::corrupt_index(format!("Generation {} appears twice in the directory.", s.gen_id)));
        }
    }
    referenced_blocks(index, &info, ExtentVisit { f: None, arg: core::ptr::null_mut() }).map(|_| ())
}
