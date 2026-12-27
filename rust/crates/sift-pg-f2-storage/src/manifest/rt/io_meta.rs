//! Format 2 ReadStream orchestration and metapage/buffer/XLog/standby-recycle
//! runtime, replacing ~580 LOC of `src/host_pg/core_f2_io_meta_pg.c`.

use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_col_am::am_orch::make_sqlstate;
use sift_f2_wire::page::{SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_OFFSET};
use sift_host::SiftError;

use crate::manifest::CSiftExtent;
use crate::manifest::core_io::sift_rs_f2_max_block_no;
use crate::manifest::core_io::sift_rs_f2_meta_seal;
use crate::manifest::core_io::sift_rs_ios_next_range;
use crate::manifest::core_io::sift_rs_ios_next_req;
use crate::manifest::core_io::sift_rs_ios_seek_range;
use crate::manifest::core_walk_meta::sift_rs_f2_check_page_expect;
use crate::manifest::core_walk_meta::sift_rs_f2_validate_store_meta;
use crate::manifest::core_walk_meta::sift_rs_ios_mode_policy;
use crate::manifest::fsm::rt_struct::page_lsn;
use crate::manifest::mf::io::rel_name_str;
use crate::manifest::mf::rt_read::sift_struct_read_meta;
use crate::manifest::pg_io::BUFFER_LOCK_SHARE;
use crate::manifest::pg_io::CSiftXlog;
use crate::manifest::pg_io::GENERIC_XLOG_FULL_IMAGE;
use crate::manifest::pg_io::PgBuf;
use crate::manifest::pg_io::XLOG_PAGE_LIMIT;
use crate::manifest::pg_io::pg_call_res;
use crate::manifest::pg_io::rel_nblocks;
use crate::manifest::pg_io::sift_f2_pg_buf_page;
use crate::manifest::pg_io::sift_f2_pg_buf_unlock_release;
use crate::manifest::pg_io::sift_f2_pg_recovery;
use crate::manifest::pg_io::sift_f2_pg_xlog_finish_try;
use crate::manifest::pg_io::sift_f2_pg_xlog_register_try;
use crate::manifest::pg_io::sift_f2_pg_xlog_start_try;

use crate::abi::consts::{SIFT_FORMAT2_MAJOR, SIFT_PART_ID_ANY};

thread_local! {
    static TRACKED_METADATA: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftBlockReq {
    pub blkno: u32,
    pub logical_page: u32,
    pub slice_first: u32,
    pub slice_count: u16,
    pub tag: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCopySlice {
    pub page_off: u16,
    pub len: u16,
    pub dst_off: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftIoBufMeta {
    pub req_idx: u32,
    pub blkno: u32,
}

#[repr(C)]
#[derive(Debug)]
pub struct CSiftExtentReadStream {
    pub rel: *mut sift_abi::HostRel,
    pub expect_type: u16,
    pub expect_gen: u64,
    pub expect_part_id: u32,
    pub bas: *mut c_void,
    pub paced: bool,
    pub stream: *mut c_void,
    pub extents: *const CSiftExtent,
    pub pagestart: *const u64,
    pub nextents: u32,
    pub ext_cursor: u32,
    pub cur_lpage: u64,
    pub end_lpage: u64,
    pub reqs: *const CSiftBlockReq,
    pub nreqs: u32,
    pub req_cursor: u32,
}

pub use sift_pg_table::types::CSiftNewPageLog;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftPageOpaque {
    ptype: u16,
    flags: u16,
    part_id: u32,
    generation: u64,
}

use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_blk_extend_logged_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_blk_lock;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_blk_new_raw_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_blk_pin_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_extend_zeroed_release_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_ios_close_stream;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_ios_next_buf_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_ios_open_stream_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_ios_pace_and_progress;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_meta_version_now_try;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_nbuffers;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_page_init;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_recycled_failed_before;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_rel_meta_ident;
use crate::manifest::core_f2_wrap_f2r::sift_f2r_pg_xlog_catch_rel;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ios_next_block_cb(
    ios_raw: *mut c_void,
    meta: *mut CSiftIoBufMeta,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (ios, m) = (&mut *ios_raw.cast::<CSiftExtentReadStream>(), &mut *meta);
        let ok = if !ios.reqs.is_null() {
            sift_rs_ios_next_req(
                ios.reqs.cast(),
                ios.nreqs,
                &mut ios.req_cursor,
                &mut m.req_idx,
                &mut m.blkno,
            )
        } else {
            sift_rs_ios_next_range(
                ios.extents,
                ios.pagestart,
                ios.nextents,
                &mut ios.ext_cursor,
                &mut ios.cur_lpage,
                ios.end_lpage,
                &mut m.req_idx,
                &mut m.blkno,
            )
        };
        if ok { m.blkno } else { INVALID_BLOCK_NUMBER }
    }
}

fn ios_begin_stream(
    ios: &mut CSiftExtentReadStream,
    mode: u32,
    nblocks: u64,
) -> Result<(), SiftError> {
    let mut fk = 0u8;
    let mut sk = 0u8;
    let mut paced = false;
    let nb = sift_f2r_pg_nbuffers();
    unsafe { sift_rs_ios_mode_policy(mode, nblocks, nb, &mut fk, &mut paced, &mut sk) };
    ios.paced = paced;
    ios.bas = ptr::null_mut();
    ios.stream = ptr::null_mut();
    let ios_ptr = core::ptr::from_mut(ios).cast::<c_void>();
    unsafe {
        sift_f2r_pg_ios_open_stream_try(ios.rel, fk, sk, ios_ptr, &mut ios.bas, &mut ios.stream)
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_ios_begin_range(
    ios: *mut CSiftExtentReadStream,
    rel: *mut sift_abi::HostRel,
    extents: *const CSiftExtent,
    pagestart: *const u64,
    nextents: u32,
    first_lpage: u64,
    end_lpage: u64,
    expect_type: u32,
    expect_gen: u64,
    expect_part_id: u32,
    mode: u32,
) {
    pg_call_res(rel, || {
        let s = unsafe { &mut *ios };
        unsafe { ptr::write_bytes(ios, 0, 1) };
        s.rel = rel;
        s.expect_type = expect_type as u16;
        s.expect_gen = expect_gen;
        s.expect_part_id = expect_part_id;
        s.extents = extents;
        s.pagestart = pagestart;
        s.nextents = nextents;
        s.ext_cursor = unsafe { sift_rs_ios_seek_range(pagestart, nextents, first_lpage) };
        s.cur_lpage = first_lpage;
        s.end_lpage = end_lpage;
        sift_f2r_pg_ios_pace_and_progress(0, 1);
        ios_begin_stream(s, mode, end_lpage.saturating_sub(first_lpage))
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_ios_begin_reqs(
    ios: *mut CSiftExtentReadStream,
    rel: *mut sift_abi::HostRel,
    reqs: *const CSiftBlockReq,
    nreqs: u32,
    expect_type: u32,
    expect_gen: u64,
    expect_part_id: u32,
    mode: u32,
) {
    pg_call_res(rel, || {
        let s = unsafe { &mut *ios };
        unsafe { ptr::write_bytes(ios, 0, 1) };
        s.rel = rel;
        s.expect_type = expect_type as u16;
        s.expect_gen = expect_gen;
        s.expect_part_id = expect_part_id;
        s.reqs = reqs;
        s.nreqs = nreqs;
        sift_f2r_pg_ios_pace_and_progress(0, nreqs);
        ios_begin_stream(s, mode, u64::from(nreqs))
    });
}

fn ios_next_inner(
    ios: &mut CSiftExtentReadStream,
    meta_out: *mut CSiftIoBufMeta,
) -> Result<i32, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if ios.paced {
            sift_f2r_pg_ios_pace_and_progress(1, 1);
        }
        let mut buf = INVALID_BUFFER;
        let mut m = CSiftIoBufMeta::default();
        if !ios.stream.is_null() {
            sift_f2r_pg_ios_next_buf_try(
                ios.stream,
                ios.rel,
                ios.bas,
                INVALID_BLOCK_NUMBER,
                &mut buf,
                &mut m,
            )?;
            if buf == INVALID_BUFFER {
                return Ok(INVALID_BUFFER);
            }
        } else {
            let blk = sift_rs_ios_next_block_cb(core::ptr::from_mut(ios).cast(), &mut m);
            if blk == INVALID_BLOCK_NUMBER {
                return Ok(INVALID_BUFFER);
            }

            sift_f2r_pg_ios_next_buf_try(ptr::null_mut(), ios.rel, ios.bas, blk, &mut buf, &mut m)?;
        }

        sift_f2r_pg_ios_pace_and_progress(2, 1);
        sift_f2r_pg_blk_lock(buf, BUFFER_LOCK_SHARE);

        let page = sift_f2_pg_buf_page(buf);
        if let Err(e) = page_expect_snap_inner(
            ios.rel,
            page,
            m.blkno,
            ios.expect_type,
            ios.expect_gen,
            ios.expect_part_id,
            0,
        ) {
            sift_f2_pg_buf_unlock_release(buf);
            return Err(e);
        }
        sift_pg_base::guard::write_opt(meta_out, m);
        Ok(buf)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ios_next(
    ios: *mut CSiftExtentReadStream,
    meta: *mut CSiftIoBufMeta,
) -> i32 {
    let s = unsafe { &mut *ios };
    pg_call_res(s.rel, || ios_next_inner(s, meta))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ios_end(ios: *mut CSiftExtentReadStream) {
    let s = unsafe { &mut *ios };
    unsafe { sift_f2r_pg_ios_close_stream(s.stream, s.bas) };
    s.stream = ptr::null_mut();
    s.bas = ptr::null_mut();
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_ios_exec_slices(
    rel: *mut sift_abi::HostRel,
    reqs: *const CSiftBlockReq,
    nreqs: u32,
    slices: *const CSiftCopySlice,
    dst_base: *mut u8,
    expect_type: u32,
    expect_gen: u64,
    expect_part_id: u32,
    mode: u32,
) {
    pg_call_res(rel, || {
        let mut ios = unsafe { core::mem::zeroed::<CSiftExtentReadStream>() };
        ios.rel = rel;
        ios.expect_type = expect_type as u16;
        ios.expect_gen = expect_gen;
        ios.expect_part_id = expect_part_id;
        ios.reqs = reqs;
        ios.nreqs = nreqs;
        sift_f2r_pg_ios_pace_and_progress(0, nreqs);
        ios_begin_stream(&mut ios, mode, u64::from(nreqs))?;
        struct EndIos(*mut CSiftExtentReadStream);
        impl Drop for EndIos {
            fn drop(&mut self) {
                unsafe { sift_ios_end(self.0) };
            }
        }
        let _end = EndIos(&raw mut ios);
        let mut meta = CSiftIoBufMeta::default();
        loop {
            let buf = ios_next_inner(&mut ios, &mut meta)?;
            if buf == INVALID_BUFFER {
                break;
            }
            let r = unsafe { &*reqs.add(meta.req_idx as usize) };
            let page_data = unsafe { sift_f2_pg_buf_page(buf).add(SIFT_PAGE_DATA_OFFSET) };
            let first = r.slice_first as usize;
            let end = first + r.slice_count as usize;
            for s_idx in first..end {
                let sl = unsafe { &*slices.add(s_idx) };
                unsafe {
                    ptr::copy_nonoverlapping(
                        page_data.add(sl.page_off as usize),
                        dst_base.add(sl.dst_off as usize),
                        sl.len as usize,
                    );
                }
            }
            unsafe { sift_f2_pg_buf_unlock_release(buf) };
        }
        Ok(())
    });
}

/* ---- Meta, block, standby-recycle, and GenericXLog helpers (`core/f2/meta.h`) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_page_init_part(
    page: *mut u8,
    ptype: u32,
    generation: u64,
    part_id: u32,
) {
    unsafe {
        sift_f2r_pg_page_init(page, ptype as u16, generation);
        (*page.add(SIFT_PAGE_SPECIAL_OFFSET).cast::<CSiftPageOpaque>()).part_id = part_id;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blk_pin(rel: *mut sift_abi::HostRel, blk: u32) -> i32 {
    pg_call_res(rel, || {
        if blk == INVALID_BLOCK_NUMBER {
            return Err(SiftError::CorruptIndex {
                msg: format!("A link names the invalid block number {blk}."),
                detail: String::new(),
            });
        }
        let mut buf = INVALID_BUFFER;
        unsafe { sift_f2r_pg_blk_pin_try(rel, blk, &mut buf) }?;
        Ok(buf)
    })
}

pub(crate) fn blk_read_inner(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    lockmode: c_int,
) -> Result<i32, SiftError> {
    if blk == INVALID_BLOCK_NUMBER {
        return Err(SiftError::CorruptIndex {
            msg: format!("A link names the invalid block number {blk}."),
            detail: String::new(),
        });
    }
    let mut buf = INVALID_BUFFER;
    unsafe { sift_f2r_pg_blk_pin_try(rel, blk, &mut buf) }?;
    sift_f2r_pg_blk_lock(buf, lockmode);
    Ok(buf)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blk_read(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    lockmode: c_int,
) -> i32 {
    pg_call_res(rel, || blk_read_inner(rel, blk, lockmode))
}

pub fn blk_new_inner(rel: *mut sift_abi::HostRel, blk: u32) -> Result<i32, SiftError> {
    sift_pg_base::guard::host_out(INVALID_BUFFER, |output, eb| unsafe {
        sift_f2r_pg_blk_new_raw_try(rel, blk, output, eb)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blk_new(rel: *mut sift_abi::HostRel, blk: u32) -> i32 {
    pg_call_res(rel, || blk_new_inner(rel, blk))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blk_covered(
    rel: *mut sift_abi::HostRel,
    blks: *const u32,
    n: c_int,
) -> bool {
    if n == 0 {
        return true;
    }
    pg_call_res(rel, || {
        let last = unsafe { sift_rs_f2_max_block_no(blks, n) };
        Ok(last < rel_nblocks(rel)?)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blk_cover(rel: *mut sift_abi::HostRel, blks: *const u32, n: c_int) {
    if n == 0 {
        return;
    }
    pg_call_res(rel, || {
        let last = unsafe { sift_rs_f2_max_block_no(blks, n) };
        if last >= rel_nblocks(rel)? {
            unsafe { sift_f2r_pg_extend_zeroed_release_try(rel, last + 1) }?;
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blk_extend_logged(rel: *mut sift_abi::HostRel, nblocks: u32) {
    pg_call_res(rel, || {
        if rel_nblocks(rel)? >= nblocks {
            return Ok(());
        }
        unsafe { sift_f2r_pg_blk_extend_logged_try(rel, nblocks) }
    });
}

pub fn standby_recycled_inner(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    stamp: u64,
    snap_manifest_ver: u64,
) -> Result<bool, SiftError> {
    if !sift_f2_pg_recovery() {
        return Ok(false);
    }
    if snap_manifest_ver != 0 {
        let held = unsafe { sift_struct_read_meta(rel) };
        let mut now = 0u64;
        let got = sift_pg_base::guard::host_out(false, |output, eb| unsafe {
            sift_f2r_pg_meta_version_now_try(rel, held, &mut now, output, eb)
        })?;
        if got {
            return Ok(now != snap_manifest_ver);
        }
    }
    Ok(!unsafe { sift_f2r_pg_recycled_failed_before(rel, blk, stamp) })
}

pub unsafe extern "C" fn sift_standby_recycled(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    stamp: u64,
    snap_manifest_ver: u64,
) -> bool {
    pg_call_res(rel, || {
        standby_recycled_inner(rel, blk, stamp, snap_manifest_ver)
    })
}

pub(crate) fn page_expect_snap_inner(
    rel: *mut sift_abi::HostRel,
    page: *const u8,
    blk: u32,
    ptype: u16,
    generation: u64,
    part_id: u32,
    snap_manifest_ver: u64,
) -> Result<(), SiftError> {
    let rc =
        unsafe { sift_rs_f2_check_page_expect(page, ptype, generation, part_id, SIFT_PART_ID_ANY) };
    if rc == 0 {
        return Ok(());
    }
    let lsn = unsafe { page_lsn(page) };
    if standby_recycled_inner(rel, blk, lsn, snap_manifest_ver)? {
        return Err(SiftError::HostSqlState {
            sqlstate: make_sqlstate(b'4', b'0', b'0', b'0', b'1') as u32,
            msg: format!(
                "sift index \"{}\": a page was recycled during the scan, retry",
                rel_name_str(rel)
            ),
            detail: format!(
                "Block {blk}, expected page type {ptype} generation {generation}; manifest {snap_manifest_ver}."
            ),
            hint:
                "Set hot_standby_feedback = on, or keep sift.standby_conflicts on at the primary."
                    .to_owned(),
        });
    }
    if rc == 1 {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blk} has an invalid page layout."),
            detail: String::new(),
        });
    }
    let o = unsafe { &*page.add(SIFT_PAGE_SPECIAL_OFFSET).cast::<CSiftPageOpaque>() };
    Err(SiftError::CorruptIndex {
        msg: format!(
            "Block {blk}: expected page type {ptype} of partition {part_id}, found type {} of partition {} generation {}.",
            o.ptype, o.part_id, o.generation
        ),
        detail: String::new(),
    })
}

pub(crate) unsafe fn sift_page_expect_snap(
    rel: *mut sift_abi::HostRel,
    page: *const u8,
    blk: u32,
    ptype: u32,
    generation: u64,
    part_id: u32,
    snap_manifest_ver: u64,
) {
    pg_call_res(rel, || {
        page_expect_snap_inner(
            rel,
            page,
            blk,
            ptype as u16,
            generation,
            part_id,
            snap_manifest_ver,
        )
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_page_expect(
    rel: *mut sift_abi::HostRel,
    page: *const u8,
    blk: u32,
    ptype: u32,
    generation: u64,
    part_id: u32,
) {
    unsafe { sift_page_expect_snap(rel, page, blk, ptype, generation, part_id, 0) };
}

pub(crate) fn store_open_meta_inner(
    rel: *mut sift_abi::HostRel,
    page: *const u8,
    am: u32,
    min_size: usize,
    for_write: bool,
) -> Result<*const c_void, SiftError> {
    let hdr = unsafe { page.add(SIFT_PAGE_DATA_OFFSET) };
    let fmt_major = u16::from_ne_bytes(unsafe { *hdr.add(4).cast::<[u8; 2]>() });
    let struct_size = u16::from_ne_bytes(unsafe { *hdr.add(10).cast::<[u8; 2]>() }) as usize;
    let need_ident = fmt_major != SIFT_FORMAT2_MAJOR || struct_size < min_size;
    let mut is_tbl = false;
    let mut ident = c"".as_ptr();
    unsafe { sift_f2r_pg_rel_meta_ident(rel, need_ident, &mut is_tbl, &mut ident) };
    let rname = unsafe { crate::manifest::pg_io::sift_f2_pg_rel_name(rel) };
    unsafe {
        sift_rs_f2_validate_store_meta(page, am as u16, min_size, for_write, rname, is_tbl, ident)
    }?;
    Ok(hdr.cast::<c_void>())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_open_meta(
    rel: *mut sift_abi::HostRel,
    page: *const u8,
    am: u32,
    min_size: usize,
    for_write: bool,
) -> *const c_void {
    pg_call_res(rel, || {
        store_open_meta_inner(rel, page, am, min_size, for_write)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_seal(page: *mut u8, struct_size: usize) {
    unsafe { sift_rs_f2_meta_seal(page, struct_size) };
}

pub unsafe fn sift_f2_track_metadata(rel: *mut sift_abi::HostRel) -> *mut c_void {
    TRACKED_METADATA.with(|c| c.replace(rel.cast()))
}

pub(crate) fn finish_xlog(x: &mut CSiftXlog) -> Result<(), SiftError> {
    unsafe { host_result!(sift_f2_pg_xlog_finish_try(x)) }?;
    let tracked = TRACKED_METADATA.with(Cell::get);
    if !tracked.is_null() && tracked == x.index.cast() {
        crate::host::sift_maint_written(x.n as u64 * sift_abi::SIFT_RS_BLCKSZ as u64);
    }
    Ok(())
}

pub fn xlog_done_inner(x: &mut CSiftXlog) -> Result<(), SiftError> {
    finish_xlog(x)?;
    unsafe { crate::manifest::core_f2::sift_xlog_release(x) };
    Ok(())
}

pub fn newlog_end_inner(nl: &mut CSiftNewPageLog) -> Result<(), SiftError> {
    if nl.x.n == 0 {
        return Ok(());
    }
    xlog_done_inner(&mut nl.x)?;
    nl.x.n = 0;
    Ok(())
}

pub fn newlog_page_inner(nl: &mut CSiftNewPageLog, blk: u32) -> Result<*mut u8, SiftError> {
    if nl.x.n == XLOG_PAGE_LIMIT {
        xlog_done_inner(&mut nl.x)?;
        nl.x.n = 0;
    }
    if nl.x.n == 0 {
        unsafe { sift_f2_pg_xlog_start_try(nl.index, &mut nl.x) }?;
    }
    let b = PgBuf::new_blk(nl.index, blk)?;
    let raw = b.buf;
    let mut p = ptr::null_mut();
    let r =
        unsafe { sift_f2_pg_xlog_register_try(&mut nl.x, raw, GENERIC_XLOG_FULL_IMAGE, &mut p) };
    if r.is_ok() {
        let _ = b.into_raw();
    }
    r?;
    Ok(p)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xlog_done(x: *mut CSiftXlog) {
    let xl = unsafe { &mut *x };
    pg_call_res(xl.index, || xlog_done_inner(xl));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xlog_catch_release(x: *mut CSiftXlog, holdoff: u32, extra: i32) {
    unsafe { sift_f2r_pg_xlog_catch_rel(x, holdoff, extra) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_newlog_end(l: *mut CSiftNewPageLog) {
    let nl = unsafe { &mut *l };
    if nl.x.n == 0 {
        return;
    }
    pg_call_res(nl.index, || newlog_end_inner(nl));
}

pub(crate) unsafe fn newlog_write_inner(
    rel: *mut sift_abi::HostRel,
    blks: *const u32,
    imgs: *const u8,
    n: c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut nl = CSiftNewPageLog {
            index: rel,
            x: CSiftXlog::default(),
        };
        struct NewLogGuard<'a>(&'a mut CSiftNewPageLog);
        impl Drop for NewLogGuard<'_> {
            fn drop(&mut self) {
                if self.0.x.n > 0 || !self.0.x.state.is_null() {
                    crate::manifest::pg_io::sift_f2_pg_xlog_abort(&mut self.0.x);
                    crate::manifest::pg_io::sift_f2_pg_xlog_release_except(
                        &mut self.0.x,
                        INVALID_BUFFER,
                    );
                }
            }
        }
        let guard = NewLogGuard(&mut nl);
        for i in 0..n.max(0) as usize {
            if guard.0.x.n == XLOG_PAGE_LIMIT {
                xlog_done_inner(&mut guard.0.x)?;
                guard.0.x.n = 0;
            }
            if guard.0.x.n == 0 {
                crate::manifest::pg_io::sift_f2_pg_xlog_start_try(guard.0.index, &mut guard.0.x)?;
            }
            let blk = *blks.add(i);
            let b = PgBuf::new_blk(guard.0.index, blk)?;
            let raw = b.buf;
            let mut p = ptr::null_mut();
            let r = crate::manifest::pg_io::sift_f2_pg_xlog_register_try(
                &mut guard.0.x,
                raw,
                GENERIC_XLOG_FULL_IMAGE,
                &mut p,
            );
            if r.is_ok() {
                let _ = b.into_raw();
            }
            r?;

            ptr::copy_nonoverlapping(
                imgs.add(i * sift_abi::SIFT_RS_BLCKSZ),
                p,
                sift_abi::SIFT_RS_BLCKSZ,
            );
        }
        if guard.0.x.n > 0 {
            xlog_done_inner(&mut guard.0.x)?;
            guard.0.x.n = 0;
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_newlog_page(l: *mut CSiftNewPageLog, blk: u32) -> *mut u8 {
    let nl = unsafe { &mut *l };
    pg_call_res(nl.index, || newlog_page_inner(nl, blk))
}
