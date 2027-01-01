use crate::abi::consts::{SIFT_FORMAT2_MAJOR, SIFT_PART_ID_ANY};
use crate::f2::manifest::edit::{PgBuf, PgXlog};
use crate::manifest::CSiftExtent;
use crate::manifest::core_walk_meta::sift_rs_ios_mode_policy;
use crate::manifest::mf::io::rel_name_str;
use crate::manifest::mf::rt_read::sift_struct_read_meta;
use crate::manifest::pg_io::{
    BUFFER_LOCK_SHARE, CSiftXlog, GENERIC_XLOG_FULL_IMAGE, XLOG_PAGE_LIMIT, pg_call_res, rel_nblocks,
    sift_f2_pg_buf_page, sift_f2_pg_buf_unlock_release, sift_f2_pg_recovery, sift_f2_pg_xlog_finish_try,
    sift_f2_pg_xlog_register_try, sift_f2_pg_xlog_start_try,
};
use crate::storage::col_delta::cd_corrupt;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_col_am::am_orch::make_sqlstate;
use sift_f2_manifest::io::{extent_stream_next_range, extent_stream_next_req, extent_stream_seek};
use sift_f2_wire::page::{BLCKSZ, PgPageHeader, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_OFFSET};
use sift_host::{RelHandle, SiftError, SiftErrorKind};
use sift_page::{PageAt, PageId, PageSource as _, PinnedPage as _, payload};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::pages::PgPages;
use sift_pg_base::zero::FromZeros;
use std::ffi::CString;
sift_pg_base::pg_backend_local! {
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
sift_pg_base::from_zeros!(CSiftBlockReq);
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
sift_pg_base::from_zeros!(CSiftIoBufMeta);
#[repr(C)]
#[derive(Debug)]
pub struct CSiftExtentReadStream {
    rel: *mut sift_abi::HostRel,
    expect_type: u16,
    expect_gen: u64,
    expect_part_id: u32,
    bas: *mut sift_pg_sys::pg::BufferAccessStrategyData,
    paced: bool,
    stream: *mut sift_abi::HostReadStream,
    extents: *const CSiftExtent,
    pagestart: *const u64,
    nextents: u32,
    ext_cursor: u32,
    cur_lpage: u64,
    end_lpage: u64,
    reqs: *const CSiftBlockReq,
    nreqs: u32,
    req_cursor: u32,
}
sift_pg_base::from_zeros!(CSiftExtentReadStream);
use crate::manifest::core_f2_wrap_f2r::{
    sift_f2r_pg_blk_extend_logged_try, sift_f2r_pg_blk_lock, sift_f2r_pg_blk_new_raw_try, sift_f2r_pg_blk_pin_try,
    sift_f2r_pg_extend_zeroed_release_try, sift_f2r_pg_ios_close_stream, sift_f2r_pg_ios_next_buf_try,
    sift_f2r_pg_ios_open_stream_try, sift_f2r_pg_ios_pace_and_progress, sift_f2r_pg_meta_version_now_try,
    sift_f2r_pg_nbuffers, sift_f2r_pg_recycled_failed_before, sift_f2r_pg_xlog_catch_rel,
};
pub use sift_pg_table::types::CSiftNewPageLog;
pub unsafe extern "C" fn sift_rs_ios_next_block_cb(ios_raw: *mut c_void, meta: *mut CSiftIoBufMeta) -> u32 {
    unsafe {
        let ios = &mut *ios_raw.cast::<CSiftExtentReadStream>();
        let next = if !ios.reqs.is_null() {
            let mut cursor = ios.req_cursor as usize;
            let next = extent_stream_next_req(opt_slice(ios.reqs.cast(), ios.nreqs as usize), &mut cursor);
            ios.req_cursor = cursor as u32;
            next
        } else {
            let count = ios.nextents as usize;
            let extents = opt_slice(ios.extents, count);
            let offsets = opt_slice(ios.pagestart, count);
            let mut cursor = ios.ext_cursor as usize;
            if cursor >= extents.len() || offsets.is_empty() || ios.cur_lpage >= ios.end_lpage {
                return INVALID_BLOCK_NUMBER;
            }
            while cursor + 1 < count && offsets[cursor + 1] <= ios.cur_lpage {
                cursor += 1;
            }
            ios.ext_cursor = cursor as u32;
            extent_stream_next_range(
                &[extents[cursor].start],
                &[offsets[cursor]],
                &mut 0,
                &mut ios.cur_lpage,
                ios.end_lpage,
            )
        };
        let Some(next) = next else {
            return INVALID_BLOCK_NUMBER;
        };
        let blkno = next.blkno.as_u32();
        meta.write(CSiftIoBufMeta { req_idx: next.req_idx, blkno });
        blkno
    }
}
fn ios_begin_stream(ios: &mut CSiftExtentReadStream, mode: u32, nblocks: u64) -> Result<(), SiftError> {
    let nb = sift_f2r_pg_nbuffers();
    let (fk, paced, sk) = sift_rs_ios_mode_policy(mode, nblocks, nb);
    ios.paced = paced;
    ios.bas = ptr::null_mut();
    ios.stream = ptr::null_mut();
    let ios_ptr = core::ptr::from_mut(ios).cast();
    unsafe {
        let Some(rel) = ios.rel.as_ref() else {
            return Err(SiftError::invariant("uninitialized read stream"));
        };
        sift_f2r_pg_ios_open_stream_try(rel, fk, sk, ios_ptr, &mut ios.bas, &mut ios.stream)
    }
}
fn ios_reset_common(
    s: &mut CSiftExtentReadStream,
    rel: &sift_abi::HostRel,
    expect_type: u32,
    expect_gen: u64,
    expect_part_id: u32,
) {
    *s = sift_pg_base::zero::FromZeros::new_zeroed();
    s.rel = rel.as_ptr();
    s.expect_type = expect_type as u16;
    s.expect_gen = expect_gen;
    s.expect_part_id = expect_part_id;
}

#[unsafe(no_mangle)]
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
        ios_reset_common(s, unsafe { &*rel }, expect_type, expect_gen, expect_part_id);
        s.extents = extents;
        s.pagestart = pagestart;
        s.nextents = nextents;
        s.ext_cursor = unsafe { extent_stream_seek(opt_slice(pagestart, nextents as usize), first_lpage) as u32 };
        s.cur_lpage = first_lpage;
        s.end_lpage = end_lpage;
        sift_f2r_pg_ios_pace_and_progress(0, 1);
        ios_begin_stream(s, mode, end_lpage.saturating_sub(first_lpage))
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ios_begin_reqs(
    ios: &mut CSiftExtentReadStream,
    rel: &sift_abi::HostRel,
    reqs: &[CSiftBlockReq],
    expect_type: u32,
    expect_gen: u64,
    expect_part_id: u32,
    mode: u32,
) -> Result<(), SiftError> {
    let nreqs = reqs.len() as u32;
    ios_reset_common(ios, rel, expect_type, expect_gen, expect_part_id);
    ios.reqs = reqs.as_ptr();
    ios.nreqs = nreqs;
    sift_f2r_pg_ios_pace_and_progress(0, nreqs);
    ios_begin_stream(ios, mode, u64::from(nreqs))
}
fn ios_next_inner(ios: &mut CSiftExtentReadStream, meta_out: Option<&mut CSiftIoBufMeta>) -> Result<i32, SiftError> {
    unsafe {
        let Some(rel) = ios.rel.as_ref() else {
            return Err(SiftError::invariant("uninitialized read stream"));
        };
        if ios.paced {
            sift_f2r_pg_ios_pace_and_progress(1, 1);
        }
        let mut buf = INVALID_BUFFER;
        let mut m = CSiftIoBufMeta::default();
        if !ios.stream.is_null() {
            sift_f2r_pg_ios_next_buf_try(
                ios.stream.cast(),
                rel,
                ios.bas.cast(),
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
            sift_f2r_pg_ios_next_buf_try(ptr::null_mut(), rel, ios.bas.cast(), blk, &mut buf, &mut m)?;
        }
        sift_f2r_pg_ios_pace_and_progress(2, 1);
        sift_f2r_pg_blk_lock(buf, BUFFER_LOCK_SHARE)?;
        let page = &*sift_f2_pg_buf_page(buf).cast::<[u8; BLCKSZ]>();
        if let Err(e) =
            page_expect_snap_inner(rel, page, m.blkno, ios.expect_type, ios.expect_gen, ios.expect_part_id, 0)
        {
            sift_f2_pg_buf_unlock_release(buf);
            return Err(e);
        }
        if let Some(out) = meta_out {
            *out = m;
        }
        Ok(buf)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ios_next(ios: *mut CSiftExtentReadStream, meta: *mut CSiftIoBufMeta) -> i32 {
    let s = unsafe { &mut *ios };
    pg_call_res(s.rel, || ios_next_inner(s, unsafe { meta.as_mut() }))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ios_end(ios: *mut CSiftExtentReadStream) {
    unsafe {
        let s = &mut *ios;
        sift_f2r_pg_ios_close_stream(s.stream.cast(), s.bas.cast());
        s.stream = ptr::null_mut();
        s.bas = ptr::null_mut();
    }
}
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
        let mut ios = <CSiftExtentReadStream as FromZeros>::new_zeroed();
        let (rel_ref, req_sl) = unsafe { (&*rel, opt_slice(reqs, nreqs as usize)) };
        ios_begin_reqs(&mut ios, rel_ref, req_sl, expect_type, expect_gen, expect_part_id, mode)?;
        struct EndIos(*mut CSiftExtentReadStream);
        impl Drop for EndIos {
            fn drop(&mut self) {
                unsafe { sift_ios_end(self.0) };
            }
        }
        let _end = EndIos(&raw mut ios);
        let mut meta = CSiftIoBufMeta::default();
        loop {
            let buf = ios_next_inner(&mut ios, Some(&mut meta))?;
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
                    sift_pg_base::guard::copy_opt(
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
pub unsafe extern "C" fn sift_page_init_part(page: *mut u8, ptype: u32, generation: u64, part_id: u32) {
    unsafe {
        crate::manifest::page_init(&mut *page.cast(), ptype as u16, generation, part_id);
    }
}
pub unsafe extern "C" fn sift_blk_pin(rel: *mut sift_abi::HostRel, blk: u32) -> i32 {
    pg_call_res(rel, || {
        if blk == INVALID_BLOCK_NUMBER {
            return Err(SiftError::corrupt_index(format!("A link names the invalid block number {blk}.")));
        }
        let mut buf = INVALID_BUFFER;
        unsafe { sift_f2r_pg_blk_pin_try(&*rel, blk, &mut buf) }?;
        Ok(buf)
    })
}
pub(crate) fn blk_read_inner(rel: &sift_abi::HostRel, blk: u32, lockmode: c_int) -> Result<i32, SiftError> {
    if blk == INVALID_BLOCK_NUMBER {
        return Err(SiftError::corrupt_index(format!("A link names the invalid block number {blk}.")));
    }
    let mut buf = INVALID_BUFFER;
    sift_f2r_pg_blk_pin_try(rel, blk, &mut buf)?;
    sift_f2r_pg_blk_lock(buf, lockmode)?;
    Ok(buf)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blk_read(rel: *mut sift_abi::HostRel, blk: u32, lockmode: c_int) -> i32 {
    pg_call_res(rel, || blk_read_inner(unsafe { &*rel }, blk, lockmode))
}
pub fn blk_new_inner(rel: &sift_abi::HostRel, blk: u32) -> Result<i32, SiftError> {
    sift_f2r_pg_blk_new_raw_try(rel, blk)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blk_new(rel: *mut sift_abi::HostRel, blk: u32) -> i32 {
    pg_call_res(rel, || blk_new_inner(unsafe { &*rel }, blk))
}
pub unsafe extern "C" fn sift_blk_covered(rel: *mut sift_abi::HostRel, blks: *const u32, n: c_int) -> bool {
    pg_call_res(rel, || unsafe { blocks_exist(&*rel, opt_slice(blks, n.max(0) as usize)) })
}
/// Whether the file reaches as far as each of `blks`.
pub(crate) fn blocks_exist(rel: &sift_abi::HostRel, blks: &[u32]) -> Result<bool, SiftError> {
    blks.iter().max().map_or(Ok(true), |&last| Ok(last < rel_nblocks(rel)?))
}
pub unsafe extern "C" fn sift_blk_cover(rel: *mut sift_abi::HostRel, blks: *const u32, n: c_int) {
    pg_call_res(rel, || unsafe { cover_blocks(&*rel, opt_slice(blks, n.max(0) as usize)) });
}
/// Extends the file as far as the last of `blks`.
pub(crate) fn cover_blocks(rel: &sift_abi::HostRel, blks: &[u32]) -> Result<(), SiftError> {
    match blks.iter().max() {
        Some(&last) if last >= rel_nblocks(rel)? => sift_f2r_pg_extend_zeroed_release_try(rel, last + 1),
        _ => Ok(()),
    }
}
pub unsafe fn sift_blk_extend_logged(rel: &sift_abi::HostRel, nblocks: u32) {
    pg_call_res(rel.as_ptr(), || {
        if rel_nblocks(rel)? >= nblocks {
            return Ok(());
        }
        sift_f2r_pg_blk_extend_logged_try(rel, nblocks)
    });
}
pub fn standby_recycled_inner(
    rel: &sift_abi::HostRel,
    blk: u32,
    stamp: u64,
    snap_manifest_ver: u64,
) -> Result<bool, SiftError> {
    if !sift_f2_pg_recovery() {
        return Ok(false);
    }
    if snap_manifest_ver != 0 {
        let held = unsafe { sift_struct_read_meta(rel.as_ptr()) };
        if let Some(now) = unsafe { sift_f2r_pg_meta_version_now_try(rel, held)? } {
            return Ok(now != snap_manifest_ver);
        }
    }
    Ok(!sift_f2r_pg_recycled_failed_before(rel, blk, stamp))
}
pub unsafe fn sift_standby_recycled(rel: &sift_abi::HostRel, blk: u32, stamp: u64, snap_manifest_ver: u64) -> bool {
    pg_call_res(rel.as_ptr(), || standby_recycled_inner(rel, blk, stamp, snap_manifest_ver))
}
fn recycled_err(rel: &HostRel, blk: u32, ptype: u16, generation: u64, snap_manifest_ver: u64) -> SiftError {
    SiftError::host_sqlstate(
        make_sqlstate(b'4', b'0', b'0', b'0', b'1') as u32,
        format!("sift index \"{}\": a page was recycled during the scan, retry", rel_name_str(rel)),
    )
    .with_detail(format!(
        "Block {blk}, expected page type {ptype} generation {generation}; manifest {snap_manifest_ver}."
    ))
    .with_hint("Set hot_standby_feedback = on, or keep sift.standby_conflicts on at the primary.")
}

/// The pages of a Format 2 relation. A page that a standby recycled during a scan asks for a retry.
pub fn f2_pages<'r>(rel: &'r HostRel) -> PgPages<'r> {
    // SAFETY: `rel` stays open for `'r`.
    unsafe { PgPages::new(RelHandle::from_raw(rel.as_ptr()), refuse_page) }
}

fn refuse_page(pages: &PgPages<'_>, at: PageAt, expected: Option<PageId>, found: SiftError) -> SiftError {
    let Some(expected) = expected else {
        return report_damage(unsafe { &*pages.rel().as_raw() }, found);
    };
    let recycled = || {
        let pinned = pages.pin(at)?;
        let page = pinned.read()?;
        let lsn = payload(at.block, &page, expected).is_err().then(|| PgPageHeader::decode(&page).lsn());
        drop(page);
        lsn.map_or(Ok(false), |lsn| {
            standby_recycled_inner(unsafe { &*pages.rel().as_raw() }, at.block.as_u32(), lsn, 0)
        })
    };
    match recycled() {
        Ok(false) => report_damage(unsafe { &*pages.rel().as_raw() }, found),
        Ok(true) => {
            recycled_err(unsafe { &*pages.rel().as_raw() }, at.block.as_u32(), expected.kind, expected.generation, 0)
        }
        Err(failed) => failed,
    }
}

/// Reports damage for its index, which callers above may no longer know.
pub(crate) fn report_damage(rel: &HostRel, found: SiftError) -> SiftError {
    match found.kind() {
        SiftErrorKind::CorruptIndex { .. } => {
            let msg = CString::new(found.damage_text().as_ref()).unwrap_or_default();
            cd_corrupt(rel, &msg, 0, false)
        }
        _ => found,
    }
}

pub(crate) fn page_expect_snap_inner(
    rel: &sift_abi::HostRel,
    page: &[u8; BLCKSZ],
    blk: u32,
    ptype: u16,
    generation: u64,
    part_id: u32,
    snap_manifest_ver: u64,
) -> Result<(), SiftError> {
    let Err(invalid_layout) =
        sift_f2_manifest::block_walk_ops::check_page_expect(page, ptype, generation, part_id, SIFT_PART_ID_ANY)
    else {
        return Ok(());
    };
    let lsn = PgPageHeader::decode(page).lsn();
    if standby_recycled_inner(rel, blk, lsn, snap_manifest_ver)? {
        return Err(recycled_err(rel, blk, ptype, generation, snap_manifest_ver));
    }
    if invalid_layout {
        let found = SiftError::corrupt_index(format!("Block {blk} has an invalid page layout."));
        return Err(report_damage(rel, found));
    }
    let o = &page[SIFT_PAGE_SPECIAL_OFFSET..];
    let found_type = u16::from_ne_bytes([o[0], o[1]]);
    let found_part = u32::from_ne_bytes([o[4], o[5], o[6], o[7]]);
    let found_gen = u64::from_ne_bytes([o[8], o[9], o[10], o[11], o[12], o[13], o[14], o[15]]);
    let found = SiftError::corrupt_index(format!(
        "Block {blk}: expected page type {ptype} of partition {part_id}, found type {found_type} of partition {found_part} generation {found_gen}."
    ));
    Err(report_damage(rel, found))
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
    let (rel_ref, page_ref) = unsafe { (&*rel, &*page.cast()) };
    pg_call_res(rel, || page_expect_snap_inner(rel_ref, page_ref, blk, ptype as u16, generation, part_id, 0));
}
pub(crate) fn store_open_meta_inner<'a>(
    rel: &sift_abi::HostRel,
    page: &'a [u8; BLCKSZ],
    am: u32,
    min_size: usize,
    for_write: bool,
) -> Result<&'a [u8], SiftError> {
    let hdr = &page[SIFT_PAGE_DATA_OFFSET..];
    let fmt_major = u16::from_ne_bytes([hdr[4], hdr[5]]);
    let struct_size = u16::from_ne_bytes([hdr[10], hdr[11]]) as usize;
    let need_ident = fmt_major != SIFT_FORMAT2_MAJOR || struct_size < min_size;
    let is_tbl = matches!(rel.kind(), b'r' | b'm');
    let ident = if !is_tbl && need_ident {
        unsafe { sift_pg_base::guard::cstr_or_empty((crate::host::bindings().crt.sift_index_ident)(rel.as_ptr())) }
    } else {
        ""
    };
    sift_f2_manifest::block_walk_ops::validate_store_open_meta(
        page,
        am as u16,
        min_size,
        sift_f2_manifest::block_walk_ops::default_known_compat(),
        for_write,
        || rel_name_str(rel),
        is_tbl,
        ident,
    )?;
    Ok(hdr)
}
pub unsafe extern "C" fn sift_store_open_meta(
    rel: *mut sift_abi::HostRel,
    page: *const u8,
    am: u32,
    min_size: usize,
    for_write: bool,
) -> *const c_void {
    let (rel_ref, page_ref) = unsafe { (&*rel, &*page.cast()) };
    pg_call_res(rel, || {
        store_open_meta_inner(rel_ref, page_ref, am, min_size, for_write).map(|hdr| hdr.as_ptr().cast())
    })
}
pub unsafe extern "C" fn sift_meta_seal(page: *mut u8, struct_size: usize) {
    if let Some(buf) = unsafe { page.cast::<[u8; BLCKSZ]>().as_mut() } {
        sift_f2_manifest::meta::meta_seal_buf(buf, struct_size);
    }
}
pub unsafe fn sift_f2_track_metadata(rel: Option<&sift_abi::HostRel>) -> *mut sift_abi::HostRel {
    TRACKED_METADATA.with(|c| c.replace(rel.map_or(ptr::null_mut(), sift_abi::HostRel::as_ptr).cast())).cast()
}
pub(crate) fn finish_xlog(x: &mut CSiftXlog) -> Result<(), SiftError> {
    unsafe { host_result!(sift_f2_pg_xlog_finish_try(x)) }?;
    let tracked = TRACKED_METADATA.with(Cell::get);
    if !tracked.is_null() && tracked == x.index.cast() {
        (crate::host::bindings().maint.sift_maint_written)(x.n as u64 * sift_abi::SIFT_RS_BLCKSZ as u64);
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
    let page = PgBuf::new_blk(unsafe { &*nl.index }, blk)?;
    let mut image = ptr::null_mut();
    unsafe { sift_f2_pg_xlog_register_try(&mut nl.x, page.raw(), GENERIC_XLOG_FULL_IMAGE, &mut image) }?;
    let _ = page.into_raw();
    Ok(image)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xlog_done(x: *mut CSiftXlog) {
    let xl = unsafe { &mut *x };
    pg_call_res(xl.index, || xlog_done_inner(xl));
}
pub unsafe extern "C" fn sift_xlog_catch_release(x: *mut CSiftXlog, holdoff: u32, extra: i32) {
    unsafe { sift_f2r_pg_xlog_catch_rel(&mut *x, holdoff, extra) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_newlog_end(l: *mut CSiftNewPageLog) {
    let nl = unsafe { &mut *l };
    if nl.x.n == 0 {
        return;
    }
    pg_call_res(nl.index, || newlog_end_inner(nl));
}
/// Writes new pages in as few WAL records as hold them.
pub(crate) fn sift_f2_pg_newlog_write(rel: &HostRel, blks: &[u32], images: &[u8]) -> Result<(), SiftError> {
    let (images, rest) = images.as_chunks::<BLCKSZ>();
    if images.len() != blks.len() || !rest.is_empty() {
        return Err(SiftError::invariant("Every new page needs one image."));
    }
    for (blks, images) in blks.chunks(XLOG_PAGE_LIMIT as usize).zip(images.chunks(XLOG_PAGE_LIMIT as usize)) {
        let mut x = PgXlog::start(rel)?;
        for (&blk, image) in blks.iter().zip(images) {
            let page = x.register_new(PgBuf::new_blk(rel, blk)?)?;
            x.page_mut(page).copy_from_slice(image);
        }
        x.finish()?;
    }
    Ok(())
}
