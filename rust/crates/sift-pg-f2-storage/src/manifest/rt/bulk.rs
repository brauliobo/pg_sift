//! Format 2 bulk page writers, fresh bulk runs, and chain page I/O runtime,
//! replacing `src/host_pg/core_f2_bulk_pg.c` (484 LOC -> ~95 LOC PG leaves).

use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::f2::manifest::fsm::check::sift_rs_fsm_reusable_blocks;
use crate::f2::manifest::{sift_r3_current_mcxt, sift_r3_pfree, try_alloc};
use crate::manifest::CSiftExtent;
use crate::manifest::core_io::sift_page_sum_ok;
use crate::manifest::core_io::sift_rs_bulk_run_fresh;
use crate::manifest::core_io::sift_rs_bulk_run_sort_extents;
use crate::manifest::fsm::rt::CtxGuard;
use crate::manifest::fsm::rt::alloc_inner;
use crate::manifest::fsm::rt::alloc_reused_locked_inner;
use crate::manifest::fsm::rt::ctx_exclusive_inner;
use crate::manifest::fsm::rt::ctx_open_shared_inner;
use crate::manifest::fsm::rt::high_water_check_inner;
use crate::manifest::fsm::rt::set_high_water_inner;
use crate::manifest::fsm::rt::sift_fsm_high_water;
use crate::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::manifest::pg_io::BUFFER_LOCK_SHARE;
use crate::manifest::pg_io::PgBuf;
use crate::manifest::pg_io::PgXlog;
use crate::manifest::pg_io::pg_call_res;
use crate::manifest::pg_io::rel_nblocks;
use crate::manifest::pg_io::sift_f2_pg_buf_unlock_release;
use crate::manifest::pg_io::sift_f2_pg_newlog_write_try;
use crate::manifest::pg_io::sift_f2_pg_page_expect_try;
use crate::manifest::pg_io::sift_f2_pg_rel_locator;

use crate::abi::consts::MAX_BLOCK_NUMBER;
use crate::f2::consts::SIFT_BULK_PAGES;
use crate::f2::manifest::common::SIFT_WALK_EAGER;

thread_local! {
    static BULK_BUILDING_RELID: Cell<u32> = const { Cell::new(0) };
}

#[repr(C)]
#[derive(Debug)]
pub struct CSiftPartBulkWriter {
    pub rel: *mut HostRel,
    pub n: c_int,
    pub limit: c_int,
    pub buf: [i32; SIFT_BULK_PAGES as usize],
    pub page: *mut u8,
}

#[repr(C)]
#[derive(Debug)]
pub struct CSiftBulkRun {
    pub state: *mut c_void,
    pub fresh: *mut CSiftExtent,
    pub nfresh: c_int,
    pub written: bool,
}

pub type SiftPagesFillFn =
    unsafe extern "C" fn(img: *mut c_char, p: c_int, blks: *const u32, n: c_int, arg: *mut c_void);
pub type SiftBlkAllocFn = unsafe extern "C" fn(rel: *mut HostRel, arg: *mut c_void) -> u32;
pub type SiftChainFillFn =
    unsafe extern "C" fn(img: *mut c_char, from: c_int, cnt: c_int, next: u32, arg: *mut c_void);
pub type SiftChainPageFn =
    unsafe extern "C" fn(rel: *mut HostRel, blk: u32, page: *mut u8, arg: *mut c_void) -> u32;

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

use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_alloc_io_aligned_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_blk_alloc_cb_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_bulk_abort_holdoff;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_bulk_limit;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_bulk_note_written;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_bulk_rel_flags;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_chain_fill_cb_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_chain_page_cb_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_ext_lock_zero_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_ext_prepare_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_ext_release;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_extend_zeroed_release_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_log_pages_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_pages_fill_cb_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_smgr_bulk_finish_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_smgr_bulk_get_buf_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_smgr_bulk_start_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_smgr_bulk_write_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_smgr_extend_gap_and_run_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_test_bulk_extent_fail_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_test_chain_write_fail_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_test_disk_full_try;

/* ---- Bulk buffered page writer (`bulk_io.h`) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_extend(rel: *mut HostRel, ext: *const CSiftExtent, next: c_int) {
    pg_call_res(rel, || unsafe { bulk_extend_inner(rel, ext, next) })
}

pub unsafe fn bulk_extend_inner(
    rel: *mut HostRel,
    ext: *const CSiftExtent,
    next: c_int,
) -> Result<(), SiftError> {
    let mut end = 0u32;
    for &e in unsafe { sift_pg_base::guard::opt_slice(ext, next.max(0) as usize) } {
        end = end.max(e.start.wrapping_add(e.nblocks));
    }
    if end > rel_nblocks(rel)? {
        unsafe { sift_f2r_pg_extend_zeroed_release_try(rel, end) }?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_begin(w: *mut CSiftPartBulkWriter, rel: *mut HostRel) {
    unsafe {
        ptr::write_bytes(w, 0, 1);
        (*w).rel = rel;
        (*w).limit = sift_f2r_pg_bulk_limit();
    }
}

pub fn bulk_end_inner(w: &mut CSiftPartBulkWriter) -> Result<(), SiftError> {
    let n = w.n;
    if n > 0 {
        unsafe { sift_f2r_pg_log_pages_try(w.rel, w.buf.as_ptr(), w.page, n) }?;
    }
    for i in 0..n.max(0) as usize {
        unsafe { sift_f2_pg_buf_unlock_release(w.buf[i]) };
    }
    w.n = 0;
    if !w.page.is_null() {
        unsafe { sift_r3_pfree(w.page) };
        w.page = ptr::null_mut();
    }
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
    pg_call_res(bw.rel, || unsafe { bulk_page_inner(bw, blk) })
}

pub unsafe fn bulk_page_inner(
    bw: &mut CSiftPartBulkWriter,
    blk: u32,
) -> Result<*mut u8, SiftError> {
    if bw.n == bw.limit {
        bulk_end_inner(bw)?;
    }
    if bw.page.is_null() {
        unsafe { sift_f2r_pg_alloc_io_aligned_try(bw.limit, &mut bw.page) }?;
    }
    let b = PgBuf::new_blk(bw.rel, blk)?;
    let idx = bw.n as usize;
    bw.buf[idx] = b.into_raw();
    let slot = unsafe { bw.page.add(idx * BLCKSZ) };
    unsafe { ptr::write_bytes(slot, 0, BLCKSZ) };
    bw.n += 1;
    Ok(slot)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_abort(w: *mut CSiftPartBulkWriter, holdoff: u32) {
    let bw = unsafe { &mut *w };
    unsafe { sift_f2r_pg_bulk_abort_holdoff(bw.rel, bw.n, holdoff) };
    for i in 0..bw.n.max(0) as usize {
        unsafe { sift_f2_pg_buf_unlock_release(bw.buf[i]) };
    }
    bw.n = 0;
    if !bw.page.is_null() {
        unsafe { sift_r3_pfree(bw.page) };
        bw.page = ptr::null_mut();
    }
}

/* ---- Fresh bulk runs (`bulk_run.h`) ---- */

#[unsafe(no_mangle)]
pub extern "C" fn sift_bulk_run_set_building(relid: u32) -> u32 {
    BULK_BUILDING_RELID.with(|c| c.replace(relid))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_file_private(rel: *mut HostRel) -> bool {
    let (mut local, mut priv_f, mut relid) = (false, false, 0u32);
    unsafe { sift_f2r_pg_bulk_rel_flags(rel, &mut local, &mut priv_f, &mut relid) };
    priv_f
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_eligible(rel: *mut HostRel) -> bool {
    let (mut local, mut priv_f, mut relid) = (false, false, 0u32);
    unsafe { sift_f2r_pg_bulk_rel_flags(rel, &mut local, &mut priv_f, &mut relid) };
    let bld = BULK_BUILDING_RELID.with(Cell::get);
    !local && (priv_f || (bld != 0 && relid == bld))
}

fn bulk_run_start_fresh_inner(
    rel: *mut HostRel,
    ext: &[CSiftExtent],
) -> Result<*mut CSiftBulkRun, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if ext.is_empty() || !sift_bulk_run_eligible(rel) {
            return Ok(ptr::null_mut());
        }
        let fresh: *mut CSiftExtent = try_alloc(
            sift_r3_current_mcxt(),
            ext.len() * size_of::<CSiftExtent>(),
            false,
            false,
        )?
        .cast();
        sift_pg_base::guard::write_slice(fresh, ext.as_ref());
        let run: *mut CSiftBulkRun = try_alloc(
            sift_r3_current_mcxt(),
            size_of::<CSiftBulkRun>(),
            true,
            false,
        )?
        .cast();
        let state = sift_f2r_pg_smgr_bulk_start_try(rel)?;

        (*run).fresh = fresh;
        (*run).nfresh = ext.len() as c_int;
        (*run).state = state;

        Ok(run)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_start_fresh(
    rel: *mut HostRel,
    ext: *const CSiftExtent,
    next: c_int,
) -> *mut CSiftBulkRun {
    if next <= 0 {
        return ptr::null_mut();
    }
    pg_call_res(rel, || {
        let sl = unsafe { core::slice::from_raw_parts(ext, next as usize) };
        bulk_run_start_fresh_inner(rel, sl)
    })
}

fn alloc_bulk_extent_inner(
    rel: *mut HostRel,
    want_blocks: u32,
    out: &mut CSiftExtent,
    run_out: *mut *mut CSiftBulkRun,
    empty_only: bool,
) -> Result<bool, SiftError> {
    let (mut local, mut _priv_f, mut _relid) = (false, false, 0u32);
    unsafe { sift_f2r_pg_bulk_rel_flags(rel, &mut local, &mut _priv_f, &mut _relid) };
    if want_blocks == 0 || local {
        *out = if want_blocks > 0 {
            alloc_inner(rel, want_blocks)?
        } else {
            CSiftExtent::default()
        };
        if !run_out.is_null() {
            unsafe { *run_out = ptr::null_mut() };
        }
        return Ok(true);
    }
    unsafe { sift_f2r_pg_ext_prepare_try(rel) }?;
    let mut cg = CtxGuard(unsafe { ctx_open_shared_inner(rel)? });
    let mut reused = CSiftExtent::default();
    if !empty_only
        && !run_out.is_null()
        && unsafe { alloc_reused_locked_inner(&mut cg.0, want_blocks, &mut reused)? }
    {
        drop(cg);
        *out = reused;
        unsafe { *run_out = ptr::null_mut() };
        return Ok(true);
    }
    if empty_only {
        let reusable = sift_pg_base::guard::host_out(0u64, |output, eb| unsafe {
            sift_rs_fsm_reusable_blocks(rel, output, eb)
        })?;
        if reusable != 0 {
            return Ok(false);
        }
    }
    struct ExtUnlock(*mut c_void);
    impl Drop for ExtUnlock {
        fn drop(&mut self) {
            unsafe { sift_f2r_pg_ext_release(self.0.cast()) };
        }
    }
    ctx_exclusive_inner(&mut cg.0)?;
    let hw = unsafe { sift_fsm_high_water(&mut cg.0) };

    let _ext_guard = ExtUnlock(rel.cast());
    let eof = sift_pg_base::guard::host_out(0u32, |eof, eb| unsafe {
        sift_f2r_pg_ext_lock_zero_try(rel, hw, want_blocks, eof, eb)
    })?;
    high_water_check_inner(eof, want_blocks)?;
    sift_f2r_pg_test_bulk_extent_fail_try()?;
    let mut x = PgXlog::start(rel, cg.0.buf0)?;
    set_high_water_inner(&cg.0, &mut x.raw, eof + want_blocks)?;
    x.finish()?;
    drop(_ext_guard);
    drop(cg);
    if eof > hw {
        unsafe { sift_fsm_note_orphans(sift_f2_pg_rel_locator(rel)) };
    }
    *out = CSiftExtent {
        start: eof,
        nblocks: want_blocks,
    };
    if !run_out.is_null() {
        let r = if unsafe { sift_bulk_run_eligible(rel) } {
            bulk_run_start_fresh_inner(rel, core::slice::from_ref(out))?
        } else {
            ptr::null_mut()
        };
        unsafe { *run_out = r };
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
    pg_call_res(rel, || {
        let _ = alloc_bulk_extent_inner(rel, want_blocks, unsafe { &mut *out }, run_out, false)?;
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_try_bulk_extent(
    rel: *mut HostRel,
    want_blocks: u32,
    out: *mut CSiftExtent,
) -> bool {
    pg_call_res(rel, || {
        alloc_bulk_extent_inner(
            rel,
            want_blocks,
            unsafe { &mut *out },
            ptr::null_mut(),
            true,
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_begin(
    rel: *mut HostRel,
    ext: *const CSiftExtent,
    next: c_int,
) -> *mut CSiftBulkRun {
    pg_call_res(rel, || unsafe { bulk_run_begin_inner(rel, ext, next) })
}

pub unsafe fn bulk_run_begin_inner(
    rel: *mut HostRel,
    ext: *const CSiftExtent,
    next: c_int,
) -> Result<*mut CSiftBulkRun, SiftError> {
    if next <= 0 || !unsafe { sift_bulk_run_eligible(rel) } {
        return Ok(ptr::null_mut());
    }

    let mut sorted = unsafe { core::slice::from_raw_parts(ext, next as usize) }.to_vec();
    let mut max_end = 0u32;
    unsafe {
        sift_rs_bulk_run_sort_extents(
            sorted.as_mut_ptr(),
            sorted.len() as i32,
            MAX_BLOCK_NUMBER,
            &mut max_end,
        )
    }?;
    unsafe { host_result!(sift_f2r_pg_test_disk_full_try(max_end)) }?;
    let mut fresh = Vec::with_capacity(sorted.len());
    for e in &sorted {
        let start = e.start;
        let end = start + e.nblocks;
        if rel_nblocks(rel)? >= end {
            continue;
        }

        let (fs, fn_) = sift_pg_base::guard::host_out((0u32, 0u32), |(fs, fn_), eb| unsafe {
            sift_f2r_pg_smgr_extend_gap_and_run_try(rel, start, end, fs, fn_, eb)
        })?;
        if fn_ > 0 {
            fresh.push(CSiftExtent {
                start: fs,
                nblocks: fn_,
            });
        }
    }
    if fresh.is_empty() {
        return Ok(ptr::null_mut());
    }
    bulk_run_start_fresh_inner(rel, &fresh)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_fresh(run: *const CSiftBulkRun, blk: u32) -> bool {
    let r = unsafe { &*run };
    unsafe { sift_rs_bulk_run_fresh(r.fresh, r.nfresh, blk) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_page(run: *mut CSiftBulkRun) -> *mut u8 {
    pg_call_res(ptr::null_mut(), || unsafe { bulk_run_page_inner(run) })
}

pub unsafe fn bulk_run_page_inner(run: *mut CSiftBulkRun) -> Result<*mut u8, SiftError> {
    let p = unsafe { sift_f2r_pg_smgr_bulk_get_buf_try((*run).state) }?;
    unsafe { ptr::write_bytes(p, 0, BLCKSZ) };
    Ok(p)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_write(run: *mut CSiftBulkRun, blk: u32, page: *mut u8) {
    pg_call_res(ptr::null_mut(), || unsafe {
        bulk_run_write_inner(run, blk, page)
    })
}

pub unsafe fn bulk_run_write_inner(
    run: *mut CSiftBulkRun,
    blk: u32,
    page: *mut u8,
) -> Result<(), SiftError> {
    unsafe { host_result!(sift_f2r_pg_test_disk_full_try(blk + 1)) }?;
    unsafe { sift_f2r_pg_smgr_bulk_write_try((*run).state, blk, page) }?;
    unsafe { (*run).written = true };
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_abort(run: *mut CSiftBulkRun) {
    let r = unsafe { &mut *run };
    if r.written {
        let mut eb = SiftErrBuf::zeroed();
        unsafe {
            let _ = sift_f2r_pg_smgr_bulk_finish_try(r.state, true, &mut eb);
        }
    }
    unsafe {
        sift_r3_pfree(r.fresh);
        sift_r3_pfree(run);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bulk_run_end(run: *mut CSiftBulkRun) {
    pg_call_res(ptr::null_mut(), || unsafe { bulk_run_end_inner(run) })
}

pub unsafe fn bulk_run_end_inner(run: *mut CSiftBulkRun) -> Result<(), SiftError> {
    let r = unsafe { &mut *run };
    unsafe { host_result!(sift_f2r_pg_smgr_bulk_finish_try(r.state, false)) }?;
    unsafe {
        sift_r3_pfree(r.fresh);
        sift_r3_pfree(run);
    }
    Ok(())
}

/* ---- Chain page I/O (`chain_io.h`) ---- */

pub(crate) unsafe fn pages_write_inner(
    rel: *mut HostRel,
    blks: *const u32,
    n: c_int,
    fill: SiftPagesFillFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    if n <= 0 {
        return Ok(());
    }
    let nu = n as usize;
    let mut rev_blks = Vec::with_capacity(nu);
    let mut imgs = vec![0u8; nu * BLCKSZ];
    for i in 0..nu {
        let p = (nu - 1 - i) as c_int;
        rev_blks.push(unsafe { *blks.add(p as usize) });
        unsafe {
            sift_f2r_pg_pages_fill_cb_try(fill, imgs.as_mut_ptr().add(i * BLCKSZ), p, blks, n, arg)
        }?;
        sift_f2r_pg_test_chain_write_fail_try()?;
    }
    unsafe { sift_f2_pg_newlog_write_try(rel, rev_blks.as_ptr(), imgs.as_ptr(), n) }
}

#[unsafe(no_mangle)]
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
    pg_call_res(rel, || unsafe {
        pages_write_inner(rel, blks, n, fill, arg)
    });
}

pub(crate) unsafe fn chain_write_inner(
    rel: *mut HostRel,
    spec: &CSiftChainSpec,
) -> Result<u32, SiftError> {
    if spec.n <= 0 {
        return Ok(INVALID_BLOCK_NUMBER);
    }
    let npages = (spec.n as usize).div_ceil(spec.cap as usize);
    let mut blks = Vec::with_capacity(npages);
    for _ in 0..npages {
        let mut b = INVALID_BLOCK_NUMBER;
        unsafe { sift_f2r_pg_blk_alloc_cb_try(spec.alloc, rel, spec.alloc_arg, &mut b) }?;
        blks.push(b);
    }
    let mut rev_blks = Vec::with_capacity(npages);
    let mut imgs = vec![0u8; npages * BLCKSZ];
    for i in 0..npages {
        let p = npages - 1 - i;
        let from = (p * spec.cap as usize) as c_int;
        let cnt = (spec.n - from).min(spec.cap);
        let next = if p + 1 < npages {
            blks[p + 1]
        } else {
            INVALID_BLOCK_NUMBER
        };
        rev_blks.push(blks[p]);
        unsafe {
            sift_f2r_pg_chain_fill_cb_try(
                spec.fill,
                imgs.as_mut_ptr().add(i * BLCKSZ),
                from,
                cnt,
                next,
                spec.arg,
            )
        }?;
        sift_f2r_pg_test_chain_write_fail_try()?;
    }
    unsafe { sift_f2_pg_newlog_write_try(rel, rev_blks.as_ptr(), imgs.as_ptr(), npages as c_int) }?;
    Ok(blks[0])
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_chain_write(rel: *mut HostRel, s: *const CSiftChainSpec) -> u32 {
    pg_call_res(rel, || unsafe { chain_write_inner(rel, &*s) })
}

pub(crate) unsafe fn chain_read_inner(
    rel: *mut HostRel,
    head: u32,
    spec: &CSiftChainReadSpec,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let what = if spec.what.is_null() {
            "a page chain".to_owned()
        } else {
            core::ffi::CStr::from_ptr(spec.what)
                .to_string_lossy()
                .into_owned()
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
                    return Err(SiftError::CorruptIndex {
                        msg: format!("Block {blk}: {what} loops or runs past the end of the file."),
                        detail: String::new(),
                    });
                }
            }
            {
                let buf = PgBuf::read(rel, blk, BUFFER_LOCK_SHARE)?;
                img.copy_from_slice(buf.bytes());
            }

            sift_f2_pg_page_expect_try(
                rel,
                img.as_ptr(),
                blk,
                spec.ptype,
                spec.generation,
                spec.part_id,
            )?;
            let got_magic = u32::from_ne_bytes([
                img[SIFT_PAGE_DATA_OFFSET],
                img[SIFT_PAGE_DATA_OFFSET + 1],
                img[SIFT_PAGE_DATA_OFFSET + 2],
                img[SIFT_PAGE_DATA_OFFSET + 3],
            ]);
            if (spec.magic != 0 && got_magic != spec.magic) || !sift_page_sum_ok(img.as_ptr()) {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {blk}: the magic or the checksum of {what} is wrong."),
                    detail: String::new(),
                });
            }
            if !spec.pages.is_null() {
                *spec.pages += 1;
            }
            let mut next = INVALID_BLOCK_NUMBER;

            sift_f2r_pg_chain_page_cb_try(
                spec.on_page,
                rel,
                blk,
                img.as_mut_ptr(),
                spec.arg,
                &mut next,
            )?;
            blk = next;
        }
        Ok(())
    }
}

pub unsafe fn sift_f2_chain_read(rel: *mut HostRel, head: u32, s: *const CSiftChainReadSpec) {
    pg_call_res(rel, || unsafe { chain_read_inner(rel, head, &*s) });
}
