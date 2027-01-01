use sift_f2_wire::page::{PageWriter, SiftPageType};
mod emit;
use crate::host::record_bytes;
crate::records! {
    CWideStreamHdr { magic, version, pad, stream_id, block_size, nblocks, crc32c, raw_bytes, disk_bytes }
    CWideBlockDesc { file_off, comp_len, raw_len, crc32c, alg, flags }
    CWideIdxHdr { magic, version, pad, ngranules, nstreams, n_nongran, n_chunks, n_marks, crc32c }
    CWideStreamLoc { phys_off, phys_len }
    CWideNonGranSeg { virt_off, len, hdr_raw_off }
    CWideGranIdx { virt_off, hdr_raw_off, data_len, hdr_len, chunk_base, nchunks_stored }
    CWideChunkLoc { virt_off, len, raw_off, stream_id, pad, pad2 }
    CWideAdaptiveMark { row_start, cum_bytes, first_granule, ngranules }
    CWideMeta {
        magic, version, flags, nstreams, ngranules, block_size, granule_bytes_target, n_adaptive_marks,
        crc32c, idx_phys_off, idx_phys_len, phys_bytes, granules_sec_off, granules_sec_len, stream_bytes,
    }
}

pub(crate) use self::emit::wide_write_impl;
use crate::c::sift_host_check_interrupts;
use crate::f2::storage::abi::base::{CExtent, CGranuleDesc};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::common::{MAX_ALLOC_SIZE, corrupt_err, limit_err, maxalign_u64, scope_alloc};
use crate::f2::storage::granule::part::write_abi::{CPartIn, CSecInput, SEC_GRANULE_DIR, SEC_GRANULES};
use crate::f2::storage::part::base::format::part_admit_impl;
use crate::f2::storage::part::base::format_abi::*;
use crate::f2::storage::part::base::{
    CSecDirEntry, CWideBlockDesc, CWideChunkLoc, CWideGranIdx, CWideIdxHdr, CWideMeta, CWideNonGranSeg, CWideStreamHdr,
    CWideStreamLoc, SEC_WIDE_STREAMS, SIFT_PAGE_PAYLOAD, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_NO_CRC,
    SIFT_WIDE_BLOCK_SIZE, SIFT_WIDE_FORMAT_VER, SIFT_WIDE_IDX_MAGIC, SIFT_WIDE_META_MAGIC, SIFT_WIDE_STREAM_HDR,
    SIFT_WIDE_STREAM_MAGIC,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::colz;
struct WideSpool {
    file: *mut sift_abi::HostBufFile,
    mem: Vec<u8>,
    mem_limit: usize,
}
impl WideSpool {
    fn new(stream_bytes: u64, mem_limit: usize) -> Result<Self, SiftError> {
        let mut spool = Self { file: ptr::null_mut(), mem: Vec::new(), mem_limit };
        if stream_bytes > SIFT_WIDE_MEM_SPOOL_BYTES as u64 && sift_r3_pf_temp_file_limit() != 0 {
            unsafe {
                sift_pg_base::host_result!(crate::c::sift_host_buffile_create_temp(false, (&raw mut spool.file)))?;
            }
        }
        Ok(spool)
    }
    fn close(&mut self, abort: bool) -> Result<(), sift_host::SiftError> {
        unsafe { crate::f2::storage::build::core::stage_abi::sift_r3_st_buffile_close_slot(&mut self.file, abort) }
    }
    fn write_file(&self, bytes: &[u8]) -> Result<(c_int, i64), SiftError> {
        unsafe { sift_r3_pf_buffile_write_try(&*self.file, bytes.as_ptr().cast(), bytes.len()) }
    }
    fn write(&mut self, src: &[u8]) -> Result<(c_int, i64), SiftError> {
        unsafe {
            if !self.file.is_null() {
                return self.write_file(src);
            }
            if self.mem.len() + src.len() > self.mem_limit && sift_r3_pf_temp_file_limit() != 0 {
                sift_pg_base::host_result!(crate::c::sift_host_buffile_create_temp(false, (&raw mut self.file)))?;
                if !self.mem.is_empty() {
                    let _ = self.write_file(&self.mem)?;
                    self.mem = Vec::new();
                }
                return self.write_file(src);
            }
            let off = self.mem.len() as i64;
            if self.mem.len() + src.len() > MAX_ALLOC_SIZE {
                return Err(limit_err(
                    "wide part temporary spool buffer exceeds maximum allocation size",
                    "Store shorter values, or write fewer rows at a time.",
                ));
            }
            self.mem.extend_from_slice(src);
            Ok((0, off))
        }
    }
    fn read(&self, fileno: c_int, off: i64, dst: &mut [u8]) -> Result<(), SiftError> {
        if !self.file.is_null() {
            return unsafe {
                sift_pg_base::host_result!(crate::c::sift_host_buffile_seek(self.file, fileno, off, 0))?;
                sift_pg_base::host_result!(crate::c::sift_host_buffile_read_exact(
                    self.file,
                    dst.as_mut_ptr(),
                    dst.len()
                ))
            };
        }
        let start = off as usize;
        dst.copy_from_slice(&self.mem[start..start + dst.len()]);
        Ok(())
    }
}
struct WideTmpBlock {
    fileno: c_int,
    tmp_off: i64,
    bd: CWideBlockDesc,
}
struct WideStreamWriter {
    stream_id: u32,
    raw_bytes: u64,
    payload_len: u64,
    disk_bytes: u64,
    raw_buf: Vec<u8>,
    compress_block: bool,
    blocks: Vec<WideTmpBlock>,
}
impl WideStreamWriter {
    fn new(stream_id: u32) -> Self {
        Self {
            stream_id,
            raw_bytes: 0,
            payload_len: 0,
            disk_bytes: 0,
            raw_buf: Vec::new(),
            compress_block: false,
            blocks: Vec::new(),
        }
    }
    fn flush_block(&mut self, tmp: &mut WideSpool, comp_buf: &mut [u8]) -> Result<(), SiftError> {
        unsafe {
            if self.raw_buf.is_empty() {
                return Ok(());
            }
            let raw_len = self.raw_buf.len() as u32;
            let mut alg = SIFT_CC_ALG_NONE;
            let mut comp_used: Option<usize> = None;
            if self.compress_block && raw_len >= 128 && colz::available(SIFT_CC_ALG_LZ4) {
                let clen = crate::f2::storage::abi::granule_gp::host_colz_compress(
                    i32::from(SIFT_CC_ALG_LZ4),
                    1,
                    self.raw_buf.as_ptr().cast(),
                    self.raw_buf.len(),
                    comp_buf.as_mut_ptr().cast(),
                    comp_buf.len(),
                );
                if clen > 0 && (clen + 16) < self.raw_buf.len() {
                    comp_used = Some(clen);
                    alg = SIFT_CC_ALG_LZ4;
                }
            }
            let src: &[u8] = match comp_used {
                Some(clen) => &comp_buf[..clen],
                None => &self.raw_buf,
            };
            let (fileno, tmp_off) = tmp.write(src)?;
            let crc = sift_simd::agg::crc32c(src);
            self.blocks.push(WideTmpBlock {
                fileno,
                tmp_off,
                bd: CWideBlockDesc {
                    file_off: self.payload_len,
                    comp_len: src.len() as u32,
                    raw_len,
                    crc32c: crc,
                    alg: u16::from(alg),
                    flags: 0,
                },
            });
            self.payload_len += src.len() as u64;
            self.raw_buf.clear();
            self.compress_block = false;
            Ok(())
        }
    }
    fn append(
        &mut self,
        tmp: &mut WideSpool,
        comp_buf: &mut [u8],
        mut data: &[u8],
        compressed: bool,
    ) -> Result<(), SiftError> {
        while !data.is_empty() {
            let take = data.len().min(SIFT_WIDE_BLOCK_SIZE - self.raw_buf.len());
            self.raw_buf.extend_from_slice(&data[..take]);
            self.compress_block |= !compressed;
            self.raw_bytes += take as u64;
            data = &data[take..];
            if self.raw_buf.len() == SIFT_WIDE_BLOCK_SIZE {
                self.flush_block(tmp, comp_buf)?;
            }
        }
        Ok(())
    }
    fn finalize(&mut self, tmp: &mut WideSpool, comp_buf: &mut [u8]) -> Result<(u64, CWideStreamHdr), SiftError> {
        self.flush_block(tmp, comp_buf)?;
        self.raw_buf = Vec::new();
        if self.raw_bytes == 0 {
            return Ok((0, CWideStreamHdr::default()));
        }
        let data_base = core::mem::size_of::<CWideStreamHdr>() as u64
            + (self.blocks.len() as u64) * core::mem::size_of::<CWideBlockDesc>() as u64;
        for b in &mut self.blocks {
            b.bd.file_off += data_base;
        }
        self.disk_bytes = data_base + self.payload_len;
        let mut hdr = CWideStreamHdr {
            magic: SIFT_WIDE_STREAM_MAGIC,
            version: SIFT_WIDE_FORMAT_VER,
            pad: 0,
            stream_id: self.stream_id,
            block_size: SIFT_WIDE_BLOCK_SIZE as u32,
            nblocks: self.blocks.len() as u32,
            crc32c: 0,
            raw_bytes: self.raw_bytes,
            disk_bytes: self.disk_bytes,
        };
        let mut scrc = sift_f2_wire::page::Crc32cHasher::new();
        scrc.update(record_bytes(core::slice::from_ref(&hdr)));
        for b in &self.blocks {
            scrc.update(record_bytes(core::slice::from_ref(&b.bd)));
        }
        hdr.crc32c = scrc.finalize();
        Ok((self.disk_bytes, hdr))
    }
}
struct WidePageEmitter<'a> {
    part_gen: u64,
    part_id: u32,
    ext: &'a [CExtent],
    ext_i: usize,
    blk_i: u32,
    bw: *mut c_void,
    run: *mut c_void,
    buf: [u8; SIFT_PAGE_PAYLOAD],
    used: usize,
}
impl WidePageEmitter<'_> {
    fn flush_page(&mut self) -> Result<(), SiftError> {
        unsafe {
            if self.used == 0 {
                return Ok(());
            }
            while self.ext_i < self.ext.len() && self.blk_i >= self.ext[self.ext_i].nblocks {
                self.ext_i += 1;
                self.blk_i = 0;
            }
            if self.ext_i >= self.ext.len() {
                return Err(corrupt_err("sift: wide page emitter ran out of allocated extents"));
            }
            let blk = self.ext[self.ext_i].start + self.blk_i;
            self.blk_i += 1;
            let (fresh, pg) = sift_r3_pf_bulk_page_try(self.bw, self.run, blk)?;
            let mut page = PageWriter::init(&mut *pg.cast(), SiftPageType::Data, self.part_gen, self.part_id);
            page.write_payload_at(0, &self.buf[..self.used])?;
            if fresh {
                sift_r3_pf_bulk_run_write_try(self.run, blk, pg)?;
            }
            self.used = 0;
            Ok(())
        }
    }
    fn write(&mut self, mut data: &[u8]) -> Result<(), SiftError> {
        while !data.is_empty() {
            let take = data.len().min(SIFT_PAGE_PAYLOAD - self.used);
            self.buf[self.used..self.used + take].copy_from_slice(&data[..take]);
            self.used += take;
            data = &data[take..];
            if self.used == SIFT_PAGE_PAYLOAD {
                self.flush_page()?;
            }
        }
        Ok(())
    }
    fn emit_stream(
        &mut self,
        tmp: &WideSpool,
        w: &WideStreamWriter,
        hdr: &CWideStreamHdr,
        io_buf: &mut [u8],
    ) -> Result<(), SiftError> {
        unsafe {
            if w.disk_bytes == 0 {
                return Ok(());
            }
            self.write(sift_pg_base::guard::opt_slice(
                core::ptr::from_ref(hdr).cast::<u8>(),
                core::mem::size_of::<CWideStreamHdr>(),
            ))?;
            for b in &w.blocks {
                self.write(sift_pg_base::guard::opt_slice(
                    (&raw const b.bd).cast::<u8>(),
                    core::mem::size_of::<CWideBlockDesc>(),
                ))?;
            }
            for b in &w.blocks {
                sift_pg_base::host_result!(sift_host_check_interrupts())?;
                let clen = b.bd.comp_len as usize;
                tmp.read(b.fileno, b.tmp_off, &mut io_buf[..clen])?;
                self.write(&io_buf[..clen])?;
            }
            Ok(())
        }
    }
}
fn find_sec_in(secs: &[CSecInput], tag: u16) -> Option<(usize, CSecInput)> {
    secs.iter().copied().enumerate().find(|(_, s)| s.tag == tag)
}
fn insert_wide_sec(
    secs: &mut [CSecInput],
    dir: &mut [CSecDirEntry],
    nsec: &mut usize,
    inline_bytes: &mut u32,
    meta: &CWideMeta,
) {
    let n = *nsec;
    let pos = secs[..n].partition_point(|s| s.tag <= SEC_WIDE_STREAMS);
    if pos < n {
        secs.copy_within(pos..n, pos + 1);
        dir.copy_within(pos..n, pos + 1);
    }
    let msz = core::mem::size_of::<CWideMeta>();
    let meta_bytes = unsafe { sift_pg_base::guard::opt_slice(core::ptr::from_ref(meta).cast(), msz) };
    secs[pos] = CSecInput {
        tag: SEC_WIDE_STREAMS,
        flags: SIFT_SEC_FLAG_REQUIRED,
        _pad0: 0,
        data: core::ptr::from_ref(meta).cast(),
        len: msz as u64,
        inline_in_header: true,
        _pad1: [0; 7],
        fill: None,
        fill_arg: ptr::null_mut(),
    };
    dir[pos] = CSecDirEntry {
        tag: SEC_WIDE_STREAMS,
        flags: SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE,
        crc32c: sift_simd::agg::crc32c(meta_bytes),
        off: *inline_bytes as u64,
        len: msz as u64,
    };
    *inline_bytes += maxalign_u64(msz as u64) as u32;
    *nsec = n + 1;
}
pub unsafe fn sift_wide_should_write(
    _rel: &sift_abi::HostRel,
    pin_ptr: *const CPartIn,
    secs: *const CSecInput,
    nsec: c_int,
    hdr_ver: u16,
    inline_stream: bool,
    stream_bytes: u64,
) -> bool {
    let pin = pin_ptr;
    if hdr_ver < SIFT_PARTHDR_VERSION_2_1 || inline_stream || stream_bytes == 0 {
        return false;
    }
    let pin = unsafe { &*pin };
    if (pin.flags & SIFT_PART_FLAG_SCOPE) != 0 || pin.ngranules == 0 || pin.ncols == 0 {
        return false;
    }
    let min_cols = crate::c::limit_of(c"wide_part_min_cols", 32) as i32;
    if (pin.fmt21_flags & SIFT_PART_F21_WIDE) == 0 && (pin.level < 1 || (pin.ncols as i32) < min_cols) {
        return false;
    }
    let sec_slice = unsafe { sift_pg_base::guard::opt_slice(secs, nsec.max(0) as usize) };
    let Some((_, gdir)) = find_sec_in(sec_slice, SEC_GRANULE_DIR) else {
        return false;
    };
    let Some((_, grans)) = find_sec_in(sec_slice, SEC_GRANULES) else {
        return false;
    };
    if gdir.fill.is_some() || grans.inline_in_header {
        return false;
    }
    gdir.len == (pin.ngranules as u64) * core::mem::size_of::<CGranuleDesc>() as u64
}
