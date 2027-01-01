use crate::abi::consts::MAX_BLOCK_NUMBER;
use crate::f2::consts::SIFT_BULK_PAGES;
use crate::f2::manifest::common::SIFT_WALK_EAGER;
use crate::f2::manifest::edit::{Lock, PgBuf};
use crate::f2::manifest::fsm::alloc::alloc_reused_locked;
use crate::f2::manifest::fsm::check::sift_rs_fsm_reusable_blocks;
use crate::f2::manifest::fsm::rt::{FsmCtx, alloc, set_high_water};
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::manifest::{sift_r3_pfree, try_alloc};
use crate::manifest::CSiftExtent;
use crate::manifest::core_io::{sift_rs_bulk_run_fresh, sift_rs_bulk_run_sort_extents};
use crate::manifest::pg_io::{
    pg_call_res, rel_nblocks, sift_f2_pg_buf_unlock_release, sift_f2_pg_newlog_write, sift_f2_pg_page_expect_try,
};
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_fsm::wire::high_water_check;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::{BlockNo, SiftError};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::xact;
sift_pg_base::pg_backend_local! {
    static BULK_BUILDING_RELID: Cell<u32> = const { Cell::new(0) };
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftPartBulkWriter {
    rel: *mut HostRel,
    n: c_int,
    limit: c_int,
    buf: [i32; SIFT_BULK_PAGES as usize],
    page: *mut u8,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftBulkRun {
    state: *mut sift_pg_sys::pg::BulkWriteState,
    fresh: *mut CSiftExtent,
    nfresh: c_int,
    written: bool,
}
pub type SiftPagesFillFn =
    unsafe extern "C" fn(img: *mut c_char, p: c_int, blks: *const u32, n: c_int, arg: *mut c_void);
pub type SiftBlkAllocFn = unsafe extern "C" fn(rel: *mut HostRel, arg: *mut c_void) -> u32;
pub type SiftChainFillFn = unsafe extern "C" fn(img: *mut c_char, from: c_int, cnt: c_int, next: u32, arg: *mut c_void);
pub type SiftChainPageFn = unsafe extern "C" fn(rel: *mut HostRel, blk: u32, page: *mut u8, arg: *mut c_void) -> u32;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftChainSpec {
    pub n: c_int,
    pub cap: c_int,
    pub alloc: SiftBlkAllocFn,
    pub alloc_arg: *mut sift_abi::HostBuildGuard,
    pub fill: SiftChainFillFn,
    pub arg: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftChainReadSpec {
    pub what: *const c_char,
    pub ptype: u16,
    pub magic: u32,
    pub generation: u64,
    pub part_id: u32,
    pub pages: *mut c_int,
    pub on_page: SiftChainPageFn,
    pub arg: *mut c_void,
}
use crate::manifest::core_f2_wrap_f2r::{
    sift_f2r_pg_alloc_io_aligned_try, sift_f2r_pg_blk_alloc_cb_try, sift_f2r_pg_bulk_abort_holdoff,
    sift_f2r_pg_bulk_limit, sift_f2r_pg_bulk_note_written, sift_f2r_pg_chain_fill_cb_try,
    sift_f2r_pg_chain_page_cb_try, sift_f2r_pg_ext_lock_zero_try, sift_f2r_pg_ext_prepare_try, sift_f2r_pg_ext_release,
    sift_f2r_pg_extend_zeroed_release_try, sift_f2r_pg_log_pages_try, sift_f2r_pg_pages_fill_cb_try,
    sift_f2r_pg_smgr_bulk_finish_try, sift_f2r_pg_smgr_bulk_get_buf_try, sift_f2r_pg_smgr_bulk_start_try,
    sift_f2r_pg_smgr_bulk_write_try, sift_f2r_pg_smgr_extend_gap_and_run_try, sift_f2r_pg_test_bulk_extent_fail_try,
    sift_f2r_pg_test_chain_write_fail_try, sift_f2r_pg_test_disk_full_try,
};
/* ---- Bulk buffered page writer (`bulk_io.h`) ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_extend(rel: *mut HostRel, ext: *const CSiftExtent, next: c_int) {
    pg_call_res(rel, || unsafe { bulk_extend_inner(&*rel, ext, next) })
}
pub unsafe fn bulk_extend_inner(rel: &HostRel, ext: *const CSiftExtent, next: c_int) -> Result<(), SiftError> {
    let sl = unsafe { opt_slice(ext, next.max(0) as usize) };
    let end = sl.iter().fold(0u32, |end, e| end.max(e.start.wrapping_add(e.nblocks)));
    if end > rel_nblocks(rel)? {
        sift_f2r_pg_extend_zeroed_release_try(rel, end)?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_begin(w: *mut CSiftPartBulkWriter, rel: *mut HostRel) {
    unsafe {
        *w = sift_pg_base::zero::FromZeros::new_zeroed();
        (*w).rel = rel;
        (*w).limit = sift_f2r_pg_bulk_limit();
    }
}
impl CSiftPartBulkWriter {
    fn release_bufs(&mut self) {
        let n = self.n.max(0) as usize;
        self.n = 0;
        unsafe {
            for &buf in &self.buf[..n] {
                sift_f2_pg_buf_unlock_release(buf);
            }
            if !self.page.is_null() {
                sift_r3_pfree(self.page);
                self.page = ptr::null_mut();
            }
        }
    }
}
pub fn bulk_end_inner(w: &mut CSiftPartBulkWriter) -> Result<(), SiftError> {
    let n = w.n;
    if n > 0 {
        unsafe {
            let Some(rel) = w.rel.as_ref() else {
                return Err(SiftError::invariant("uninitialized bulk writer"));
            };
            sift_f2r_pg_log_pages_try(rel, w.buf.as_ptr(), w.page, n)?;
        }
    }
    w.release_bufs();
    if n > 0 {
        sift_f2r_pg_bulk_note_written(n);
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_end(w: *mut CSiftPartBulkWriter) {
    let bw = unsafe { &mut *w };
    pg_call_res(bw.rel, || bulk_end_inner(bw));
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_page(w: *mut CSiftPartBulkWriter, blk: u32) -> *mut u8 {
    let bw = unsafe { &mut *w };
    pg_call_res(bw.rel, || bulk_page_inner(bw, blk))
}
pub fn bulk_page_inner(bw: &mut CSiftPartBulkWriter, blk: u32) -> Result<*mut u8, SiftError> {
    if bw.n == bw.limit {
        bulk_end_inner(bw)?;
    }
    unsafe {
        let Some(rel) = bw.rel.as_ref() else {
            return Err(SiftError::invariant("uninitialized bulk writer"));
        };
        if bw.page.is_null() {
            sift_f2r_pg_alloc_io_aligned_try(bw.limit, &mut bw.page)?;
        }
        let idx = bw.n as usize;
        bw.buf[idx] = PgBuf::new_blk(rel, blk)?.into_raw();
        let slot = bw.page.add(idx * BLCKSZ);
        sift_pg_base::guard::opt_slice_mut(slot, BLCKSZ).fill(0);
        bw.n += 1;
        Ok(slot)
    }
}
pub unsafe extern "C" fn sift_bulk_abort(w: *mut CSiftPartBulkWriter, holdoff: u32) {
    let (bw, rel) = unsafe { (&mut *w, &*(*w).rel) };
    sift_f2r_pg_bulk_abort_holdoff(rel, bw.n, holdoff);
    bw.release_bufs();
}
/* ---- Fresh bulk runs (`bulk_run.h`) ---- */
pub extern "C" fn sift_bulk_run_set_building(relid: u32) -> u32 {
    BULK_BUILDING_RELID.with(|c| c.replace(relid))
}
/// Whether no other backend reads or writes the file yet.
fn file_is_private(rel: &HostRel) -> bool {
    let made = rel.made_here();
    made.relation || made.first_file || (rel.is_index() && rel.index().is_some_and(|index| !index.ready))
}
pub unsafe extern "C" fn sift_bulk_run_file_private(rel: *mut HostRel) -> bool {
    file_is_private(unsafe { &*rel })
}
fn takes_bulk_run(rel: &HostRel) -> bool {
    let building = BULK_BUILDING_RELID.with(Cell::get);
    !rel.is_temporary() && (file_is_private(rel) || (building != 0 && rel.oid() == building))
}
pub unsafe extern "C" fn sift_bulk_run_eligible(rel: *mut HostRel) -> bool {
    takes_bulk_run(unsafe { &*rel })
}
fn bulk_run_start_fresh_inner(rel: &HostRel, ext: &[CSiftExtent]) -> Result<*mut CSiftBulkRun, SiftError> {
    unsafe {
        if ext.is_empty() || !takes_bulk_run(rel) {
            return Ok(ptr::null_mut());
        }
        let fresh: *mut CSiftExtent =
            try_alloc(xact::current_context(), ext.len() * size_of::<CSiftExtent>(), false, false)?.cast();
        sift_pg_base::guard::write_slice(fresh, ext.as_ref());
        let run: *mut CSiftBulkRun = try_alloc(xact::current_context(), size_of::<CSiftBulkRun>(), true, false)?.cast();
        let state = sift_f2r_pg_smgr_bulk_start_try(rel)?;
        (*run).fresh = fresh;
        (*run).nfresh = ext.len() as c_int;
        (*run).state = state.cast();
        Ok(run)
    }
}
pub unsafe extern "C" fn sift_bulk_run_start_fresh(
    rel: *mut HostRel,
    ext: *const CSiftExtent,
    next: c_int,
) -> *mut CSiftBulkRun {
    if next <= 0 {
        return ptr::null_mut();
    }
    pg_call_res(rel, || {
        let sl = unsafe { opt_slice(ext, next.max(0) as usize) };
        bulk_run_start_fresh_inner(unsafe { &*rel }, sl)
    })
}
fn alloc_bulk_extent_inner(
    rel: &HostRel,
    want_blocks: u32,
    out: &mut CSiftExtent,
    mut run_out: Option<&mut *mut CSiftBulkRun>,
    empty_only: bool,
) -> Result<bool, SiftError> {
    if want_blocks == 0 || rel.is_temporary() {
        *out = if want_blocks > 0 { alloc(rel, want_blocks)? } else { CSiftExtent::default() };
        if let Some(slot) = run_out {
            *slot = ptr::null_mut();
        }
        return Ok(true);
    }
    sift_f2r_pg_ext_prepare_try(rel)?;
    let mut c = FsmCtx::open_shared(rel)?;
    if !empty_only
        && let Some(slot) = run_out.as_deref_mut()
        && let Some(reused) = alloc_reused_locked(&mut c, want_blocks)?
    {
        drop(c);
        *out = reused;
        *slot = ptr::null_mut();
        return Ok(true);
    }
    if empty_only && sift_rs_fsm_reusable_blocks(rel)? != 0 {
        return Ok(false);
    }
    struct ExtUnlock<'a>(&'a HostRel);
    impl Drop for ExtUnlock<'_> {
        fn drop(&mut self) {
            sift_f2r_pg_ext_release(self.0);
        }
    }
    c.make_exclusive()?;
    let hw = c.high_water()?;
    let _ext_guard = ExtUnlock(rel);
    let eof = sift_f2r_pg_ext_lock_zero_try(rel, hw, want_blocks)?;
    high_water_check(BlockNo::new(eof), want_blocks)?;
    sift_f2r_pg_test_bulk_extent_fail_try()?;
    let mut x = c.change()?;
    set_high_water(&mut x, eof + want_blocks)?;
    x.finish()?;
    drop(_ext_guard);
    drop(c);
    if eof > hw {
        note_orphans(rel);
    }
    *out = CSiftExtent { start: eof, nblocks: want_blocks };
    if let Some(slot) = run_out {
        *slot = if takes_bulk_run(rel) {
            bulk_run_start_fresh_inner(rel, core::slice::from_ref(out))?
        } else {
            ptr::null_mut()
        };
    }
    Ok(true)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_alloc_bulk_extent(
    rel: *mut HostRel,
    want_blocks: u32,
    out: *mut CSiftExtent,
    run_out: *mut *mut CSiftBulkRun,
) {
    let (rel_ref, out_ref, run_ref) = unsafe { (&*rel, &mut *out, run_out.as_mut()) };
    pg_call_res(rel, || alloc_bulk_extent_inner(rel_ref, want_blocks, out_ref, run_ref, false).map(|_| ()));
}
pub unsafe extern "C" fn sift_fsm_try_bulk_extent(rel: *mut HostRel, want_blocks: u32, out: *mut CSiftExtent) -> bool {
    let (rel_ref, out_ref) = unsafe { (&*rel, &mut *out) };
    pg_call_res(rel, || alloc_bulk_extent_inner(rel_ref, want_blocks, out_ref, None, true))
}
pub unsafe extern "C" fn sift_bulk_run_begin(
    rel: *mut HostRel,
    ext: *const CSiftExtent,
    next: c_int,
) -> *mut CSiftBulkRun {
    let (rel_ref, sl) = unsafe { (&*rel, opt_slice(ext, next.max(0) as usize)) };
    pg_call_res(rel, || bulk_run_begin_inner(rel_ref, sl))
}
pub fn bulk_run_begin_inner(rel: &HostRel, ext: &[CSiftExtent]) -> Result<*mut CSiftBulkRun, SiftError> {
    if ext.is_empty() || !takes_bulk_run(rel) {
        return Ok(ptr::null_mut());
    }
    let mut sorted = ext.to_vec();
    let mut max_end = 0u32;
    unsafe {
        sift_rs_bulk_run_sort_extents(sorted.as_mut_ptr(), sorted.len() as i32, MAX_BLOCK_NUMBER, &mut max_end)?;
        sift_f2r_pg_test_disk_full_try(max_end)?;
    }
    let mut fresh = Vec::with_capacity(sorted.len());
    for e in &sorted {
        let start = e.start;
        let end = start + e.nblocks;
        if rel_nblocks(rel)? >= end {
            continue;
        }
        let (fs, fn_) = sift_f2r_pg_smgr_extend_gap_and_run_try(rel, start, end)?;
        if fn_ > 0 {
            fresh.push(CSiftExtent { start: fs, nblocks: fn_ });
        }
    }
    if fresh.is_empty() {
        return Ok(ptr::null_mut());
    }
    bulk_run_start_fresh_inner(rel, &fresh)
}
pub unsafe extern "C" fn sift_bulk_run_fresh(run: *const CSiftBulkRun, blk: u32) -> bool {
    unsafe {
        let r = &*run;
        sift_rs_bulk_run_fresh(opt_slice(r.fresh, r.nfresh.max(0) as usize), r.nfresh, blk)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_page(run: *mut CSiftBulkRun) -> *mut u8 {
    pg_call_res(ptr::null_mut(), || bulk_run_page_inner(unsafe { &mut *run }))
}
pub fn bulk_run_page_inner(run: &mut CSiftBulkRun) -> Result<*mut u8, SiftError> {
    unsafe {
        let p = sift_f2r_pg_smgr_bulk_get_buf_try(run.state.cast())?;
        sift_pg_base::guard::opt_slice_mut(p, BLCKSZ).fill(0);
        Ok(p)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_write(run: *mut CSiftBulkRun, blk: u32, page: *mut u8) {
    pg_call_res(ptr::null_mut(), || {
        bulk_run_write_inner(unsafe { &mut *run }, blk, unsafe { &mut *page.cast::<[u8; BLCKSZ]>() })
    })
}
pub fn bulk_run_write_inner(run: &mut CSiftBulkRun, blk: u32, page: &mut [u8; BLCKSZ]) -> Result<(), SiftError> {
    unsafe {
        sift_f2r_pg_test_disk_full_try(blk + 1)?;
        sift_f2r_pg_smgr_bulk_write_try(run.state.cast(), blk, page.as_mut_ptr())?;
    }
    run.written = true;
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_abort(run: *mut CSiftBulkRun) {
    unsafe {
        let r = &mut *run;
        if r.written {
            let _ = sift_f2r_pg_smgr_bulk_finish_try(r.state.cast(), true);
        }
        sift_r3_pfree(r.fresh);
        sift_r3_pfree(run);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_end(run: *mut CSiftBulkRun) {
    pg_call_res(ptr::null_mut(), || unsafe { bulk_run_end_inner(run) })
}
pub unsafe fn bulk_run_end_inner(run: *mut CSiftBulkRun) -> Result<(), SiftError> {
    unsafe {
        let r = &mut *run;
        sift_f2r_pg_smgr_bulk_finish_try(r.state.cast(), false)?;
        sift_r3_pfree(r.fresh);
        sift_r3_pfree(run);
        Ok(())
    }
}
/* ---- Chain page I/O (`chain_io.h`) ---- */
pub(crate) unsafe fn pages_write_inner(
    rel: &HostRel,
    blks: &[u32],
    fill: SiftPagesFillFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    if blks.is_empty() {
        return Ok(());
    }
    let nu = blks.len();
    let n = nu as c_int;
    let mut rev_blks = Vec::with_capacity(nu);
    let mut imgs = vec![0u8; nu * BLCKSZ];
    unsafe {
        for i in 0..nu {
            let p = (nu - 1 - i) as c_int;
            rev_blks.push(blks[p as usize]);
            sift_f2r_pg_pages_fill_cb_try(fill, imgs.as_mut_ptr().add(i * BLCKSZ), p, blks.as_ptr(), n, arg)?;
            sift_f2r_pg_test_chain_write_fail_try()?;
        }
    }
    sift_f2_pg_newlog_write(rel, &rev_blks, &imgs)
}
pub unsafe extern "C" fn sift_f2_pages_write(
    rel: *mut HostRel,
    blks: *const u32,
    n: c_int,
    fill: SiftPagesFillFn,
    arg: *mut c_void,
) {
    if n <= 0 {
        return;
    }
    let (rel_ref, sl) = unsafe { (&*rel, opt_slice(blks, n as usize)) };
    pg_call_res(rel, || unsafe { pages_write_inner(rel_ref, sl, fill, arg) });
}
pub(crate) unsafe fn chain_write_inner(rel: &HostRel, spec: &CSiftChainSpec) -> Result<u32, SiftError> {
    unsafe {
        if spec.n <= 0 {
            return Ok(INVALID_BLOCK_NUMBER);
        }
        let npages = (spec.n as usize).div_ceil(spec.cap as usize);
        let mut blks = Vec::with_capacity(npages);
        for _ in 0..npages {
            let mut b = INVALID_BLOCK_NUMBER;
            (sift_f2r_pg_blk_alloc_cb_try(spec.alloc, rel, spec.alloc_arg, &mut b))?;
            blks.push(b);
        }
        let mut rev_blks = Vec::with_capacity(npages);
        let mut imgs = vec![0u8; npages * BLCKSZ];
        for i in 0..npages {
            let p = npages - 1 - i;
            let from = (p * spec.cap as usize) as c_int;
            let cnt = (spec.n - from).min(spec.cap);
            let next = if p + 1 < npages { blks[p + 1] } else { INVALID_BLOCK_NUMBER };
            rev_blks.push(blks[p]);
            (sift_f2r_pg_chain_fill_cb_try(spec.fill, imgs.as_mut_ptr().add(i * BLCKSZ), from, cnt, next, spec.arg))?;
            sift_f2r_pg_test_chain_write_fail_try()?;
        }
        sift_f2_pg_newlog_write(rel, &rev_blks, &imgs)?;
        Ok(blks[0])
    }
}
pub unsafe fn sift_f2_chain_write(rel: *mut HostRel, s: *const CSiftChainSpec) -> u32 {
    pg_call_res(rel, || unsafe { chain_write_inner(&*rel, &*s) })
}
pub(crate) unsafe fn chain_read_inner(rel: &HostRel, head: u32, spec: &CSiftChainReadSpec) -> Result<(), SiftError> {
    unsafe {
        let what = if spec.what.is_null() {
            "a page chain".to_owned()
        } else {
            core::ffi::CStr::from_ptr(spec.what).to_string_lossy().into_owned()
        };
        let mut bound = SIFT_WALK_EAGER;
        let mut steps = 0u64;
        let mut blk = head;
        let mut img = [0u8; BLCKSZ];
        while blk != INVALID_BLOCK_NUMBER {
            crate::manifest::pg_io::pg_check_interrupts()?;
            steps += 1;
            if steps > bound {
                let nb = u64::from(rel_nblocks(rel)?).max(SIFT_WALK_EAGER);
                bound = nb;
                if steps > bound {
                    return Err(SiftError::corrupt_index(format!(
                        "Block {blk}: {what} loops or runs past the end of the file."
                    )));
                }
            }
            img.copy_from_slice(&**PgBuf::read(rel, blk, Lock::Share)?.page());
            sift_f2_pg_page_expect_try(rel.as_ptr(), img.as_ptr(), blk, spec.ptype, spec.generation, spec.part_id)?;
            let got_magic = u32::from_ne_bytes([
                img[SIFT_PAGE_DATA_OFFSET],
                img[SIFT_PAGE_DATA_OFFSET + 1],
                img[SIFT_PAGE_DATA_OFFSET + 2],
                img[SIFT_PAGE_DATA_OFFSET + 3],
            ]);
            if (spec.magic != 0 && got_magic != spec.magic) || !sift_f2_wire::page::page_sum_ok(&img) {
                return Err(SiftError::corrupt_index(format!(
                    "Block {blk}: the magic or the checksum of {what} is wrong."
                )));
            }
            if !spec.pages.is_null() {
                *spec.pages += 1;
            }
            let mut next = INVALID_BLOCK_NUMBER;
            sift_f2r_pg_chain_page_cb_try(spec.on_page, rel, blk, img.as_mut_ptr(), spec.arg, &mut next)?;
            blk = next;
        }
        Ok(())
    }
}
pub unsafe fn sift_f2_chain_read(rel: &HostRel, head: u32, s: *const CSiftChainReadSpec) {
    pg_call_res(rel.as_ptr(), || unsafe { chain_read_inner(rel, head, &*s) });
}
sift_pg_base::from_zeros!(CSiftPartBulkWriter);
