use super::{CFullTransactionId, INVALID_BLOCK_NUMBER, MAX_BLOCK_NUMBER, fxid_is_valid, sift_r3_host_check_interrupts};
use crate::abi::consts::SIFT_SEG_VALRUN;
use crate::abi::consts::{FIRST_DATA_BLKNO, SIFT_LANES, SIFT_PT_SEGHEADER, SIFT_PT_WBUFDATA};
pub(crate) use crate::crt::host::cache_prog::sift_r3_host_pfree;
pub(crate) use crate::crt::host::io_meta::{
    sift_r3_host_bms_add, sift_r3_host_bms_next, sift_r3_host_palloc, sift_r3_host_repalloc,
    sift_r3_host_store_removable, sift_r3_host_verify_call_visit, sift_r3_host_verify_dir_free,
    sift_r3_host_verify_dir_read, sift_r3_host_verify_freelist_walk, sift_r3_host_verify_gate19,
    sift_r3_host_verify_hwm, sift_r3_host_verify_page_in_flight, sift_r3_host_verify_read_seg_extents,
    sift_r3_host_verify_read_view, sift_r3_host_verify_read_wbuf_lanes, sift_r3_host_verify_rel_nblocks,
    sift_r3_host_verify_release_view, sift_r3_host_verify_snap_info, sift_r3_host_verify_wbuf_next,
};
use crate::f1::store::host::SIFT_METAPAGE_BLKNO;
use core::ffi::{c_char, c_void};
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
                unsafe { sift_r3_host_bms_add(&mut bms, b)? };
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
    visit: CExtentVisitFn,
    visit_arg: *mut c_void,
    pending: bool,
    err: Option<SiftError>,
}
fn mark(m: &mut BlockMap<'_>, start: u32, n: u64, what: &str, what_c: &[u8], gen_id: u64) -> Result<(), SiftError> {
    unsafe {
        check_interrupts()?;
        if n == 0 || u64::from(start) + n > u64::from(m.hwm) {
            return Err(SiftError::corrupt_index(format!(
                "The {what} of generation {gen_id} (blocks {start}+{n}) lies past the high-water mark {}.",
                m.hwm
            )));
        }
        for offset in 0..n {
            let b = start + offset as u32;
            if m.set.contains(b) {
                let msg = if gen_id == 0 {
                    format!("Block {b} is referenced twice ({what}).")
                } else {
                    format!("Block {b} is referenced twice ({what} of generation {gen_id}).")
                };
                return Err(SiftError::corrupt_index(msg));
            }
        }
        m.set.insert_range(start, n);
        if let Some(vfn) = m.visit {
            sift_r3_host_verify_call_visit(
                Some(vfn),
                m.visit_arg.cast(),
                what_c.as_ptr().cast::<c_char>(),
                gen_id,
                start,
                n,
                m.pending,
            )?;
        }
        Ok(())
    }
}
unsafe extern "C" fn mark_freelist_cb(blk: u32, exts: *const CFreeExtent, n: u32, arg: *mut c_void) -> bool {
    unsafe {
        let m = &mut *arg.cast::<BlockMap<'_>>();
        if let Err(e) = mark(m, blk, 1, "free list page", b"free list page\0", 0) {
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
            if let Err(e) = mark(m, fe.start, u64::from(fe.nblocks), "free extent", b"free extent\0", 0) {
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
    unsafe {
        mark(m, s.header_blk, 1, "segment header", b"segment header\0", s.gen_id)?;
        let (ext, n, live_first, live_npages) = sift_r3_host_verify_read_seg_extents(m.index, s)?;
        let res = (|| -> Result<(), SiftError> {
            for &e in sift_pg_base::guard::opt_slice(ext, n as usize) {
                mark(m, e.start, u64::from(e.nblocks), "segment extent", b"segment extent\0", s.gen_id)?;
            }
            if live_npages > 0 {
                mark(m, live_first, u64::from(live_npages), "liveness run", b"liveness run\0", s.gen_id)?;
            }
            Ok(())
        })();
        if !ext.is_null() {
            sift_r3_host_pfree(ext.cast());
        }
        res
    }
}
fn mark_wbuf(m: &mut BlockMap<'_>, s: &CSegEntry) -> Result<(), SiftError> {
    mark(m, s.header_blk, 1, "write buffer header", b"write buffer header\0", s.gen_id)?;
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
            mark(m, blk, 1, "write buffer page", b"write buffer page\0", s.gen_id)?;
            blk = sift_r3_host_verify_wbuf_next(m.index, blk, s.gen_id)?;
        }
    }
    Ok(())
}
fn referenced_blocks(
    index: &HostRel,
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    visit: CExtentVisitFn,
    arg: *mut c_void,
) -> Result<BlockBitset, SiftError> {
    unsafe {
        let hwm = sift_r3_host_verify_hwm(index)?;
        let info = sift_r3_host_verify_snap_info(snap);
        let mut m = BlockMap { index, hwm, set: BlockBitset::new(), visit, visit_arg: arg, pending: false, err: None };
        for i in 0..(info.nsegs.max(0) as usize) {
            check_interrupts()?;
            let s = *info.segs.add(i);
            if s.kind == SIFT_SEG_IMMUTABLE {
                mark_immutable(&mut m, &s)?;
            } else {
                mark_wbuf(&mut m, &s)?;
            }
        }
        m.hwm = sift_r3_host_verify_hwm(index)?;
        mark(&mut m, SIFT_METAPAGE_BLKNO, 2, "metapage and directory", b"metapage and directory\0", 0)?;
        for i in 0..(info.nchain.max(0) as usize) {
            mark(&mut m, *info.chain.add(i), 1, "directory chain page", b"directory chain page\0", 0)?;
        }
        let _ = sift_r3_host_verify_freelist_walk(index, mark_freelist_cb, ((&raw mut m).cast::<c_void>()).cast())?;
        if let Some(e) = m.err {
            return Err(e);
        }
        Ok(m.set)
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
        let (ext, n, live_first, live_npages) = match sift_r3_host_verify_read_seg_extents(&*index, &*s) {
            Ok(v) => v,
            Err(e) => return write_error(err, &e),
        };
        let new_bytes = ((n as usize) + 2) * core::mem::size_of::<CExtent>();
        let grown = match sift_r3_host_repalloc(ext.cast(), new_bytes) {
            Ok(p) => p,
            Err(e) => return write_error(err, &e),
        };
        let ext = grown.cast::<CExtent>();
        let mut count = n as usize;
        *ext.add(count) = CExtent { start: (*s).header_blk, nblocks: 1 };
        count += 1;
        if live_npages > 0 {
            *ext.add(count) = CExtent { start: live_first, nblocks: live_npages };
            count += 1;
        }
        *out_nextents = count as i32;
        *out_ext = ext;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rs_r3_store_extent_map(
    index: *mut HostRel,
    visit: CExtentVisitFn,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let index = &*index;
        let snap = match sift_r3_host_verify_read_view(index) {
            Ok(s) => s,
            Err(e) => return write_error(err, &e),
        };
        let res = referenced_blocks(index, snap, visit, arg);
        sift_r3_host_verify_release_view(index, snap.cast());
        match res {
            Ok(_) => SiftStatus::Ok,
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
        let b_info = sift_r3_host_verify_snap_info(before.cast());
        let s_info = sift_r3_host_verify_snap_info(snap);
        let mut listed = HashSet::with_capacity(b_info.nsegs.max(0) as usize);
        for i in 0..(b_info.nsegs.max(0) as usize) {
            listed.insert((*b_info.segs.add(i)).gen_id);
        }
        let mut m = BlockMap {
            index,
            hwm,
            set: BlockBitset::new(),
            visit: None,
            visit_arg: core::ptr::null_mut(),
            pending: false,
            err: None,
        };
        for &s in sift_pg_base::guard::opt_slice(s_info.segs, s_info.nsegs.max(0) as usize) {
            if !listed.contains(&s.gen_id) {
                let res = if s.kind == SIFT_SEG_IMMUTABLE { mark_immutable(&mut m, &s) } else { mark_wbuf(&mut m, &s) };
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
        let snap = match sift_r3_host_verify_dir_read(index) {
            Ok(s) => s,
            Err(e) => return write_error(err, &e),
        };
        let ref_set = match referenced_blocks(index, snap, None, core::ptr::null_mut()) {
            Ok(s) => s,
            Err(e) => {
                sift_r3_host_verify_dir_free(snap.cast());
                return write_error(err, &e);
            }
        };
        let info = sift_r3_host_verify_snap_info(snap);
        let mut buffers = HashSet::new();
        for &s in sift_pg_base::guard::opt_slice(info.segs, info.nsegs.max(0) as usize) {
            if s.kind != SIFT_SEG_IMMUTABLE {
                buffers.insert(s.gen_id);
            }
        }
        let mut orphans = BlockBitset::new();
        let mut any_orphan = false;
        for b in FIRST_DATA_BLKNO..info.hwm {
            let st_i = sift_r3_host_check_interrupts(err);
            if st_i != SiftStatus::Ok {
                sift_r3_host_verify_dir_free(snap.cast());
                return st_i;
            }
            if ref_set.contains(b) {
                continue;
            }
            let in_flight = match sift_r3_host_verify_page_in_flight(index, b) {
                Ok(Some((SIFT_PT_DIRROOT | SIFT_PT_DIRLEAF, generation))) => generation > u64::from(info.version),
                Ok(Some((SIFT_PT_SEGHEADER..=SIFT_PT_WBUFDATA, generation))) => {
                    generation >= info.next_gen || buffers.contains(&generation)
                }
                Ok(_) => false,
                Err(e) => {
                    sift_r3_host_verify_dir_free(snap.cast());
                    return write_error(err, &e);
                }
            };
            if !in_flight {
                orphans.insert(b);
                any_orphan = true;
            }
        }
        let bms = match orphans.to_pg_bms() {
            Ok(b) => b,
            Err(e) => {
                sift_r3_host_verify_dir_free(snap.cast());
                return write_error(err, &e);
            }
        };
        if !seen.is_null() {
            *seen = if any_orphan { snap.cast() } else { core::ptr::null_mut() };
        }
        if seen.is_null() || !any_orphan {
            sift_r3_host_verify_dir_free(snap.cast());
        }
        *out_bms = bms;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_r3_store_block_extents(
    set: *const c_void,
    out_n: *mut i32,
    out_ext: *mut *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut exts: Vec<CExtent> = Vec::new();
        let mut x = -1i32;
        loop {
            x = sift_r3_host_bms_next(set.cast(), x);
            if x < 0 {
                break;
            }
            let blk = x as u32;
            if let Some(last) = exts.last_mut()
                && last.start + last.nblocks == blk
            {
                last.nblocks += 1;
                continue;
            }
            exts.push(CExtent { start: blk, nblocks: 1 });
        }
        let bytes = (exts.len() + 1) * core::mem::size_of::<CExtent>();
        let raw = match sift_r3_host_palloc(bytes) {
            Ok(p) => p,
            Err(e) => return write_error(err, &e),
        };
        let dst = raw.cast::<CExtent>();
        for (i, &e) in exts.iter().enumerate() {
            *dst.add(i) = e;
        }
        *out_n = exts.len() as i32;
        *out_ext = dst;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rs_r3_store_verify(index: *mut HostRel, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let index = &*index;
        let snap = match sift_r3_host_verify_read_view(index) {
            Ok(s) => s,
            Err(e) => return write_error(err, &e),
        };
        let res = (|| -> Result<(), SiftError> {
            sift_r3_host_verify_gate19()?;
            let nblocks = sift_r3_host_verify_rel_nblocks(index)?;
            let info = sift_r3_host_verify_snap_info(snap);
            if nblocks < info.hwm {
                return Err(SiftError::corrupt_index(format!(
                    "Relation has {nblocks} blocks, below the high-water mark {}.",
                    info.hwm
                )));
            }
            let mut seen = HashSet::with_capacity(info.nsegs.max(0) as usize);
            for (i, &s) in sift_pg_base::guard::opt_slice(info.segs, info.nsegs.max(0) as usize).iter().enumerate() {
                if s.kind < SIFT_SEG_IMMUTABLE || s.kind > SIFT_SEG_VALRUN || s.gen_id == 0 || s.gen_id >= info.next_gen
                {
                    return Err(SiftError::corrupt_index(format!(
                        "Directory entry {i} has kind {} generation {} (next {}).",
                        s.kind, s.gen_id, info.next_gen
                    )));
                }
                if !seen.insert(s.gen_id) {
                    return Err(SiftError::corrupt_index(format!(
                        "Generation {} appears twice in the directory.",
                        s.gen_id
                    )));
                }
            }
            referenced_blocks(index, snap, None, core::ptr::null_mut()).map(|_| ())
        })();
        sift_r3_host_verify_release_view(index, snap.cast());
        match res {
            Ok(()) => SiftStatus::Ok,
            Err(e) => write_error(err, &e),
        }
    }
}
