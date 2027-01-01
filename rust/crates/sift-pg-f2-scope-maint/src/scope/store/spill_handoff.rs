use crate::c::sift_host_buffile_close;
use crate::cube::abi::SectionRead;
use crate::f2::cube::abi::SiftScopePoolBudgetC;
use crate::f2::cube::out::ScopeOut;
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostBufFile, HostMemCtx, PgSharedFileSet};
use sift_host::SiftError;
// "SLZ4"
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftHandoffLen {
    pub shm_len: u64,
    pub raw_len: u64,
    pub disk_len: u64,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftHandoffWriter {
    pub shm: *mut u8,
    pub cap: u64,
    pub shm_len: u64,
    pub raw_len: u64,
    pub fs: *mut PgSharedFileSet,
    pub name: *const c_char,
    pub mcxt: *mut HostMemCtx,
    pub file: *mut HostBufFile,
    pub lz4: Spill,
    pub budget: *mut SiftScopePoolBudgetC,
    pub budget_held: u64,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftHandoffReader {
    pub shm: *const u8,
    pub file: *mut HostBufFile,
    pub lz4: Spill,
    #[cfg(feature = "testing")]
    pub name: [c_char; 64],
}
const _: () = {
    assert!(size_of::<CSiftHandoffLen>() == 24);
    assert!(size_of::<CSiftHandoffWriter>() == 1456);
    #[cfg(feature = "testing")]
    assert!(size_of::<CSiftHandoffReader>() == 1456);
};
use super::pg_leaf::sift_pg_fs_create as sift_f2b_hook_fs_create;
use super::pg_leaf::sift_pg_fs_open as sift_f2b_hook_fs_open;
use super::pg_leaf::sift_pg_mcxt_allocated as sift_f2b_hook_mcxt_allocated;
use super::pg_leaf::{debug1_str, sift_host_current_mcxt};
use crate::f2::cube::spill::{DIRECTORY_PAGE, Spill};
unsafe fn log(step: &str, name: *const c_char, lz4: &Spill) {
    let (name, block, blocks) = (unsafe { sift_pg_base::cstr::cstr_lossy(name) }, lz4.block(), lz4.blocks());
    debug1_str(&format!("scope handoff {step} {name} block {block} blocks {blocks} capacity {DIRECTORY_PAGE}"));
}
pub(crate) unsafe fn sift_handoff_writer_init(
    w: *mut CSiftHandoffWriter,
    shm: *mut u8,
    cap: u64,
    fs: *mut PgSharedFileSet,
    name: *const c_char,
    mcxt: *mut HostMemCtx,
) {
    unsafe {
        let w = &mut *w;
        *w = sift_pg_base::zero::FromZeros::new_zeroed();
        w.shm = shm;
        w.cap = cap;
        w.fs = fs;
        w.name = name;
        w.mcxt = mcxt;
    }
}
pub(crate) unsafe fn sift_handoff_writer_set_budget(w_ptr: *mut CSiftHandoffWriter, budget: *mut SiftScopePoolBudgetC) {
    unsafe {
        let w = &mut *w_ptr;
        if !w.budget.is_null() && w.budget_held > 0 {
            let b = &mut *w.budget;
            b.used -= b.used.min(w.budget_held);
            w.budget_held = 0;
        }
        w.budget = budget;
        if !budget.is_null() && w.shm_len > 0 {
            let b = &mut *budget;
            w.budget_held = w.shm_len;
            b.used += w.shm_len;
            if b.used > b.peak {
                b.peak = b.used;
            }
        }
    }
}
fn handoff_shm_take(w: &mut CSiftHandoffWriter, len: u64) -> u64 {
    unsafe {
        let avail = w.cap.saturating_sub(w.shm_len);
        let mut take = len.min(avail);
        if take == 0 || !w.file.is_null() {
            return 0;
        }
        if !w.budget.is_null() {
            let b = &mut *w.budget;
            let live = if !b.live_cx.is_null() { b.used.max(sift_f2b_hook_mcxt_allocated(b.live_cx)) } else { b.used };
            if live >= b.limit {
                return 0;
            }
            take = take.min(b.limit - live);
            b.used += take;
            w.budget_held += take;
            if live + take > b.peak {
                b.peak = live + take;
            }
        }
        take
    }
}
impl ScopeOut for CSiftHandoffWriter {
    fn append(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        let take = handoff_shm_take(self, bytes.len() as u64) as usize;
        let (shared, rest) = bytes.split_at(take);
        // SAFETY: `handoff_shm_take` found room for `take` bytes after `shm_len`.
        unsafe { sift_pg_base::guard::copy_opt(shared.as_ptr(), self.shm.add(self.shm_len as usize), take) };
        self.shm_len += take as u64;
        self.raw_len += bytes.len() as u64;
        if rest.is_empty() {
            return Ok(());
        }
        let inline_dir = !self.lz4.has_directory_file();
        if self.file.is_null() {
            unsafe {
                sift_f2b_hook_fs_create(self.mcxt, self.fs, self.name, &mut self.file)?;
                self.lz4 = Spill::for_file(self.file, self.mcxt);
                if self.shm_len > 0 {
                    self.lz4.adopt(self.shm, self.shm_len, self.shm_len, false)?;
                }
            }
        }
        self.lz4.append(rest)?;
        if inline_dir && self.lz4.has_directory_file() {
            unsafe { crate::scope::store::types::gate_scope_handoff() }?;
        }
        Ok(())
    }
    fn len(&self) -> u64 {
        self.raw_len
    }
}
pub(crate) unsafe fn sift_rs_f2b_handoff_finish(
    w: &mut CSiftHandoffWriter,
    out: *mut CSiftHandoffLen,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut res = CSiftHandoffLen { shm_len: w.shm_len, raw_len: w.raw_len, disk_len: 0 };
        if !w.file.is_null() {
            if cfg!(feature = "testing") {
                log("write", w.name, &w.lz4);
            }
            res.disk_len = w.lz4.finish()?;
            crate::scope::store::types::gate_scope_handoff_end()?;
        }
        if !w.budget.is_null() && w.budget_held > 0 {
            let b = &mut *w.budget;
            b.used -= b.used.min(w.budget_held);
            w.budget_held = 0;
        }
        if !w.file.is_null() {
            sift_host_buffile_close(w.file);
            w.file = ptr::null_mut();
        }
        *out = res;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_handoff_reader_open(
    r_ptr: *mut CSiftHandoffReader,
    shm: *const u8,
    len: CSiftHandoffLen,
    fs: *mut PgSharedFileSet,
    name: *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *r_ptr = sift_pg_base::zero::FromZeros::new_zeroed();
        let r = &mut *r_ptr;
        r.shm = shm;
        if len.disk_len == 0 {
            return Ok(());
        }
        sift_f2b_hook_fs_open(fs, name, &mut r.file)?;
        r.lz4 = Spill::for_file(r.file, sift_host_current_mcxt());
        r.lz4.open_finished(len.disk_len)?;
        r.lz4.read_prefix(shm, len.shm_len);
        #[cfg(feature = "testing")]
        {
            let bytes = sift_pg_base::cstr::cstr_bytes(name);
            let n = bytes.len().min(r.name.len() - 1);
            sift_pg_base::guard::copy_opt(bytes.as_ptr(), r.name.as_mut_ptr().cast::<u8>(), n);
            log("read", name, &r.lz4);
        }
        let got_raw = r.lz4.raw_len();
        if got_raw != len.raw_len {
            return Err(SiftError::corrupt_index(format!(
                "scope handoff holds {got_raw} bytes including the {} of its slot, not {}",
                len.shm_len, len.raw_len
            )));
        }
        Ok(())
    }
}
impl SectionRead for CSiftHandoffReader {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
        if self.file.is_null() {
            unsafe { sift_pg_base::guard::copy_opt(self.shm.add(off as usize), dst.as_mut_ptr(), dst.len()) };
            return Ok(());
        }
        self.lz4.read_at(off, dst)
    }
}
pub(crate) unsafe fn sift_rs_f2b_handoff_reader_close(
    r_ptr: *mut CSiftHandoffReader,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let r = &mut *r_ptr;
        #[cfg(feature = "testing")]
        if !r.file.is_null() {
            let (name, (blocks, refills)) = (sift_pg_base::cstr::cstr_lossy(r.name.as_ptr()), r.lz4.usage());
            debug1_str(&format!("scope handoff consumed {name} {blocks} blocks, {refills} refills"));
        }
        r.lz4.free();
        if !r.file.is_null() {
            sift_host_buffile_close(r.file);
            r.file = ptr::null_mut();
        }
        Ok(())
    }
}

sift_pg_base::from_zeros!(CSiftHandoffWriter, CSiftHandoffReader);
