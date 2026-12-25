//! Live C-ABI cutover replacing `src/col/f2/part/wide_write.c`.

mod emit;
pub use self::emit::sift_r3_wide_write;
pub(crate) use self::emit::wide_write_impl;

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::{CExtent, CGranuleDesc};
use crate::r3_f2_gp_ffi::f2_part_ffi::format::part_admit_impl;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::*;
use crate::r3_f2_gp_ffi::f2_part_ffi::{
    CSecDirEntry, CWideBlockDesc, CWideChunkLoc, CWideGranIdx, CWideIdxHdr, CWideMeta,
    CWideNonGranSeg, CWideStreamHdr, CWideStreamLoc, SEC_WIDE_STREAMS, SIFT_PAGE_PAYLOAD,
    SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_NO_CRC, SIFT_WIDE_BLOCK_SIZE, SIFT_WIDE_FORMAT_VER,
    SIFT_WIDE_IDX_MAGIC, SIFT_WIDE_META_MAGIC, SIFT_WIDE_STREAM_HDR, SIFT_WIDE_STREAM_MAGIC,
    sift_r3_part_crc32c,
};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{
    CPartIn, CSecInput, SEC_GRANULE_DIR, SEC_GRANULES,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::{gd_data_len, gd_nrows};
use crate::r3_f2_gp_ffi::{
    MAX_ALLOC_SIZE, corrupt_err, err_from_buf, limit_err, maxalign_u64, scope_alloc,
};

struct WideSpool {
    file: *mut c_void,
    mem: Vec<u8>,
    mem_limit: usize,
}

impl WideSpool {
    fn write_file(&self, bytes: &[u8]) -> Result<(c_int, i64), SiftError> {
        let (mut fileno, mut off) = (0, 0i64);
        crate::guard::host_try(|eb| {
            // SAFETY: writes `bytes` to `self.file` inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_pf_buffile_write_try(
                    self.file,
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    &mut fileno,
                    &mut off,
                    eb,
                )
            }
        })?;
        Ok((fileno, off))
    }

    fn write(&mut self, src: &[u8]) -> Result<(c_int, i64), SiftError> {
        if !self.file.is_null() {
            return self.write_file(src);
        }
        if self.mem.len() + src.len() > self.mem_limit
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            && unsafe { sift_r3_pf_temp_file_limit() } != 0
        {
            crate::guard::host_try(|eb| {
                // SAFETY: `sift_host_buffile_create_temp` runs under `SIFT_HOST_TRY`.
                unsafe {
                    crate::c_host::sift_host_buffile_create_temp(
                        false,
                        (&raw mut self.file).cast(),
                        eb,
                    )
                }
            })?;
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
                "",
            ));
        }
        self.mem.extend_from_slice(src);
        Ok((0, off))
    }

    fn read(&self, fileno: c_int, off: i64, dst: &mut [u8]) -> Result<(), SiftError> {
        if !self.file.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: `sift_host_buffile_seek` and `sift_host_buffile_read_exact` run under `SIFT_HOST_TRY`.
            let rc = unsafe {
                let s = crate::c_host::sift_host_buffile_seek(
                    self.file.cast(),
                    fileno,
                    off,
                    0,
                    &mut eb,
                );
                if s == SiftStatus::Ok {
                    crate::c_host::sift_host_buffile_read_exact(
                        self.file.cast(),
                        dst.as_mut_ptr(),
                        dst.len(),
                        &mut eb,
                    )
                } else {
                    s
                }
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            return Ok(());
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
        if self.raw_buf.is_empty() {
            return Ok(());
        }
        let raw_len = self.raw_buf.len() as u32;
        let mut alg = SIFT_CC_ALG_NONE;
        let mut comp_used: Option<usize> = None;
        if self.compress_block
            && raw_len >= 128
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            && unsafe { crate::c_host::sift_host_colz_available(SIFT_CC_ALG_LZ4) }
        {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let clen = unsafe {
                crate::r3_f2_gp_ffi::granule_abi::host_colz_compress(
                    SIFT_CC_ALG_LZ4 as c_int,
                    1,
                    self.raw_buf.as_ptr().cast(),
                    self.raw_buf.len(),
                    comp_buf.as_mut_ptr().cast(),
                    comp_buf.len(),
                )
            };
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
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let crc = unsafe { sift_r3_part_crc32c(src.as_ptr().cast(), src.len()) };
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

    fn append(
        &mut self,
        tmp: &mut WideSpool,
        comp_buf: &mut [u8],
        mut data: &[u8],
        compressed: bool,
    ) -> Result<(), SiftError> {
        while !data.is_empty() {
            let take = data
                .len()
                .min((SIFT_WIDE_BLOCK_SIZE as usize) - self.raw_buf.len());
            self.raw_buf.extend_from_slice(&data[..take]);
            self.compress_block |= !compressed;
            self.raw_bytes += take as u64;
            data = &data[take..];
            if self.raw_buf.len() == SIFT_WIDE_BLOCK_SIZE as usize {
                self.flush_block(tmp, comp_buf)?;
            }
        }
        Ok(())
    }

    fn finalize(
        &mut self,
        tmp: &mut WideSpool,
        comp_buf: &mut [u8],
    ) -> Result<(u64, CWideStreamHdr), SiftError> {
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
            block_size: SIFT_WIDE_BLOCK_SIZE,
            nblocks: self.blocks.len() as u32,
            crc32c: 0,
            raw_bytes: self.raw_bytes,
            disk_bytes: self.disk_bytes,
        };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let mut scrc = unsafe { sift_r3_pf_crc_init() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        scrc = unsafe {
            sift_r3_pf_crc_comp(
                scrc,
                (&raw const hdr).cast(),
                core::mem::size_of::<CWideStreamHdr>(),
            )
        };
        for b in &self.blocks {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            scrc = unsafe {
                sift_r3_pf_crc_comp(
                    scrc,
                    (&raw const b.bd).cast(),
                    core::mem::size_of::<CWideBlockDesc>(),
                )
            };
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        hdr.crc32c = unsafe { sift_r3_pf_crc_fin(scrc) };
        Ok((self.disk_bytes, hdr))
    }
}

struct WidePageEmitter {
    part_gen: u64,
    part_id: u32,
    ext: *const CExtent,
    next: c_int,
    ext_i: c_int,
    blk_i: u32,
    bw: *mut c_void,
    run: *mut c_void,
    buf: [u8; SIFT_PAGE_PAYLOAD],
    used: usize,
}

impl WidePageEmitter {
    fn flush_page(&mut self) -> Result<(), SiftError> {
        if self.used == 0 {
            return Ok(());
        }
        while self.ext_i < self.next
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            && self.blk_i >= unsafe { (*self.ext.add(self.ext_i as usize)).nblocks }
        {
            self.ext_i += 1;
            self.blk_i = 0;
        }
        if self.ext_i >= self.next {
            return Err(corrupt_err(
                "sift: wide page emitter ran out of allocated extents",
            ));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let blk = unsafe { (*self.ext.add(self.ext_i as usize)).start } + self.blk_i;
        self.blk_i += 1;
        let mut fresh = false;
        let mut pg = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_pf_bulk_page_try(self.bw, self.run, blk, &mut fresh, &mut pg, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_pf_page_init_part(pg, SIFT_PT_DATA, self.part_gen, self.part_id);
            let pdata = sift_r3_pf_page_data(pg).cast::<u8>();
            ptr::copy_nonoverlapping(self.buf.as_ptr(), pdata, self.used);
            if self.used < SIFT_PAGE_PAYLOAD {
                ptr::write_bytes(pdata.add(self.used), 0, SIFT_PAGE_PAYLOAD - self.used);
            }
            sift_r3_pf_page_set_used(pg, self.used as u32);
        }
        if fresh {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_pf_bulk_run_write_try(self.run, blk, pg, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        self.used = 0;
        Ok(())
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
        if w.disk_bytes == 0 {
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        self.write(unsafe {
            core::slice::from_raw_parts(
                (hdr as *const CWideStreamHdr).cast::<u8>(),
                core::mem::size_of::<CWideStreamHdr>(),
            )
        })?;
        for b in &w.blocks {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            self.write(unsafe {
                core::slice::from_raw_parts(
                    (&b.bd as *const CWideBlockDesc).cast::<u8>(),
                    core::mem::size_of::<CWideBlockDesc>(),
                )
            })?;
        }
        let mut eb = SiftErrBuf::zeroed();
        for b in &w.blocks {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_host_check_interrupts(&mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            let clen = b.bd.comp_len as usize;
            tmp.read(b.fileno, b.tmp_off, &mut io_buf[..clen])?;
            self.write(&io_buf[..clen])?;
        }
        Ok(())
    }
}

fn find_sec_in(secs: *const CSecInput, nsec: c_int, tag: u16) -> Option<(usize, CSecInput)> {
    for i in 0..nsec as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { *secs.add(i) };
        if s.tag == tag {
            return Some((i, s));
        }
    }
    None
}

fn insert_wide_sec(
    secs: *mut CSecInput,
    dir: *mut CSecDirEntry,
    nsec: &mut c_int,
    inline_bytes: &mut u32,
    meta: *const CWideMeta,
) {
    let n = *nsec as usize;
    let mut pos = n;
    for i in 0..n {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { (*secs.add(i)).tag } > SEC_WIDE_STREAMS {
            pos = i;
            break;
        }
    }
    if pos < n {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy(secs.add(pos), secs.add(pos + 1), n - pos);
            ptr::copy(dir.add(pos), dir.add(pos + 1), n - pos);
        }
    }
    let msz = core::mem::size_of::<CWideMeta>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *secs.add(pos) = CSecInput {
            tag: SEC_WIDE_STREAMS,
            flags: SIFT_SEC_FLAG_REQUIRED,
            _pad0: 0,
            data: meta.cast(),
            len: msz as u64,
            inline_in_header: true,
            _pad1: [0; 7],
            fill: None,
            fill_arg: ptr::null_mut(),
        };
        *dir.add(pos) = CSecDirEntry {
            tag: SEC_WIDE_STREAMS,
            flags: SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE,
            crc32c: sift_r3_part_crc32c(meta.cast(), msz),
            off: *inline_bytes as u64,
            len: msz as u64,
        };
    }
    *inline_bytes += maxalign_u64(msz as u64) as u32;
    *nsec = (n + 1) as c_int;
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wide_should_write(
    _rel: *mut c_void,
    pin_ptr: *const CPartIn,
    secs: *const CSecInput,
    nsec: c_int,
    hdr_ver: u16,
    inline_stream: bool,
    stream_bytes: u64,
) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let pin = unsafe { &*pin_ptr };
    if hdr_ver < SIFT_PARTHDR_VERSION_2_1 || inline_stream || stream_bytes == 0 {
        return false;
    }
    if (pin.flags & SIFT_PART_FLAG_SCOPE) != 0 || pin.ngranules == 0 || pin.ncols == 0 {
        return false;
    }
    // SAFETY: reads `wide_part_min_cols` limit via `sift_host_limit_get`.
    let min_cols =
        unsafe { crate::c_host::sift_host_limit_get(c"wide_part_min_cols".as_ptr(), 32) } as c_int;
    if (pin.fmt21_flags & SIFT_PART_F21_WIDE) == 0
        && (pin.level < 1 || (pin.ncols as c_int) < min_cols)
    {
        return false;
    }
    let Some((_, gdir)) = find_sec_in(secs, nsec, SEC_GRANULE_DIR) else {
        return false;
    };
    let Some((_, grans)) = find_sec_in(secs, nsec, SEC_GRANULES) else {
        return false;
    };
    if gdir.fill.is_some() || grans.inline_in_header {
        return false;
    }
    gdir.len == (pin.ngranules as u64) * core::mem::size_of::<CGranuleDesc>() as u64
}
