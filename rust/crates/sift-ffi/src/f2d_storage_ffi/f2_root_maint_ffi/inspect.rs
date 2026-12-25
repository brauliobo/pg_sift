//! Format 2 size census, `sift_index_size_breakdown`, `sift.col_sections`,
//! `sift_shrink_detail`, `sift_f2_index_stats`, and `sift_col_granules`
//! (replaces `src/host_pg/f2_root_pg_inspect.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::page::BLCKSZ;
use sift_f2_wire::size_census::{Category, NAMES, chunk_category, page_category, section_category};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftManifestRead, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_cache_ffi::{CSiftPlanSnapshot, sift_plan_cache_get};
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    SIFT_PART_EXT_REMOTE, SIFT_SCOPEREF_HELD, sift_f2s3_chk_mcxt_create_try,
    sift_f2s3_chk_mcxt_switch, sift_f2s3_tail_mcxt_current, sift_f2s3_tail_mf_scopes_try,
    sift_f2s3_tail_part_open_desc_try, sift_f2s3_tail_scope_root_read_try,
};
use crate::f2d_storage_ffi::pg_prims::{
    sift_f2_pg_check_interrupts_try, sift_f2_pg_mf_read_range_try,
};
use crate::f2d_storage_ffi::{check_eb, err_from_buf};
use crate::guard::run_ffi;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_rs_call_out};

use super::maint::sift_f2_part_chunk_refs;

const CAT_COUNT: usize = NAMES.len();
const SIFT_SEC_FLAG_INLINE: u16 = 1u16 << 1;
const SIFT_PAGE_PAYLOAD_U64: u64 = sift_f2_wire::page::SIFT_PAGE_PAYLOAD as u64;
const SIFT_PARTENTRY_HAS_COL_DELTA: u32 = 1u32 << 5;
const SIFT_SHRINK_STANDBY: u16 = 1;
const SIFT_SHRINK_LOCK: u16 = 2;

const SEC_GRANULES: u16 = SiftSectionTag::SecGranules as u16;
const SEC_SCOPE_HDR: u16 = SiftSectionTag::SecScopeHdr as u16;
const SEC_SCOPE_ROOT: u16 = SiftSectionTag::SecScopeRoot as u16;

#[inline]
const fn payload_pages(bytes: u64) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes.div_ceil(SIFT_PAGE_PAYLOAD_U64)
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftIndexStats {
    pub segments: i64,
    pub buffered_rows: i64,
    pub rows: i64,
    pub dead_rows: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CInspRelInfo {
    pub(super) rel: *mut c_void,
    pub(super) am: c_int,
    pub(super) is_derived: bool,
    pub(super) is_empty: bool,
    pub(super) is_col: bool,
    pub(super) ncols: c_int,
    pub(super) major: u16,
    pub(super) is_bm25: bool,
    pub(super) is_proj: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CInspSecInfo {
    pub(super) tag: u16,
    pub(super) flags: u16,
    pub(super) len: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CInspScopeLens {
    pub(super) has_cow: bool,
    pub(super) em_len: u64,
    pub(super) total_len: u64,
    pub(super) l0: u64,
    pub(super) l1: u64,
    pub(super) l2: u64,
    pub(super) dayblocks: u64,
    pub(super) topk: u64,
    pub(super) monthmap: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CInspFastMeta {
    pub(super) total_rows: u64,
    pub(super) high_water: u32,
    pub(super) nblocks: u32,
    pub(super) free_blocks: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CChunkRef {
    off: u32,
    len: u32,
    enc: u16,
    flags: u16,
    nnonnull: u32,
}

struct Census {
    bytes: [u64; CAT_COUNT],
    cols: u64,
    inline_bytes: u64,
    leaf: Vec<u64>,
    exact: bool,
}

impl Census {
    fn new(nleaf: usize, exact: bool) -> Self {
        Self {
            bytes: [0u64; CAT_COUNT],
            cols: 0,
            inline_bytes: 0,
            leaf: vec![0u64; nleaf],
            exact,
        }
    }

    fn add_column(&mut self, col: usize, enc: u16, len: u64) {
        self.cols += len;
        if col < self.leaf.len() {
            self.leaf[col] += len;
        } else {
            self.bytes[chunk_category(enc) as usize] += len;
        }
    }
}

use super::prims::{
    sift_f2s3_insp_begin_census_try, sift_f2s3_insp_cd_npages_try, sift_f2s3_insp_close,
    sift_f2s3_insp_col_stats_try, sift_f2s3_insp_derived_parts_try,
    sift_f2s3_insp_emit_breakdown_try, sift_f2s3_insp_emit_sections_try, sift_f2s3_insp_end_census,
    sift_f2s3_insp_gran_exact_try, sift_f2s3_insp_granules_run_try, sift_f2s3_insp_open_try,
    sift_f2s3_insp_pages_exact_try, sift_f2s3_insp_part_hdr, sift_f2s3_insp_part_open_raw_try,
    sift_f2s3_insp_part_sec, sift_f2s3_insp_scope_lens_try, sift_f2s3_insp_shrink_detail_try,
};

/// Rust-side category lookups invoked from C `sift_f2s3_insp_*` leaf helpers.
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2s3_insp_chunk_cat_rs(enc: u16) -> c_int {
    chunk_category(enc) as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2s3_insp_page_cat_rs(ptype: u16) -> c_int {
    page_category(ptype) as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2s3_insp_cat_name_rs(k: c_int) -> *const c_char {
    usize::try_from(k)
        .ok()
        .and_then(|i| NAMES.get(i))
        .map_or(c"".as_ptr(), |s| s.as_ptr())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_insp_block_cause_rs(
    blocks: u64,
    vacuum_reading: bool,
    shrink_blocked: u16,
    standby_blocks_tail: bool,
    blocker: *const c_char,
    tail_blocker_name: *const c_char,
) -> *const c_char {
    let b = if blocker.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(blocker) }.to_str().unwrap_or("")
    };
    if (blocks > 0 && vacuum_reading) || b == "structural_reader" {
        return c"vacuum_read".as_ptr();
    }
    if b == "feedback_xmin" || b == "safety_window" || b == "replay_floor" {
        return c"standby".as_ptr();
    }
    if b == "snapshot" {
        return c"snapshot".as_ptr();
    }
    if standby_blocks_tail || shrink_blocked == SIFT_SHRINK_STANDBY {
        return c"standby".as_ptr();
    }
    if shrink_blocked == SIFT_SHRINK_LOCK {
        return c"lock".as_ptr();
    }
    tail_blocker_name
}

unsafe extern "C" fn add_chunk_ref_cb(col: c_int, cref: *const c_void, arg: *mut c_void) {
    let c = unsafe { &mut *arg.cast::<Census>() };
    let r = unsafe { &*cref.cast::<CChunkRef>() };
    if let Ok(ci) = usize::try_from(col) {
        c.add_column(ci, r.enc, u64::from(r.len));
    }
}

unsafe fn granule_bytes_fast(
    rel: *mut c_void,
    part: *const CSiftPart,
    ncols: c_int,
    sec_len: u64,
    c: &mut Census,
) -> Result<u64, SiftError> {
    let before = c.cols;
    let nc = usize::try_from(ncols).unwrap_or(0);
    let mut encs = vec![0u16; nc.max(1)];
    let mut lens = vec![0u64; nc.max(1)];
    let mut has_cs = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2s3_insp_col_stats_try(
            rel,
            part,
            &mut has_cs,
            encs.as_mut_ptr(),
            lens.as_mut_ptr(),
            ncols,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if has_cs {
        for col in 0..nc {
            c.add_column(col, encs[col], lens[col]);
        }
    } else {
        unsafe {
            sift_f2_part_chunk_refs(rel, part, add_chunk_ref_cb, (c as *mut Census).cast());
        }
    }
    let added = c.cols - before;
    c.bytes[Category::GranuleTid as usize] += sec_len.saturating_sub(added);
    Ok(sec_len)
}

unsafe fn scope_bytes(
    rel: *mut c_void,
    part: *const CSiftPart,
    mut stored: u64,
    c: &mut Census,
) -> Result<(), SiftError> {
    let mut sl: CInspScopeLens = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2s3_insp_scope_lens_try(rel, part, &mut sl, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if !sl.has_cow {
        c.bytes[Category::ScopeEntityMonth as usize] += sl.em_len;
        stored = stored.saturating_sub(sl.em_len);
    }
    let mut split = 0u64;
    let levels = [
        (Category::ScopeL0Slice, sl.l0),
        (Category::ScopeL1, sl.l1),
        (Category::ScopeL2, sl.l2),
        (Category::ScopeDayblocks, sl.dayblocks),
        (Category::ScopeTopk, sl.topk),
        (
            Category::ScopeMonthmap,
            if sl.has_cow { 0 } else { sl.monthmap },
        ),
    ];
    if sl.total_len > 0 {
        for (cat, len) in levels {
            let share = ((stored as f64) * (len as f64) / (sl.total_len as f64)) as u64;
            c.bytes[cat as usize] += share;
            split += share;
        }
    }
    c.bytes[Category::ScopeMeta as usize] += stored.saturating_sub(split);
    Ok(())
}

unsafe fn stream_bytes(
    rel: *mut c_void,
    part: *const CSiftPart,
    c: &mut Census,
) -> Result<u64, SiftError> {
    let mut stream_len = 0u64;
    let mut nsec: c_int = 0;
    let mut ncols: c_int = 0;
    let mut ngranules = 0u32;
    unsafe {
        sift_f2s3_insp_part_hdr(part, &mut stream_len, &mut nsec, &mut ncols, &mut ngranules);
    }
    let mut pages = payload_pages(stream_len);
    let mut counted = 0u64;
    let mut eb = SiftErrBuf::zeroed();
    for i in 0..nsec {
        let mut s: CInspSecInfo = unsafe { zeroed() };
        unsafe { sift_f2s3_insp_part_sec(part, i, &mut s) };
        let mut got = s.len;
        if s.tag == SEC_GRANULES {
            if c.exact {
                let mut cov = 0u64;
                let leaf_ptr = if c.leaf.is_empty() {
                    ptr::null_mut()
                } else {
                    c.leaf.as_mut_ptr()
                };
                let st = unsafe {
                    sift_f2s3_insp_gran_exact_try(
                        rel,
                        part,
                        leaf_ptr,
                        c.leaf.len() as c_int,
                        c.bytes.as_mut_ptr(),
                        &mut cov,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                got = cov;
            } else {
                got = unsafe { granule_bytes_fast(rel, part, ncols, s.len, c)? };
            }
        } else if s.tag == SEC_SCOPE_HDR || s.tag == SEC_SCOPE_ROOT {
            let mut inline_chunks = 0u64;
            if s.tag == SEC_SCOPE_ROOT {
                let mut exts = ptr::null_mut();
                let mut ne = 0u32;
                let sec_ptr = unsafe { sift_part_section(part.cast(), SEC_SCOPE_ROOT) };
                let st = unsafe {
                    sift_f2s3_tail_scope_root_read_try(
                        rel,
                        part,
                        sec_ptr.cast(),
                        &mut exts,
                        &mut ne,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                for j in 0..ne as usize {
                    let ex = unsafe { &*exts.add(j) };
                    if ex.extent_count > 0 {
                        got += ex.len;
                        pages += payload_pages(ex.len);
                    } else {
                        inline_chunks += ex.len;
                    }
                }
                if !exts.is_null() {
                    unsafe { sift_host_free(exts.cast()) };
                }
            }
            unsafe { scope_bytes(rel, part, got + inline_chunks, c)? };
            c.inline_bytes += inline_chunks;
        } else {
            c.bytes[section_category(s.tag) as usize] += s.len;
        }
        if (s.flags & SIFT_SEC_FLAG_INLINE) != 0 {
            c.inline_bytes += got;
        } else {
            counted += got;
        }
    }
    if pages == 0 {
        c.inline_bytes += counted;
    } else {
        let page_bytes = pages * (BLCKSZ as u64);
        c.bytes[Category::PageSlack as usize] += page_bytes.saturating_sub(counted);
    }
    Ok(pages)
}

struct DerivedCensusCtx<'a> {
    c: &'a mut Census,
    pages: u64,
    err: Option<SiftError>,
}

unsafe extern "C" fn census_derived_cb(
    rel: *mut c_void,
    part_id: u64,
    d: *const CSiftPartDesc,
    arg: *mut c_void,
) {
    let ctx = unsafe { &mut *arg.cast::<DerivedCensusCtx<'_>>() };
    if ctx.err.is_some() {
        return;
    }
    let mut part = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st =
        unsafe { sift_f2s3_tail_part_open_desc_try(rel, d, part_id as u32, &mut part, &mut eb) };
    if st != SiftStatus::Ok {
        ctx.err = Some(err_from_buf(st, &eb));
        return;
    }
    match unsafe { stream_bytes(rel, part, ctx.c) } {
        Ok(p) => ctx.pages += p,
        Err(e) => ctx.err = Some(e),
    }
}

unsafe fn size_census(info: &CInspRelInfo, c: &mut Census) -> Result<(u64, u64), SiftError> {
    if info.is_empty {
        return Ok((0, 0));
    }
    let rel = info.rel;
    let mut guarded = false;
    let mut fm: CInspFastMeta = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2s3_insp_begin_census_try(rel, info.is_derived, &mut guarded, &mut fm, &mut eb)
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut all_ents = ptr::null_mut();
    let mut nents: c_int = 0;
    let res = (|| -> Result<u64, SiftError> {
        let live_pages = if info.is_derived {
            let mut dctx = DerivedCensusCtx {
                c,
                pages: 0,
                err: None,
            };
            check_eb(
                unsafe {
                    sift_f2s3_insp_derived_parts_try(
                        rel,
                        census_derived_cb,
                        (&raw mut dctx).cast(),
                        &mut eb,
                    )
                },
                &eb,
            )?;
            if let Some(e) = dctx.err {
                return Err(e);
            }
            dctx.pages
        } else {
            let mut mr: CSiftManifestRead = unsafe { zeroed() };
            check_eb(
                unsafe {
                    sift_f2_pg_mf_read_range_try(rel, ptr::null(), ptr::null(), &mut mr, &mut eb)
                },
                &eb,
            )?;
            all_ents = mr.entries;
            nents = mr.n;
            let mut lp = 0u64;
            unsafe {
                super::walk_entry_parts(rel, all_ents, nents, c"sift size census part", |e, d| {
                    let mut ceb = SiftErrBuf::zeroed();
                    check_eb(sift_f2_pg_check_interrupts_try(&mut ceb), &ceb)?;
                    if (d.ext_flags & SIFT_PART_EXT_REMOTE) == 0 {
                        let mut part = ptr::null_mut();
                        check_eb(
                            sift_f2s3_tail_part_open_desc_try(
                                rel,
                                d,
                                e.part_id as u32,
                                &mut part,
                                &mut ceb,
                            ),
                            &ceb,
                        )?;
                        lp += stream_bytes(rel, part, c)?;
                    }
                    Ok(())
                })?;
            }
            let caller = unsafe { sift_f2s3_tail_mcxt_current() };
            let mut cx = ptr::null_mut();
            check_eb(
                unsafe {
                    sift_f2s3_chk_mcxt_create_try(
                        c"sift size census scope".as_ptr(),
                        &mut cx,
                        &mut eb,
                    )
                },
                &eb,
            )?;
            unsafe { sift_f2s3_chk_mcxt_switch(cx) };
            let sr = (|| -> Result<(), SiftError> {
                let mut nscopes: c_int = 0;
                let mut scopes = ptr::null_mut();
                let st = unsafe {
                    sift_f2s3_tail_mf_scopes_try(
                        rel,
                        fm.high_water,
                        &mut nscopes,
                        &mut scopes,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                for i in 0..usize::try_from(nscopes).unwrap_or(0) {
                    let sc = unsafe { &*scopes.add(i) };
                    if (sc.flags & SIFT_SCOPEREF_HELD) != 0 && sc.header_blk != INVALID_BLOCK_NUMBER
                    {
                        let mut part = ptr::null_mut();
                        let st = unsafe {
                            sift_f2s3_insp_part_open_raw_try(
                                rel,
                                sc.header_blk,
                                sc.meta_gen,
                                &mut part,
                                &mut eb,
                            )
                        };
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &eb));
                        }
                        lp += unsafe { stream_bytes(rel, part, c)? };
                    }
                }
                Ok(())
            })();
            unsafe { sift_f2s3_chk_mcxt_switch(caller) };
            unsafe { pg_mcxt_delete(cx) };
            sr?;
            lp
        };
        if c.exact {
            let mut data_pages = 0u64;
            let st = unsafe {
                sift_f2s3_insp_pages_exact_try(
                    rel,
                    fm.nblocks,
                    c.bytes.as_mut_ptr(),
                    &mut data_pages,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            c.bytes[Category::FsmFree as usize] +=
                data_pages.saturating_sub(live_pages) * (BLCKSZ as u64);
        } else {
            let mut delta_pages = 0u64;
            let nu = usize::try_from(nents).unwrap_or(0);
            for i in 0..nu {
                let e = unsafe { &*all_ents.add(i) };
                if (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                    let mut dp = 0u64;
                    let st = unsafe { sift_f2s3_insp_cd_npages_try(rel, e, &mut dp, &mut eb) };
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &eb));
                    }
                    delta_pages += dp;
                }
            }
            let used = live_pages + fm.free_blocks + delta_pages;
            let nb = u64::from(fm.nblocks);
            c.bytes[Category::FsmFree as usize] += fm.free_blocks * (BLCKSZ as u64);
            c.bytes[Category::ColDelta as usize] += delta_pages * (BLCKSZ as u64);
            c.bytes[Category::ManifestMeta as usize] += nb.saturating_sub(used) * (BLCKSZ as u64);
        }
        Ok(u64::from(fm.nblocks) * (BLCKSZ as u64))
    })();
    unsafe { sift_f2s3_insp_end_census(rel, guarded) };
    if !all_ents.is_null() {
        unsafe { sift_host_free(all_ents.cast()) };
    }
    let total = res?;
    c.bytes[Category::ManifestMeta as usize] =
        c.bytes[Category::ManifestMeta as usize].saturating_sub(c.inline_bytes);
    Ok((total, fm.total_rows))
}

unsafe fn with_insp_rel<T: Default>(
    relid: u32,
    for_granules: bool,
    f: impl FnOnce(&CInspRelInfo, &mut SiftErrBuf) -> Result<T, SiftError>,
) -> T {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), T::default(), |out, eb| {
            run_ffi(eb, || {
                let mut handle = [0u8; 128];
                let mut info: CInspRelInfo = zeroed();
                let mut ceb = SiftErrBuf::zeroed();
                check_eb(
                    sift_f2s3_insp_open_try(
                        relid,
                        for_granules,
                        handle.as_mut_ptr().cast(),
                        &mut info,
                        &mut ceb,
                    ),
                    &ceb,
                )?;
                let res = f(&info, &mut ceb);
                sift_f2s3_insp_close(handle.as_mut_ptr().cast());
                *out = res?;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_inspect_breakdown_rs(
    fcinfo: *mut c_void,
    relid: u32,
    exact: bool,
) -> usize {
    unsafe {
        with_insp_rel(relid, false, |info, ceb| {
            let mut c = Census::new(0, exact);
            let (total, rows) = size_census(info, &mut c)?;
            check_eb(
                sift_f2s3_insp_emit_breakdown_try(fcinfo, c.bytes.as_ptr(), total, rows, ceb),
                ceb,
            )?;
            Ok(0usize)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_inspect_sections_rs(
    fcinfo: *mut c_void,
    relid: u32,
    exact: bool,
) -> usize {
    unsafe {
        with_insp_rel(relid, false, |info, ceb| {
            let nleaf = if info.is_col {
                usize::try_from(info.ncols).unwrap_or(0)
            } else {
                0
            };
            let mut c = Census::new(nleaf, exact);
            let _ = size_census(info, &mut c)?;
            let leaf_ptr = if c.leaf.is_empty() {
                ptr::null()
            } else {
                c.leaf.as_ptr()
            };
            check_eb(
                sift_f2s3_insp_emit_sections_try(
                    fcinfo,
                    info.rel,
                    leaf_ptr,
                    nleaf as c_int,
                    c.bytes.as_ptr(),
                    ceb,
                ),
                ceb,
            )?;
            Ok(0usize)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_inspect_shrink_detail_rs(
    fcinfo: *mut c_void,
    relid: u32,
    isnull_out: *mut bool,
) -> usize {
    unsafe {
        with_insp_rel(relid, false, |info, ceb| {
            let mut d = 0usize;
            check_eb(
                sift_f2s3_insp_shrink_detail_try(
                    fcinfo,
                    info.rel,
                    info.is_empty,
                    &mut d,
                    isnull_out,
                    ceb,
                ),
                ceb,
            )?;
            Ok(d)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_inspect_granules_rs(fcinfo: *mut c_void, relid: u32) -> usize {
    unsafe {
        with_insp_rel(relid, true, |info, ceb| {
            check_eb(
                sift_f2s3_insp_granules_run_try(
                    fcinfo,
                    info.rel,
                    info.is_proj,
                    info.is_derived,
                    info.major,
                    ceb,
                ),
                ceb,
            )?;
            Ok(0usize)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_index_stats(index: *mut c_void, st: *mut CSiftIndexStats) {
    let cx = unsafe { sift_f2s3_tail_mcxt_current() };
    let v: *const CSiftPlanSnapshot = unsafe { sift_plan_cache_get(index, cx) };
    let vr = unsafe { &*v };
    let sr = unsafe { &mut *st };
    let np = usize::try_from(vr.npartitions).unwrap_or(0);
    for i in 0..np {
        let pl = unsafe { &*vr.partlists.add(i) };
        sr.segments += i64::from(pl.nparts);
    }
    sr.rows = vr.total_rows as i64;
    sr.dead_rows = vr.total_dead as i64;
}
