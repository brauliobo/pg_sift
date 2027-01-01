use super::evict::spill_codec;
use super::{palloc_in, pfree};
use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::cube::abi::SectionRead;
use crate::cube::abi::pg::{close_temp_file, cube_reads};
use crate::cube::abi::sift_f2a_phase_visit_spill;
use crate::cube::out::ScopeOut;
use crate::f2::consts::SIFT_SCOPE_SPILL_SLOTS;
use crate::f2::scope::common::SIFT_LZ4F_MAGIC;
use crate::host::{sift_colz_available, sift_colz_compress, sift_colz_decompress};
use crate::scope::store::pg::sift_pg_damage_other_data;
use core::ffi::CStr;
use core::ptr;
use sift_abi::bytes::{u32_at, u64_at};
use sift_abi::format::SIFT_CC_ALG_ZSTD;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostBufFile, HostMemCtx, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::c::{buffile_read_exact, buffile_seek, buffile_write, sift_host_buffile_create_temp};
use sift_pg_base::colz;
use sift_pg_base::cstr::cstring_lossy;
use sift_pg_base::guard::{copy_opt, opt_slice};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::error::check_interrupts;
use sift_pg_base::zero::FromZeros;

pub(crate) const DIRECTORY_PAGE: usize = 64;
const SPILL_CACHE_SLOTS: usize = SIFT_SCOPE_SPILL_SLOTS as usize;
const SEGMENT_BYTES: u64 = 1 << 30;
const FOOTER_BYTES: usize = 24;
const SMALL_BUDGET: usize = 2048 * 1024;

/// Bytes appended to a temporary file in compressed blocks, and read back at any offset.
///
/// A block size of 0 stores them as they are, for one append pass and then ordered reads.
/// The first bytes of the file may live in memory instead, in `prefix`.
#[repr(C)]
#[derive(Debug)]
pub struct Spill {
    file: *mut HostBufFile,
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
    ends_file: *mut HostBufFile,
    packed_file: *mut HostBufFile,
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
sift_pg_base::from_zeros!(Spill);

/// # Safety
/// `file` is open.
unsafe fn seek(file: *mut HostBufFile, off: u64) -> Result<(), SiftError> {
    unsafe { buffile_seek(file, (off / SEGMENT_BYTES) as i32, (off % SEGMENT_BYTES) as i64, 0) }
}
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
fn compression_level(codec: i32, bytes: usize) -> i32 {
    let small_budget = || crate::host::sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) <= SMALL_BUDGET;
    if codec == i32::from(SIFT_CC_ALG_ZSTD) && bytes > BLCKSZ as usize && small_budget() { 12 } else { 1 }
}
fn directory_bytes(nblocks: u32) -> u64 {
    if nblocks == 0 { 0 } else { (u64::from(nblocks) + 1) * size_of::<u64>() as u64 + u64::from(nblocks) }
}

impl SectionRead for Spill {
    fn read_at(&mut self, mut off: u64, mut dst: &mut [u8]) -> Result<(), SiftError> {
        if self.block == 0 {
            let file = self.open_file()?;
            if off != self.disk_len {
                self.seek(off)?;
            }
            unsafe { buffile_read_exact(file, dst.as_mut_ptr(), dst.len()) }?;
            self.disk_len = off + dst.len() as u64;
            return Ok(());
        }
        if !sift_abi::bytes::range_within(off, dst.len() as u64, self.raw_len) {
            return Err(SiftError::invariant(format!("{}: byte range outside the file", self.name())));
        }
        while !dst.is_empty() {
            let (block, at) = ((off / u64::from(self.block)) as u32, (off % u64::from(self.block)) as usize);
            let take = dst.len().min(self.block_len(block) - at);
            let src = if block == self.nblocks { self.pending } else { self.cached_block(block)? };
            let (now, rest) = dst.split_at_mut(take);
            unsafe { copy_opt(src.add(at), now.as_mut_ptr(), take) };
            off += take as u64;
            dst = rest;
        }
        Ok(())
    }
}
impl ScopeOut for Spill {
    fn append(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        Self::append(self, bytes)
    }
    fn len(&self) -> u64 {
        self.raw_len
    }
}
impl Spill {
    /// # Safety
    /// `mcxt` outlives the spill, and so does `file` unless it is null.
    pub(crate) unsafe fn new(
        file: *mut HostBufFile,
        mcxt: *mut HostMemCtx,
        name: &'static CStr,
        block: u32,
        slots: u32,
    ) -> Self {
        let slots = slots.min(SPILL_CACHE_SLOTS as u32);
        Self { file, mcxt, name: Some(name), block, slots, ..Self::new_zeroed() }
    }
    /// A spill in a file that the caller made, with the block size of the build.
    ///
    /// # Safety
    /// `file` and `mcxt` outlive the spill.
    pub(crate) unsafe fn for_file(file: *mut HostBufFile, mcxt: *mut HostMemCtx) -> Self {
        let mut block = 0;
        unsafe {
            cube_reads::sift_pg_cube_read_spill_block(&raw mut block);
            Self::new(file, mcxt, c"scope summary", block, 2)
        }
    }
    pub(crate) fn name(&self) -> &'static str {
        self.name.and_then(|name| name.to_str().ok()).unwrap_or("scope pool")
    }
    #[cfg(feature = "testing")]
    pub(crate) fn file_bytes(&self) -> usize {
        if self.is_open() { unsafe { sift_pg_sys::pg::GetMemoryChunkSpace(self.file.cast()) } } else { 0 }
    }
    pub(crate) fn is_open(&self) -> bool {
        !self.file.is_null()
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
        !self.ends_file.is_null()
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
    pub(crate) fn create_file(&mut self) -> Result<(), SiftError> {
        self.file = self.temp_file()?;
        Ok(())
    }
    fn buffer(&self, bytes: usize) -> Result<*mut u8, SiftError> {
        let p = unsafe { palloc_in(self.mcxt, bytes, false) };
        if p.is_null() { Err(crate::err_of(SiftStatus::ErrOom, "out of memory")) } else { Ok(p) }
    }
    fn temp_file(&self) -> Result<*mut HostBufFile, SiftError> {
        let _mcxt = unsafe { PgMcxtGuard::switch(self.mcxt) };
        let mut file = ptr::null_mut();
        crate::call_host_ptr(|err| unsafe { sift_host_buffile_create_temp(false, &mut file, err) })?;
        Ok(file)
    }
    fn open_file(&self) -> Result<*mut HostBufFile, SiftError> {
        if self.is_open() { Ok(self.file) } else { Err(SiftError::invariant(format!("{}: no file", self.name()))) }
    }
    fn seek(&self, off: u64) -> Result<(), SiftError> {
        unsafe { seek(self.open_file()?, off - off.min(self.prefix_cap)) }
    }

    /// Keeps `len` bytes at `prefix` as the first bytes of the empty spill, and compresses them there.
    ///
    /// # Safety
    /// `prefix` holds `cap` writable bytes, and `len` of them are initialized. It outlives the spill, which frees it
    /// if it is `owned`.
    pub(crate) unsafe fn adopt(&mut self, prefix: *mut u8, len: u64, cap: u64, owned: bool) -> Result<(), SiftError> {
        (self.prefix, self.prefix_cap, self.owns_prefix) = (prefix, cap, owned);
        unsafe { self.append_from(prefix, len) }
    }
    /// # Safety
    /// `prefix` holds the first `len` bytes of the stored spill and outlives this one.
    pub(crate) unsafe fn read_prefix(&mut self, prefix: *const u8, len: u64) {
        (self.prefix, self.prefix_cap) = (prefix.cast_mut(), len);
    }
    /// Reads the whole sealed spill into memory.
    pub(crate) fn load(&mut self) -> Result<(), SiftError> {
        let prefix = self.buffer(self.disk_len as usize)?;
        let read = self
            .seek(0)
            .and_then(|()| unsafe { buffile_read_exact(self.open_file()?, prefix, self.disk_len as usize) });
        if read.is_err() {
            unsafe { pfree(prefix) };
            return read;
        }
        (self.prefix, self.prefix_cap, self.owns_prefix) = (prefix, self.disk_len, true);
        Ok(())
    }

    pub(crate) fn append(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        if self.block == 0 {
            unsafe { buffile_write(self.open_file()?, bytes.as_ptr(), bytes.len()) }?;
            self.disk_len += bytes.len() as u64;
            return Ok(());
        }
        unsafe { self.append_from(bytes.as_ptr(), bytes.len() as u64) }
    }
    unsafe fn append_from(&mut self, mut src: *const u8, mut len: u64) -> Result<(), SiftError> {
        self.open_file()?;
        if self.pending.is_null() {
            self.pending = self.buffer(self.block as usize)?;
        }
        self.raw_len += len;
        while len > 0 {
            let take = len.min(u64::from(self.block - self.pending_len)) as u32;
            unsafe {
                copy_opt(src, self.pending.add(self.pending_len as usize), take as usize);
                src = src.add(take as usize);
            }
            self.pending_len += take;
            len -= u64::from(take);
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
        if !sift_colz_available(codec) {
            self.store_block(raw, false)?;
        } else {
            let cap = colz::bound(codec as u8, len);
            let out = self.buffer(cap)?;
            let level = compression_level(codec, len);
            let bytes = unsafe { sift_colz_compress(codec, level, self.pending, len, out, cap) };
            let packed = bytes > 0 && bytes < len;
            let stored = self.store_block(if packed { unsafe { opt_slice(out, bytes) } } else { raw }, packed);
            unsafe { pfree(out) };
            stored?;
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
        let file = self.open_file()?;
        if self.file_moved {
            self.seek(self.disk_len)?;
            self.file_moved = false;
        }
        if self.owns_prefix && self.disk_len + src.len() as u64 > self.prefix_cap {
            unsafe { buffile_write(file, self.prefix, self.disk_len as usize) }?;
            self.free_prefix();
        }
        if self.disk_len < self.prefix_cap {
            let (now, rest) = src.split_at((src.len() as u64).min(self.prefix_cap - self.disk_len) as usize);
            unsafe { copy_opt(now.as_ptr(), self.prefix.add(self.disk_len as usize), now.len()) };
            src = rest;
        }
        if src.is_empty() { Ok(()) } else { unsafe { buffile_write(file, src.as_ptr(), src.len()) } }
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
                self.ends_file = self.temp_file()?;
                self.packed_file = self.temp_file()?;
                unsafe {
                    buffile_write(self.ends_file, self.ends.as_ptr().cast(), size_of_val(&self.ends))?;
                    buffile_write(self.packed_file, self.packed.as_ptr().cast(), DIRECTORY_PAGE)?;
                }
            }
            if self.directory_moved {
                unsafe {
                    seek(self.ends_file, (n as u64 + 1) * size_of::<u64>() as u64)?;
                    seek(self.packed_file, n as u64)?;
                }
                self.directory_moved = false;
            }
            unsafe {
                buffile_write(self.ends_file, (&raw const end).cast(), size_of::<u64>())?;
                buffile_write(self.packed_file, (&raw const packed).cast(), 1)?;
            }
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
        let (ends_file, packed_file) =
            if local { (self.ends_file, self.packed_file) } else { (self.open_file()?, self.open_file()?) };
        let ends_at = if local { 0 } else { self.disk_len };
        let packed_at = if local { 0 } else { ends_at + (u64::from(self.nblocks) + 1) * size_of::<u64>() as u64 };
        if keep == 1 {
            self.ends[0] = self.ends[self.count as usize];
        }
        self.count = 0;
        let ends = &mut self.ends[keep..=count as usize];
        let mut packed = [0u8; DIRECTORY_PAGE];
        unsafe {
            seek(ends_file, ends_at + (u64::from(first) + keep as u64) * size_of::<u64>() as u64)?;
            buffile_read_exact(ends_file, ends.as_mut_ptr().cast(), size_of_val(ends))?;
            seek(packed_file, packed_at + u64::from(first))?;
            buffile_read_exact(packed_file, packed.as_mut_ptr(), count as usize)?;
        }
        self.packed = packed.map(|flag| flag != 0);
        self.directory_moved = local;
        self.first = first;
        self.count = count;
        self.refills += 1;
        Ok(())
    }
    unsafe fn read_encoded(&mut self, block: &EncodedBlock, mut dst: *mut u8) -> Result<(), SiftError> {
        let (off, mut len) = (block.start, block.span);
        sift_f2a_phase_visit_spill(4);
        if off < self.prefix_cap {
            let take = (len as u64).min(self.prefix_cap - off) as usize;
            unsafe {
                copy_opt(self.prefix.add(off as usize), dst, take);
                dst = dst.add(take);
            }
            len -= take;
        }
        if len == 0 {
            return Ok(());
        }
        self.seek(off.max(self.prefix_cap))?;
        self.file_moved = true;
        unsafe { buffile_read_exact(self.open_file()?, dst, len) }
    }
    fn block_len(&self, block: u32) -> usize {
        let start = u64::from(block) * u64::from(self.block);
        u64::from(self.block).min(self.raw_len.saturating_sub(start)) as usize
    }
    unsafe fn read_block(&mut self, encoded: EncodedBlock, dst: *mut u8) -> Result<(), SiftError> {
        sift_f2a_phase_visit_spill(2);
        if !encoded.packed {
            return unsafe { self.read_encoded(&encoded, dst) };
        }
        let src = self.buffer(encoded.span)?;
        let whole = unsafe {
            let read = self.read_encoded(&encoded, src);
            let ok = read.is_ok() && sift_colz_decompress(spill_codec(), src, encoded.span, dst, encoded.raw);
            pfree(src);
            read?;
            ok
        };
        if whole {
            Ok(())
        } else {
            Err(SiftError::invariant(format!("{}: damaged compressed spill block", self.name())))
        }
    }
    fn cached_block(&mut self, block: u32) -> Result<*const u8, SiftError> {
        self.uses += 1;
        let mut victim = 0;
        for i in 0..self.nblocks.min(self.slots) as usize {
            if self.cached_use[i] != 0 && self.cached_block[i] == block {
                self.cached_use[i] = self.uses;
                return Ok(self.cached[i]);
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
        unsafe { self.read_block(encoded, self.cached[victim]) }?;
        self.cached_block[victim] = block;
        self.cached_use[victim] = self.uses;
        self.decompressed += 1;
        Ok(self.cached[victim])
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
            unsafe { self.read_block(encoded, dst.as_mut_ptr()) }?;
            each(dst)?;
        }
        let tail = self.pending_len as usize;
        if tail == 0 {
            return Ok(());
        }
        unsafe { copy_opt(self.pending, bytes.as_mut_ptr(), tail) };
        each(&bytes[..tail])
    }
    pub(crate) fn append_block(&mut self, from: &mut Self, block: u32, buf: &mut Vec<u8>) -> Result<(), SiftError> {
        let encoded = from.locate(block)?;
        buf.resize(encoded.raw, 0);
        if encoded.raw != self.block as usize || self.pending_len != 0 {
            unsafe { from.read_block(encoded, buf.as_mut_ptr()) }?;
            return self.append(buf);
        }
        unsafe { from.read_encoded(&encoded, buf.as_mut_ptr()) }?;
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
    pub(crate) fn finish(&mut self) -> Result<u64, SiftError> {
        self.seal()?;
        let file = self.open_file()?;
        if self.file_moved {
            self.seek(self.disk_len)?;
        }
        if self.nblocks > 0 {
            let ends = (u64::from(self.nblocks) + 1) * size_of::<u64>() as u64;
            let (ends_buf, packed_buf) = (self.ends.as_mut_ptr().cast(), self.packed.as_mut_ptr().cast());
            unsafe {
                append_column(file, self.ends_file, ends_buf, size_of_val(&self.ends), ends)?;
                append_column(file, self.packed_file, packed_buf, DIRECTORY_PAGE, u64::from(self.nblocks))?;
            }
        }
        let directory_at = self.disk_len - self.disk_len.min(self.prefix_cap);
        let mut footer = [0u8; FOOTER_BYTES];
        footer[..4].copy_from_slice(&SIFT_LZ4F_MAGIC.to_le_bytes());
        footer[4..8].copy_from_slice(&self.nblocks.to_le_bytes());
        footer[8..16].copy_from_slice(&self.raw_len.to_le_bytes());
        footer[16..].copy_from_slice(&directory_at.to_le_bytes());
        unsafe { buffile_write(file, footer.as_ptr(), FOOTER_BYTES) }?;
        let total = directory_at + directory_bytes(self.nblocks) + FOOTER_BYTES as u64;
        self.free();
        Ok(total)
    }
    /// Reads the directory of a spill that [`Self::finish`] ended.
    pub(crate) fn open_finished(&mut self, disk_len: u64) -> Result<(), SiftError> {
        let Some(directory_end) = disk_len.checked_sub(FOOTER_BYTES as u64) else {
            return damaged(&format!("lz4file: truncated file ({disk_len} bytes)"));
        };
        let file = self.open_file()?;
        let mut footer = [0u8; FOOTER_BYTES];
        unsafe {
            seek(file, directory_end)?;
            buffile_read_exact(file, footer.as_mut_ptr(), FOOTER_BYTES)?;
        }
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
    /// Releases everything but the file, which stays with the caller that made it.
    pub(crate) fn free(&mut self) {
        self.free_prefix();
        unsafe {
            pfree(self.pending);
            close_temp_file(&mut self.ends_file);
            close_temp_file(&mut self.packed_file);
            self.cached.iter().for_each(|&slot| pfree(slot));
        }
        *self = Self::new_zeroed();
    }
    pub(crate) fn close(&mut self) {
        unsafe { close_temp_file(&mut self.file) };
        self.free();
    }
    pub(crate) fn close_files(&mut self) {
        for file in [&mut self.file, &mut self.ends_file, &mut self.packed_file] {
            unsafe { close_temp_file(file) };
        }
    }
}

unsafe fn append_column(
    to: *mut HostBufFile,
    from: *mut HostBufFile,
    buf: *mut u8,
    cap: usize,
    mut left: u64,
) -> Result<(), SiftError> {
    if !from.is_null() {
        unsafe { seek(from, 0) }?;
    }
    while left > 0 {
        let n = left.min(cap as u64) as usize;
        check_interrupts()?;
        unsafe {
            if !from.is_null() {
                buffile_read_exact(from, buf, n)?;
            }
            buffile_write(to, buf, n)?;
        }
        left -= n as u64;
    }
    Ok(())
}
