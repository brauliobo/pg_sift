use super::evict::spill_codec;
use super::{palloc_in, pfree};
use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::cube::abi::SectionRead;
use crate::cube::abi::sift_f2a_phase_visit_spill;
use crate::cube::out::ScopeOut;
use crate::f2::consts::SIFT_SCOPE_SPILL_SLOTS;
use crate::f2::scope::common::SIFT_LZ4F_MAGIC;
use crate::scope::store::pg::sift_pg_damage_other_data;
use core::borrow::Borrow;
use core::ffi::CStr;
use core::ptr;
use sift_abi::bytes::{Record, u32_at, u64_at};
use sift_abi::format::SIFT_CC_ALG_ZSTD;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::colz;
use sift_pg_base::cstr::cstring_lossy;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::check_interrupts;
use sift_pg_base::pg::{SharedSpill, SpillFile, SpillPos};

pub(crate) const DIRECTORY_PAGE: usize = 64;
const SPILL_CACHE_SLOTS: usize = SIFT_SCOPE_SPILL_SLOTS as usize;
const FOOTER_BYTES: usize = 24;
const SMALL_BUDGET: usize = 2048 * 1024;

/// Bytes appended to a temporary file in compressed blocks, and read back at any offset.
///
/// A block size of 0 stores them as they are, for one append pass and then ordered reads.
/// The first bytes of the file may live in memory instead, in `prefix`.
/// `F` is the file: its own, one that other processes read later, or a borrowed one.
#[repr(C)]
#[derive(Debug)]
pub struct Spill<F = SpillFile> {
    file: Option<F>,
    mcxt: *mut HostMemCtx,
    name: Option<&'static CStr>,
    block: u32,
    slots: u32,
    raw_len: u64,
    disk_len: u64,
    prefix: *mut u8,
    prefix_cap: u64,
    owns_prefix: bool,
    nblocks: u32,
    first: u32,
    count: u32,
    ends: [u64; DIRECTORY_PAGE + 1],
    packed: [bool; DIRECTORY_PAGE],
    ends_file: Option<SpillFile>,
    packed_file: Option<SpillFile>,
    directory_moved: bool,
    refills: u64,
    pending: *mut u8,
    pending_len: u32,
    file_moved: bool,
    cached: [*mut u8; SPILL_CACHE_SLOTS],
    cached_block: [u32; SPILL_CACHE_SLOTS],
    cached_use: [u64; SPILL_CACHE_SLOTS],
    uses: u64,
    decompressed: u64,
}
// `None` is all zeros for both files.
sift_pg_base::from_zeros!(Spill, Spill<SharedSpill<'static>>);

struct EncodedBlock {
    start: u64,
    span: usize,
    raw: usize,
    packed: bool,
}

fn damaged(msg: &str) -> Result<(), SiftError> {
    let (msg, hint) = (cstring_lossy(msg), c"Retry the scope build and check temporary storage.");
    unsafe { sift_pg_damage_other_data(msg.as_ptr(), hint.as_ptr()) }
}
fn compression_level(codec: u8, bytes: usize) -> i32 {
    let small_budget = || crate::host::sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) <= SMALL_BUDGET;
    if codec == SIFT_CC_ALG_ZSTD && bytes > BLCKSZ as usize && small_budget() { 12 } else { 1 }
}
fn directory_bytes(nblocks: u32) -> u64 {
    if nblocks == 0 { 0 } else { (u64::from(nblocks) + 1) * size_of::<u64>() as u64 + u64::from(nblocks) }
}

impl<F: Borrow<SpillFile>> SectionRead for Spill<F> {
    fn read_at(&mut self, mut off: u64, mut dst: &mut [u8]) -> Result<(), SiftError> {
        if self.block == 0 {
            if off != self.disk_len {
                self.seek(off)?;
            }
            self.open_file()?.read(dst)?;
            self.disk_len = off + dst.len() as u64;
            return Ok(());
        }
        if !sift_abi::bytes::range_within(off, dst.len() as u64, self.raw_len) {
            return Err(SiftError::invariant(format!("{}: byte range outside the file", self.name())));
        }
        while !dst.is_empty() {
            let (block, at) = ((off / u64::from(self.block)) as u32, (off % u64::from(self.block)) as usize);
            let take = dst.len().min(self.block_len(block) - at);
            let src = if block == self.nblocks {
                unsafe { opt_slice(self.pending, self.pending_len as usize) }
            } else {
                self.cached_block(block)?
            };
            let (now, rest) = dst.split_at_mut(take);
            now.copy_from_slice(&src[at..at + take]);
            off += take as u64;
            dst = rest;
        }
        Ok(())
    }
}
impl<F: Borrow<SpillFile>> ScopeOut for Spill<F> {
    fn append(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        Self::append(self, bytes)
    }
    fn len(&self) -> u64 {
        self.raw_len
    }
}
impl Spill {
    pub(crate) fn create_file(&mut self) -> Result<(), SiftError> {
        self.file = Some(SpillFile::for_query()?);
        Ok(())
    }
}
impl<F: Borrow<SpillFile>> Spill<F> {
    /// # Safety
    /// `mcxt` outlives the spill.
    pub(crate) unsafe fn new(
        file: Option<F>,
        mcxt: *mut HostMemCtx,
        name: &'static CStr,
        block: u32,
        slots: u32,
    ) -> Self {
        let slots = slots.min(SPILL_CACHE_SLOTS as u32);
        Self { file, mcxt, name: Some(name), block, slots, ..Self::empty() }
    }
    const fn empty() -> Self {
        Self {
            file: None,
            mcxt: ptr::null_mut(),
            name: None,
            block: 0,
            slots: 0,
            raw_len: 0,
            disk_len: 0,
            prefix: ptr::null_mut(),
            prefix_cap: 0,
            owns_prefix: false,
            nblocks: 0,
            first: 0,
            count: 0,
            ends: [0; DIRECTORY_PAGE + 1],
            packed: [false; DIRECTORY_PAGE],
            ends_file: None,
            packed_file: None,
            directory_moved: false,
            refills: 0,
            pending: ptr::null_mut(),
            pending_len: 0,
            file_moved: false,
            cached: [ptr::null_mut(); SPILL_CACHE_SLOTS],
            cached_block: [0; SPILL_CACHE_SLOTS],
            cached_use: [0; SPILL_CACHE_SLOTS],
            uses: 0,
            decompressed: 0,
        }
    }
    /// A spill in `file`, with the block size of the build.
    ///
    /// # Safety
    /// `mcxt` outlives the spill.
    pub(crate) fn for_file(file: F, mcxt: &HostMemCtx) -> Self {
        // SAFETY: `sift_host_limit_get` reads a testing override or returns the default; `mcxt` outlives the spill.
        unsafe {
            let block = sift_pg_base::c::sift_host_limit_get(
                c"scope_spill_blk".as_ptr(),
                crate::f2::consts::SIFT_SCOPE_SPILL_BLK as i64,
            ) as u32;
            Self::new(Some(file), mcxt.as_ptr(), c"scope summary", block, 2)
        }
    }
    pub(crate) fn name(&self) -> &'static str {
        self.name.and_then(|name| name.to_str().ok()).unwrap_or("scope pool")
    }
    #[cfg(feature = "testing")]
    pub(crate) fn file_bytes(&self) -> usize {
        if self.is_open() { size_of::<sift_pg_sys::pg::BufFile>() } else { 0 }
    }
    pub(crate) fn is_open(&self) -> bool {
        self.file.is_some()
    }
    pub(crate) fn block(&self) -> u32 {
        self.block
    }
    pub(crate) fn slots(&self) -> u32 {
        self.slots
    }
    pub(crate) fn raw_len(&self) -> u64 {
        self.raw_len
    }
    pub(crate) fn disk_len(&self) -> u64 {
        self.disk_len
    }
    pub(crate) fn has_prefix(&self) -> bool {
        !self.prefix.is_null()
    }
    pub(crate) fn has_directory_file(&self) -> bool {
        self.ends_file.is_some()
    }
    pub(crate) fn blocks(&self) -> u32 {
        self.nblocks + u32::from(self.pending_len != 0)
    }
    #[cfg(feature = "testing")]
    pub(crate) fn usage(&self) -> (u64, u64) {
        (self.decompressed, self.refills)
    }
    pub(crate) fn set_slots(&mut self, slots: u32) {
        self.slots = slots.min(SPILL_CACHE_SLOTS as u32);
    }
    /// Sets the block size, until the first byte is appended.
    pub(crate) fn plan_block(&mut self, block: u32) {
        if self.pending.is_null() && self.nblocks == 0 {
            self.block = block;
        }
    }
    fn buffer(&self, bytes: usize) -> Result<*mut u8, SiftError> {
        let p = unsafe { palloc_in(sift_pg_base::pg::context(self.mcxt), bytes, true) };
        if p.is_null() { Err(crate::err_of(SiftStatus::ErrOom, "out of memory")) } else { Ok(p) }
    }
    fn open_file(&self) -> Result<&SpillFile, SiftError> {
        self.file.as_ref().map(Borrow::borrow).ok_or_else(|| SiftError::invariant(format!("{}: no file", self.name())))
    }
    fn seek(&self, off: u64) -> Result<(), SiftError> {
        self.open_file()?.seek(SpillPos::after(off - off.min(self.prefix_cap)))
    }

    /// Keeps `len` bytes at `prefix` as the first bytes of the empty spill, and compresses them there.
    ///
    /// # Safety
    /// `prefix` holds `cap` writable bytes, and `len` of them are initialized. It outlives the spill, which frees it
    /// if it is `owned`.
    pub(crate) unsafe fn adopt(&mut self, prefix: *mut u8, len: u64, cap: u64, owned: bool) -> Result<(), SiftError> {
        (self.prefix, self.prefix_cap, self.owns_prefix) = (prefix, cap, owned);
        let slice = unsafe { opt_slice(prefix, len as usize) };
        self.append_from(slice)
    }
    /// # Safety
    /// `prefix` holds the first `len` bytes of the stored spill and outlives this one.
    pub(crate) unsafe fn read_prefix(&mut self, prefix: *const u8, len: u64) {
        (self.prefix, self.prefix_cap) = (prefix.cast_mut(), len);
    }
    /// Reads the whole sealed spill into memory.
    pub(crate) fn load(&mut self) -> Result<(), SiftError> {
        let prefix = self.buffer(self.disk_len as usize)?;
        unsafe {
            // SAFETY: the new buffer holds that many bytes, all zero.
            let bytes = opt_slice_mut(prefix, self.disk_len as usize);
            let read = self.seek(0).and_then(|()| self.open_file()?.read(bytes));
            if read.is_err() {
                pfree(prefix);
                return read;
            }
        }
        (self.prefix, self.prefix_cap, self.owns_prefix) = (prefix, self.disk_len, true);
        Ok(())
    }

    pub(crate) fn append(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        if self.block == 0 {
            self.open_file()?.write(bytes)?;
            self.disk_len += bytes.len() as u64;
            return Ok(());
        }
        self.append_from(bytes)
    }
    fn append_from(&mut self, mut src: &[u8]) -> Result<(), SiftError> {
        self.open_file()?;
        if self.pending.is_null() {
            self.pending = self.buffer(self.block as usize)?;
        }
        self.raw_len += src.len() as u64;
        while !src.is_empty() {
            let take = src.len().min((self.block - self.pending_len) as usize);
            unsafe {
                opt_slice_mut(self.pending, self.block as usize)[self.pending_len as usize..][..take]
                    .copy_from_slice(&src[..take]);
            }
            src = &src[take..];
            self.pending_len += take as u32;
            if self.pending_len == self.block {
                self.flush()?;
                check_interrupts()?;
            }
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<(), SiftError> {
        sift_f2a_phase_visit_spill(0);
        let len = self.pending_len as usize;
        if len == 0 {
            return Ok(());
        }
        let codec = spill_codec();
        let raw = unsafe { opt_slice(self.pending, len) };
        let mut out = vec![0; colz::bound(codec, len)];
        match colz::shrink(codec, compression_level(codec, len), raw, &mut out) {
            Some(bytes) => self.store_block(&out[..bytes], true)?,
            None => self.store_block(raw, false)?,
        }
        self.pending_len = 0;
        Ok(())
    }
    fn store_block(&mut self, src: &[u8], packed: bool) -> Result<(), SiftError> {
        self.write_encoded(src)?;
        self.index_block(src.len() as u32, packed)
    }
    fn write_encoded(&mut self, mut src: &[u8]) -> Result<(), SiftError> {
        sift_f2a_phase_visit_spill(5);
        if self.file_moved {
            self.seek(self.disk_len)?;
            self.file_moved = false;
        }
        unsafe {
            if self.owns_prefix && self.disk_len + src.len() as u64 > self.prefix_cap {
                // SAFETY: the first `disk_len` bytes of the prefix are written.
                self.open_file()?.write(opt_slice(self.prefix, self.disk_len as usize))?;
                self.free_prefix();
            }
            if self.disk_len < self.prefix_cap {
                let (now, rest) = src.split_at((src.len() as u64).min(self.prefix_cap - self.disk_len) as usize);
                opt_slice_mut(self.prefix, self.prefix_cap as usize)[self.disk_len as usize..][..now.len()]
                    .copy_from_slice(now);
                src = rest;
            }
        }
        if src.is_empty() { Ok(()) } else { self.open_file()?.write(src) }
    }
    fn index_block(&mut self, bytes: u32, packed: bool) -> Result<(), SiftError> {
        sift_f2a_phase_visit_spill(1);
        let (n, end) = (self.nblocks as usize, self.disk_len + u64::from(bytes));
        if self.nblocks == u32::MAX {
            return Err(SiftError::limit(
                format!("{} has too many blocks", self.name()),
                "Use fewer scope keys or partitions per summary build.",
            ));
        }
        if n < DIRECTORY_PAGE {
            self.ends[n + 1] = end;
            self.packed[n] = packed;
            self.count += 1;
        } else {
            if n == DIRECTORY_PAGE {
                let (ends, flags) = (SpillFile::for_query()?, SpillFile::for_query()?);
                ends.write_all(&self.ends)?;
                flags.write_all(&self.packed.map(u8::from))?;
                (self.ends_file, self.packed_file) = (Some(ends), Some(flags));
            }
            if let (Some(ends), Some(flags)) = (&self.ends_file, &self.packed_file) {
                if self.directory_moved {
                    ends.seek(SpillPos::after((n as u64 + 1) * size_of::<u64>() as u64))?;
                    flags.seek(SpillPos::after(n as u64))?;
                }
                ends.write_all(&[end])?;
                flags.write(&[u8::from(packed)])?;
            }
            self.directory_moved = false;
        }
        self.disk_len = end;
        self.nblocks += 1;
        Ok(())
    }

    fn locate(&mut self, block: u32) -> Result<EncodedBlock, SiftError> {
        let raw = self.block_len(block);
        sift_f2a_phase_visit_spill(3);
        if block >= self.nblocks {
            return Err(SiftError::invariant(format!("{}: block {block} of {}", self.name(), self.nblocks)));
        }
        if block.wrapping_sub(self.first) >= self.count {
            self.load_directory(block - block % DIRECTORY_PAGE as u32)?;
        }
        let i = (block - self.first) as usize;
        let (start, packed) = (self.ends[i], self.packed[i]);
        let span = self.ends[i + 1].wrapping_sub(start);
        let fits = if packed { span > 0 && span < raw as u64 } else { span == raw as u64 };
        if !fits {
            damaged(&format!("{}: block {block} spans {span} bytes for {raw}", self.name()))?;
        }
        Ok(EncodedBlock { start, span: span as usize, raw, packed })
    }
    fn load_directory(&mut self, first: u32) -> Result<(), SiftError> {
        let count = (DIRECTORY_PAGE as u32).min(self.nblocks - first);
        let keep = usize::from(self.count > 0 && first == self.first + self.count);
        let local = self.has_directory_file();
        let ends_at = if local { 0 } else { self.disk_len };
        let packed_at = if local { 0 } else { ends_at + (u64::from(self.nblocks) + 1) * size_of::<u64>() as u64 };
        if keep == 1 {
            self.ends[0] = self.ends[self.count as usize];
        }
        self.count = 0;
        let mut packed = [0u8; DIRECTORY_PAGE];
        let (ends_file, packed_file) = match (&self.ends_file, &self.packed_file) {
            (Some(ends), Some(flags)) => (ends, flags),
            _ => {
                let file = self
                    .file
                    .as_ref()
                    .map(Borrow::borrow)
                    .ok_or_else(|| SiftError::invariant("a spill directory without a file"))?;
                (file, file)
            }
        };
        ends_file.seek(SpillPos::after(ends_at + (u64::from(first) + keep as u64) * size_of::<u64>() as u64))?;
        ends_file.read_all(&mut self.ends[keep..=count as usize])?;
        packed_file.seek(SpillPos::after(packed_at + u64::from(first)))?;
        packed_file.read(&mut packed[..count as usize])?;
        self.packed = packed.map(|flag| flag != 0);
        self.directory_moved = local;
        self.first = first;
        self.count = count;
        self.refills += 1;
        Ok(())
    }
    fn read_encoded(&mut self, block: &EncodedBlock, dst: &mut [u8]) -> Result<(), SiftError> {
        let off = block.start;
        let mut dst = &mut dst[..block.span];
        sift_f2a_phase_visit_spill(4);
        if off < self.prefix_cap {
            let take = dst.len().min((self.prefix_cap - off) as usize);
            let (first, rest) = dst.split_at_mut(take);
            first.copy_from_slice(&unsafe { opt_slice(self.prefix, self.prefix_cap as usize) }[off as usize..][..take]);
            dst = rest;
        }
        if dst.is_empty() {
            return Ok(());
        }
        self.seek(off.max(self.prefix_cap))?;
        self.file_moved = true;
        self.open_file()?.read(dst)
    }
    fn block_len(&self, block: u32) -> usize {
        let start = u64::from(block) * u64::from(self.block);
        u64::from(self.block).min(self.raw_len.saturating_sub(start)) as usize
    }
    fn read_block(&mut self, encoded: EncodedBlock, dst: &mut [u8]) -> Result<(), SiftError> {
        sift_f2a_phase_visit_spill(2);
        if !encoded.packed {
            return self.read_encoded(&encoded, dst);
        }
        let mut src = vec![0; encoded.span];
        self.read_encoded(&encoded, &mut src)?;
        colz::decompress(spill_codec(), &src, dst)
            .map_err(|_| SiftError::invariant(format!("{}: damaged compressed spill block", self.name())))
    }
    fn cached_block(&mut self, block: u32) -> Result<&[u8], SiftError> {
        unsafe {
            self.uses += 1;
            let mut victim = 0;
            for i in 0..self.nblocks.min(self.slots) as usize {
                if self.cached_use[i] != 0 && self.cached_block[i] == block {
                    self.cached_use[i] = self.uses;
                    return Ok({ opt_slice(self.cached[i], self.block_len(block)) });
                }
                if self.cached_use[i] < self.cached_use[victim] {
                    victim = i;
                }
            }
            if self.cached[victim].is_null() {
                self.cached[victim] = self.buffer(self.block as usize)?;
            }
            self.cached_use[victim] = 0;
            let encoded = self.locate(block)?;
            let bytes = { opt_slice_mut(self.cached[victim], encoded.raw) };
            self.read_block(encoded, bytes)?;
            self.cached_block[victim] = block;
            self.cached_use[victim] = self.uses;
            self.decompressed += 1;
            Ok(bytes)
        }
    }
    /// Passes all bytes to `each` in order.
    pub(crate) fn for_each_block(
        &mut self,
        mut each: impl FnMut(&[u8]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let mut bytes = vec![0u8; self.block as usize];
        for block in 0..self.nblocks {
            check_interrupts()?;
            let encoded = self.locate(block)?;
            let dst = &mut bytes[..encoded.raw];
            self.read_block(encoded, dst)?;
            each(dst)?;
        }
        let tail = self.pending_len as usize;
        if tail == 0 {
            return Ok(());
        }
        unsafe { copy_opt(self.pending, bytes.as_mut_ptr(), tail) };
        each(&bytes[..tail])
    }
    pub(crate) fn append_block<G: Borrow<SpillFile>>(
        &mut self,
        from: &mut Spill<G>,
        block: u32,
        buf: &mut Vec<u8>,
    ) -> Result<(), SiftError> {
        let encoded = from.locate(block)?;
        buf.resize(encoded.raw, 0);
        if encoded.raw != self.block as usize || self.pending_len != 0 {
            from.read_block(encoded, buf)?;
            return self.append(buf);
        }
        from.read_encoded(&encoded, buf)?;
        self.store_block(&buf[..encoded.span], encoded.packed)?;
        self.raw_len += encoded.raw as u64;
        Ok(())
    }
    pub(crate) fn seal(&mut self) -> Result<(), SiftError> {
        self.flush()?;
        unsafe { pfree(core::mem::replace(&mut self.pending, ptr::null_mut())) };
        Ok(())
    }

    /// Ends a file that another process reads: appends the block directory and a footer, and returns the bytes on disk.
    /// Gives back the file, too.
    pub(crate) fn finish(&mut self) -> Result<(u64, Option<F>), SiftError> {
        self.seal()?;
        if self.file_moved {
            self.seek(self.disk_len)?;
        }
        if self.nblocks > 0 {
            let file =
                self.file.as_ref().map(Borrow::borrow).ok_or_else(|| SiftError::invariant("a spill without a file"))?;
            append_column(file, self.ends_file.as_ref(), &mut self.ends, self.nblocks as usize + 1)?;
            let mut packed = self.packed.map(u8::from);
            append_column(file, self.packed_file.as_ref(), &mut packed, self.nblocks as usize)?;
        }
        let directory_at = self.disk_len - self.disk_len.min(self.prefix_cap);
        let mut footer = [0u8; FOOTER_BYTES];
        footer[..4].copy_from_slice(&SIFT_LZ4F_MAGIC.to_le_bytes());
        footer[4..8].copy_from_slice(&self.nblocks.to_le_bytes());
        footer[8..16].copy_from_slice(&self.raw_len.to_le_bytes());
        footer[16..].copy_from_slice(&directory_at.to_le_bytes());
        self.open_file()?.write(&footer)?;
        let total = directory_at + directory_bytes(self.nblocks) + FOOTER_BYTES as u64;
        let file = self.take_file();
        self.close();
        Ok((total, file))
    }
    /// Reads the directory of a spill that [`Self::finish`] ended.
    pub(crate) fn open_finished(&mut self, disk_len: u64) -> Result<(), SiftError> {
        let Some(directory_end) = disk_len.checked_sub(FOOTER_BYTES as u64) else {
            return damaged(&format!("lz4file: truncated file ({disk_len} bytes)"));
        };
        let file = self.open_file()?;
        let mut footer = [0u8; FOOTER_BYTES];
        file.seek(SpillPos::after(directory_end))?;
        file.read(&mut footer)?;
        let (nblocks, raw_len, directory_at) = (u32_at(&footer, 4), u64_at(&footer, 8), u64_at(&footer, 16));
        if u32_at(&footer, 0) != SIFT_LZ4F_MAGIC
            || directory_end.checked_sub(directory_at) != Some(directory_bytes(nblocks))
            || raw_len.div_ceil(u64::from(self.block)) != u64::from(nblocks)
        {
            return damaged("lz4file: bad footer");
        }
        (self.nblocks, self.raw_len, self.disk_len) = (nblocks, raw_len, directory_at);
        self.file_moved = true;
        Ok(())
    }

    fn free_prefix(&mut self) {
        if self.owns_prefix {
            unsafe { pfree(self.prefix) };
        }
        (self.prefix, self.prefix_cap, self.owns_prefix) = (ptr::null_mut(), 0, false);
    }
    /// Releases the memory and drops the files.
    pub(crate) fn close(&mut self) {
        self.free_prefix();
        unsafe {
            pfree(self.pending);
            self.cached.iter().for_each(|&slot| pfree(slot));
        }
        *self = Self::empty();
    }
    pub(crate) fn take_file(&mut self) -> Option<F> {
        self.file.take()
    }
    pub(crate) fn close_files(&mut self) {
        (self.file, self.ends_file, self.packed_file) = (None, None, None);
    }
}

/// Appends `left` records to `to`: those of `from`, read through `page`, or else those that `page` holds.
fn append_column<R: Record>(
    to: &SpillFile,
    from: Option<&SpillFile>,
    page: &mut [R],
    mut left: usize,
) -> Result<(), SiftError> {
    if let Some(from) = from {
        from.rewind()?;
    }
    while left > 0 {
        let now = left.min(page.len());
        check_interrupts()?;
        if let Some(from) = from {
            from.read_all(&mut page[..now])?;
        }
        to.write_all(&page[..now])?;
        left -= now;
    }
    Ok(())
}
