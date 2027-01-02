use super::verify::CExtent;
use super::{MAX_BLOCK_NUMBER, cstr_or_empty, sift_r3_host_rel_name};
pub use crate::abi::consts::{SIFT_WRITE_BULK, SIFT_WRITE_INIT, SIFT_WRITE_LAYOUT, SIFT_WRITE_SHARED};
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{CSiftWriteTarget, sift_page_init_data, sift_page_set_used};
use crate::guard::{opt_slice, opt_slice_mut};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_host::sort::sort_unstable_by_key;
use sift_pg_base::guard::write_error;
use sift_pg_base::pg::check_interrupts;
const RUN_MIN: u32 = 16;
const RUN_MAX: u32 = 1024;
const RUN_BIG: u32 = 8192;
const EXTENT_TARGET: u64 = 256;
use crate::abi::consts::SIFT_PT_DATA;
pub use sift_pg_base::abi::engine::{CExtentList, CStreamWriter, CWriteBytesFn, SW_BATCH_PAGES};
/// The blocks of `from` that are in no extent of `out`.
fn subtract(from: &[CExtent], out: &[CExtent]) -> Vec<CExtent> {
    let (mut from, mut out) = (from.to_vec(), out.to_vec());
    sort_unstable_by_key(&mut from, |e| e.start);
    sort_unstable_by_key(&mut out, |e| e.start);
    let mut left = Vec::with_capacity(from.len() + out.len());
    let mut j = 0usize;
    for ext in &from {
        let mut s = u64::from(ext.start);
        let e = s + u64::from(ext.nblocks);
        j += out[j..].iter().take_while(|b| u64::from(b.start) + u64::from(b.nblocks) <= s).count();
        for b in out[j..].iter().take_while(|b| u64::from(b.start) < e) {
            let bs = u64::from(b.start);
            if bs > s {
                left.push(CExtent { start: s as u32, nblocks: (bs - s) as u32 });
            }
            s = s.max(bs + u64::from(b.nblocks));
        }
        if s < e {
            left.push(CExtent { start: s as u32, nblocks: (e - s) as u32 });
        }
    }
    left
}
/// Which blocks a write takes, keeps for later and gives back.
impl CSiftWriteTarget {
    pub(crate) fn spare(&mut self) -> &mut [CExtent] {
        unsafe { opt_slice_mut(self.spare, self.nspare.max(0) as usize) }
    }
    fn trim_spare(&mut self) {
        let mut next = self.next;
        let spare = self.spare();
        sort_unstable_by_key(spare, |e| e.start);
        let mut len = spare.len();
        while let Some(last) = spare[..len].last().filter(|e| e.start + e.nblocks == next) {
            next = last.start;
            len -= 1;
        }
        self.nspare = len as i32;
        self.next = next;
    }
    fn take_spare(&mut self, want: u32, min: u32) -> Option<(u32, u32)> {
        let spare = self.spare();
        let i = spare.iter().position(|e| e.nblocks >= min)?;
        let (start, got) = (spare[i].start, spare[i].nblocks.min(want));
        spare[i].start += got;
        spare[i].nblocks -= got;
        if spare[i].nblocks == 0 {
            spare[i] = spare[spare.len() - 1];
            self.nspare -= 1;
        }
        Some((start, got))
    }
    fn take_bulk(&mut self, want: u32) -> Result<u32, SiftError> {
        self.trim_spare();
        let start = self.next;
        let Some(end) = start.checked_add(want).filter(|&end| end <= MAX_BLOCK_NUMBER) else {
            let name = unsafe { cstr_or_empty(sift_r3_host_rel_name(self.index)) };
            return Err(SiftError::limit(
                format!("sift index \"{name}\" cannot grow past {MAX_BLOCK_NUMBER} blocks"),
                "A relation holds at most 32 TB with 8 kB blocks: partition the table so that each index stays below it.",
            ));
        };
        self.next = end;
        Ok(start)
    }
    pub(crate) fn take(&mut self, want: u32, min: u32) -> Result<(u32, u32), SiftError> {
        if let Some(run) = self.take_spare(want, min) {
            return Ok(run);
        }
        if self.is_bulk() { Ok((self.take_bulk(want)?, want)) } else { self.take_shared(want, min) }
    }
    pub(crate) fn reserve(&mut self, nblocks: u32) -> Result<u32, SiftError> {
        Ok(self.take(nblocks, nblocks)?.0)
    }
    pub(crate) fn release(&mut self, ext: &[CExtent]) -> Result<(), SiftError> {
        self.give_back(ext)?;
        let taken = subtract(self.taken(), ext);
        self.set_taken(&taken)?;
        self.nspare = 0;
        Ok(())
    }
    fn taken(&self) -> &[CExtent] {
        unsafe { opt_slice(self.taken, self.ntaken.max(0) as usize) }
    }
    pub(crate) fn abort(&mut self) -> Result<(), SiftError> {
        self.give_back(self.taken())?;
        self.ntaken = 0;
        self.nspare = 0;
        Ok(())
    }
    pub(crate) fn finish(&mut self) -> Result<(), SiftError> {
        if self.mode == SIFT_WRITE_LAYOUT {
            return self.finish_layout();
        }
        if self.is_bulk() {
            self.trim_spare();
            return self.finish_bulk();
        }
        let spare = self.spare().to_vec();
        if spare.is_empty() { Ok(()) } else { self.release(&spare) }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_sw_tell(sw: Option<&CStreamWriter>) -> u64 {
    sw.map_or(0, |sw| sw.pos)
}
/// The target of a stream that writes pages.
fn target(sw: &mut CStreamWriter) -> &mut CSiftWriteTarget {
    unsafe { &mut *sw.wt.cast() }
}
fn run_cap(sw: &CStreamWriter, expect: u64, is_bulk: bool) -> u32 {
    let share = ((sw.pos / (SIFT_PAGE_PAYLOAD as u64)) / 16) as u32;
    if expect == 0 && !is_bulk { RUN_BIG.min(RUN_MIN.max(share)) } else { RUN_MAX.max(RUN_BIG.min(share)) }
}
fn run_min(sw: &CStreamWriter, expect: u64) -> u32 {
    if expect == 0 {
        return RUN_MIN.max(sw.grow / 4);
    }
    if expect < u64::from(RUN_MIN) {
        return if expect > sw.blocks { (expect - sw.blocks) as u32 } else { 1 };
    }
    RUN_MIN.max(sw.grow.min((expect / EXTENT_TARGET) as u32))
}
fn run_want(sw: &CStreamWriter, expect: u64, min: u32) -> u32 {
    if expect == 0 {
        return sw.grow;
    }
    let expect = expect + expect / 16 + u64::from(RUN_MIN);
    let rem = expect.saturating_sub(sw.blocks).min(u64::from(u32::MAX)) as u32;
    min.max(sw.grow.min(rem))
}
fn sw_log_local(sw: &mut CStreamWriter) -> Result<(), SiftError> {
    let n = sw.nlocal.max(0) as usize;
    if n > 0 {
        let (blocks, pages) = (sw.local_blk, sw.local);
        unsafe {
            target(sw).log_pages(
                blocks[..n]
                    .iter()
                    .enumerate()
                    .map(|(i, &block)| (block, &*pages.cast::<sift_page::PageBytes>().add(i))),
            )
        }?;
        sw.nlocal = 0;
    }
    Ok(())
}
fn sw_flush(sw: &mut CStreamWriter) -> Result<(), SiftError> {
    if sw.page.is_null() {
        return Ok(());
    }
    let (page, blk) = (sw.page, sw.blk);
    unsafe {
        sift_page_set_used(&mut *page.cast(), sw.used as u16);
        if target(sw).is_bulk() {
            target(sw).put_bulk(page, blk)?;
        } else {
            if sw.nlocal as usize >= SW_BATCH_PAGES {
                sw_log_local(sw)?;
            }
            sw.local_blk[sw.nlocal as usize] = blk;
            sw.nlocal += 1;
            if sw.nlocal as usize == SW_BATCH_PAGES {
                sw_log_local(sw)?;
            }
        }
    }
    sw.page = core::ptr::null_mut();
    check_interrupts()
}
fn sw_start_page(sw: &mut CStreamWriter) -> Result<(), SiftError> {
    if sw.run_next == sw.run_end {
        let (expect, is_bulk) = (target(sw).expect, target(sw).is_bulk());
        let min = run_min(sw, expect);
        let want = run_want(sw, expect, min);
        let (start, got) = target(sw).take(want, min)?;
        sw.run_next = start;
        sw.run_end = start + got;
        sw.blocks += u64::from(got);
        sw.grow = (sw.grow * 2).min(run_cap(sw, expect, is_bulk));
    }
    sw.blk = sw.run_next;
    sw.run_next += 1;
    let local = sw.local.wrapping_add(if sw.local.is_null() { 0 } else { sw.nlocal as usize * 8192 });
    unsafe {
        pg::sift_crt_pg_extent_add((&raw mut sw.ext).cast(), u64::from(sw.blk))?;
        sw.page = target(sw).page_or(local)?;
        sift_page_init_data(&mut *sw.page.cast(), SIFT_PT_DATA as u16, sw.gen_id);
    }
    sw.used = 0;
    Ok(())
}
pub(crate) fn sw_write(sw: &mut CStreamWriter, mut data: &[u8]) -> Result<(), SiftError> {
    let len = data.len() as u64;
    if let Some(emit) = sw.emit {
        unsafe { pg::sift_crt_pg_write_bytes((emit as *mut u8).cast(), sw.emit_arg.cast(), data.as_ptr(), len) }?;
        sw.pos += len;
        return Ok(());
    }
    if !sw.spool.is_null() {
        unsafe { pg::sift_crt_pg_spool_write(sw.spool.cast(), data.as_ptr(), len) }?;
        sw.pos += len;
        return Ok(());
    }
    while !data.is_empty() {
        if sw.page.is_null() || sw.used == SIFT_PAGE_PAYLOAD {
            sw_flush(sw)?;
            sw_start_page(sw)?;
        }
        let (now, later) = data.split_at(data.len().min(SIFT_PAGE_PAYLOAD - sw.used));
        unsafe { sift_pg_base::guard::copy_opt(now.as_ptr(), sw.page.add(24 + sw.used), now.len()) };
        sw.used += now.len();
        sw.pos += now.len() as u64;
        data = later;
    }
    Ok(())
}
pub(crate) fn sw_finish(sw: &mut CStreamWriter) -> Result<(), SiftError> {
    sw_flush(sw)?;
    sw_log_local(sw)?;
    let (next, end) = (sw.run_next, sw.run_end);
    if end > next {
        target(sw).push_spare(next, end - next)?;
    }
    sw.run_next = end;
    Ok(())
}
fn status(res: Result<(), SiftError>, err: Option<&mut SiftErrBuf>) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { write_error(err.map_or(core::ptr::null_mut(), core::ptr::from_mut), &e) },
    }
}
pub unsafe fn sift_rs_r3_sw_write(
    sw: *mut CStreamWriter,
    data: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let Some(sw) = (unsafe { sw.as_mut() }) else {
        return SiftStatus::Ok;
    };
    status(unsafe { sw_write(sw, opt_slice(data, len)) }, unsafe { err.as_mut() })
}
pub unsafe fn sift_rs_r3_sw_finish(
    sw: *mut CStreamWriter,
    out_nextents: *mut i32,
    out_ext: *mut *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sw = &mut *sw;
        let res = sw_finish(sw);
        if res.is_ok() {
            *out_nextents = sw.ext.n;
            *out_ext = sw.ext.ext;
        }
        status(res, err.as_mut())
    }
}
