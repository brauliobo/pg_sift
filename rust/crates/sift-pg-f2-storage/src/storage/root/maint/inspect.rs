use super::maint::sift_f2_part_chunk_refs;
use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::common::pg_mcxt_delete;
use crate::f2::storage::part::base::api::sift_part_section;
use crate::f2::storage::root::cache::{CSiftPlanSnapshot, sift_plan_cache_get};
use crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::f2::storage::root::tail::prims::{
    SIFT_PART_EXT_REMOTE, SIFT_SCOPEREF_HELD, sift_f2s3_chk_mcxt_create_try, sift_f2s3_tail_mcxt_current,
    sift_f2s3_tail_mf_scopes_try, sift_f2s3_tail_part_open_desc_try, sift_f2s3_tail_scope_root_read_try,
};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_wire::page::BLCKSZ;
use sift_f2_wire::size_census::{Category, NAMES, chunk_category, page_category, section_category};
use sift_host::SiftError;
const CAT_COUNT: usize = NAMES.len();
use crate::f2::storage::abi::consts::SIFT_SEC_FLAG_INLINE;
const PAGE_PAYLOAD_BYTES: u64 = sift_f2_wire::page::SIFT_PAGE_PAYLOAD as u64;
use crate::abi::consts::SEC_GRANULES;
use crate::f2::consts::SHRINK_LOCK_BUSY;
use crate::f2::consts::{SEC_SCOPE_HDR, SEC_SCOPE_ROOT};
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
#[inline]
const fn payload_pages(bytes: u64) -> u64 {
    if bytes == 0 { 0 } else { bytes.div_ceil(PAGE_PAYLOAD_BYTES) }
}
pub use sift_pg_base::abi::shared_types::CSiftIndexStats;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CInspRelInfo {
    pub rel: *mut HostRel,
    pub am: c_int,
    pub is_derived: bool,
    pub is_empty: bool,
    pub is_col: bool,
    pub ncols: c_int,
    pub major: u16,
    pub is_bm25: bool,
    pub is_proj: bool,
}
sift_pg_base::from_zeros!(CInspRelInfo);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CInspScopeLens {
    pub has_cow: bool,
    pub em_len: u64,
    pub total_len: u64,
    pub l0: u64,
    pub l1: u64,
    pub l2: u64,
    pub dayblocks: u64,
    pub topk: u64,
    pub monthmap: u64,
}
sift_pg_base::from_zeros!(CInspScopeLens);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CInspFastMeta {
    pub(super) total_rows: u64,
    pub(super) high_water: u32,
    pub(super) nblocks: u32,
    pub(super) free_blocks: u64,
}
sift_pg_base::from_zeros!(CInspFastMeta);

struct Census {
    bytes: [u64; CAT_COUNT],
    cols: u64,
    inline_bytes: u64,
    leaf: Vec<u64>,
    exact: bool,
}
impl Census {
    fn new(nleaf: usize, exact: bool) -> Self {
        Self { bytes: [0u64; CAT_COUNT], cols: 0, inline_bytes: 0, leaf: vec![0u64; nleaf], exact }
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
    insp_begin_census, insp_cd_npages, insp_derived_parts, insp_end_census, insp_open, insp_part_open, insp_scope_lens,
    sift_f2s3_insp_emit_breakdown_try, sift_f2s3_insp_emit_sections_try, sift_f2s3_insp_gran_exact_try,
    sift_f2s3_insp_granules_run_try, sift_f2s3_insp_pages_exact_try, sift_f2s3_insp_shrink_detail_try,
};
pub(crate) fn sift_f2s3_insp_chunk_cat_rs(enc: u16) -> c_int {
    chunk_category(enc) as i32
}
pub(crate) fn sift_f2s3_insp_page_cat_rs(ptype: u16) -> c_int {
    page_category(ptype) as i32
}
pub(super) fn block_cause<'a>(
    blocks: u64,
    vacuum_reading: bool,
    shrink_blocked: u16,
    standby_blocks_tail: bool,
    blocker: Option<&CStr>,
    tail_blocker_name: Option<&'a CStr>,
) -> Option<&'a CStr> {
    let b = blocker.and_then(|s| s.to_str().ok()).unwrap_or("");
    if (blocks > 0 && vacuum_reading) || b == "structural_reader" {
        return Some(c"vacuum_read");
    }
    if b == "feedback_xmin" || b == "safety_window" || b == "replay_floor" {
        return Some(c"standby");
    }
    if b == "snapshot" {
        return Some(c"snapshot");
    }
    if standby_blocks_tail {
        return Some(c"standby");
    }
    if shrink_blocked == SHRINK_LOCK_BUSY as u16 {
        return Some(c"lock");
    }
    tail_blocker_name
}
fn granule_bytes_fast(
    rel: &HostRel,
    part: PartViewRef<'_>,
    ncols: c_int,
    sec_len: u64,
    c: &mut Census,
) -> Result<u64, SiftError> {
    let before = c.cols;
    let nc = usize::try_from(ncols).unwrap_or(0);
    if let Some(cs) = super::host::load_col_stats(rel, part)? {
        for col in 0..nc {
            let st = crate::f2::storage::meta::stats::sift_col_stats_get(&cs, col as i32);
            c.add_column(col, st.dominant_enc, st.total_bytes);
        }
    } else {
        sift_f2_part_chunk_refs(rel, part, |col, r| c.add_column(col, r.enc, u64::from(r.len)))?;
    }
    let added = c.cols - before;
    c.bytes[Category::GranuleTid as usize] += sec_len.saturating_sub(added);
    Ok(sec_len)
}
fn scope_bytes(rel: &HostRel, part: PartViewRef<'_>, mut stored: u64, c: &mut Census) -> Result<(), SiftError> {
    let sl = insp_scope_lens(rel, part)?;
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
        (Category::ScopeMonthmap, if sl.has_cow { 0 } else { sl.monthmap }),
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
fn stream_bytes(rel: &HostRel, part: PartViewRef<'_>, c: &mut Census) -> Result<u64, SiftError> {
    unsafe {
        let hdr = part.hdr();
        let (stream_len, ncols) = (hdr.stream_bytes, c_int::from(hdr.ncols));
        let mut pages = payload_pages(stream_len);
        let mut counted = 0u64;
        for s in part.secdir() {
            let mut got = s.len;
            if s.tag == SEC_GRANULES {
                if c.exact {
                    got = sift_f2s3_insp_gran_exact_try(rel, part, &mut c.leaf, &mut c.bytes)?;
                } else {
                    got = granule_bytes_fast(rel, part, ncols, s.len, c)?;
                }
            } else if s.tag == SEC_SCOPE_HDR || s.tag == SEC_SCOPE_ROOT {
                let mut inline_chunks = 0u64;
                if s.tag == SEC_SCOPE_ROOT {
                    let (mut exts, mut ne) = (ptr::null_mut(), 0u32);
                    let sec_ptr = sift_part_section(part.open().raw().as_ptr(), SEC_SCOPE_ROOT);
                    sift_pg_base::host_result!(sift_f2s3_tail_scope_root_read_try(
                        rel.as_ptr(),
                        part.open().raw().as_ptr(),
                        sec_ptr.cast(),
                        &mut exts,
                        &mut ne,
                    ))?;
                    for ex in sift_pg_base::guard::opt_slice(exts, ne as usize) {
                        if ex.extent_count > 0 {
                            got += ex.len;
                            pages += payload_pages(ex.len);
                        } else {
                            inline_chunks += ex.len;
                        }
                    }
                    sift_pg_base::guard::free_opt(exts);
                }
                scope_bytes(rel, part, got + inline_chunks, c)?;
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
}
pub(super) struct DerivedCensusCtx<'a> {
    c: &'a mut Census,
    pages: u64,
    err: Option<SiftError>,
}
pub(super) unsafe extern "C" fn census_derived_cb(
    rel: *mut HostRel,
    part_id: u64,
    d: *const CSiftPartDesc,
    arg: *mut c_void,
) {
    unsafe {
        let ctx = &mut *arg.cast::<DerivedCensusCtx<'_>>();
        if ctx.err.is_some() {
            return;
        }
        let rel = &*rel;
        let part = match sift_f2s3_tail_part_open_desc_try(rel, &*d, part_id as u32) {
            Ok(p) => p,
            Err(e) => {
                ctx.err = Some(e);
                return;
            }
        };
        match stream_bytes(rel, part, ctx.c) {
            Ok(p) => ctx.pages += p,
            Err(e) => ctx.err = Some(e),
        }
    }
}
fn size_census(rel: &HostRel, info: &CInspRelInfo, c: &mut Census) -> Result<(u64, u64), SiftError> {
    unsafe {
        if info.is_empty {
            return Ok((0, 0));
        }
        let (guarded, fm) = insp_begin_census(rel, info.is_derived)?;
        let mut held = None;
        let res = (|| -> Result<u64, SiftError> {
            let live_pages = if info.is_derived {
                let mut dctx = DerivedCensusCtx { c, pages: 0, err: None };
                insp_derived_parts(rel, &mut dctx)?;
                if let Some(e) = dctx.err {
                    return Err(e);
                }
                dctx.pages
            } else {
                let mr = crate::f2::storage::root::pg_prims::mf_read_range(rel, None, None)?;
                let entries = held.insert(mr);
                let mut lp = 0u64;
                super::walk_entry_parts(rel, entries, c"sift size census part", |e, d| {
                    sift_pg_base::host_result!(sift_f2_pg_check_interrupts_try())?;
                    if (d.ext_flags & SIFT_PART_EXT_REMOTE) == 0 {
                        let part = sift_f2s3_tail_part_open_desc_try(rel, d, e.part_id as u32)?;
                        lp += stream_bytes(rel, part, c)?;
                    }
                    Ok(())
                })?;
                let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| {
                    sift_f2s3_chk_mcxt_create_try(c"sift size census scope".as_ptr(), out, eb)
                })?;
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                let sr = (|| -> Result<(), SiftError> {
                    for sc in &sift_f2s3_tail_mf_scopes_try(rel)? {
                        if (sc.flags & SIFT_SCOPEREF_HELD) != 0 && sc.header_blk != INVALID_BLOCK_NUMBER {
                            let part = insp_part_open(rel, sc.header_blk, sc.meta_gen)?;
                            lp += stream_bytes(rel, part, c)?;
                        }
                    }
                    Ok(())
                })();
                drop(_mcxt);
                pg_mcxt_delete(cx);
                sr?;
                lp
            };
            if c.exact {
                let data_pages = sift_f2s3_insp_pages_exact_try(rel, fm.nblocks, &mut c.bytes)?;
                c.bytes[Category::FsmFree as usize] += data_pages.saturating_sub(live_pages) * (BLCKSZ as u64);
            } else {
                let mut delta_pages = 0u64;
                for e in held.iter().flat_map(|mr: &crate::f2::storage::root::pg_prims::ManifestRange| mr.iter()) {
                    if (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                        delta_pages += insp_cd_npages(rel, e)?;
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
        insp_end_census(rel, guarded);
        let total = res?;
        c.bytes[Category::ManifestMeta as usize] =
            c.bytes[Category::ManifestMeta as usize].saturating_sub(c.inline_bytes);
        Ok((total, fm.total_rows))
    }
}
fn with_insp_rel<T: Default>(
    relid: u32,
    for_granules: bool,
    f: impl FnOnce(&HostRel, &CInspRelInfo) -> Result<T, SiftError>,
) -> T {
    crate::storage::root::root_global_call_out(T::default(), || insp_open(relid, for_granules, f))
}
pub fn inspect_breakdown(fcinfo: &sift_abi::HostCallInfo, relid: u32, exact: bool) -> Result<(), SiftError> {
    insp_open(relid, false, |rel, info| {
        let mut c = Census::new(0, exact);
        let (total, rows) = size_census(rel, info, &mut c)?;
        sift_f2s3_insp_emit_breakdown_try(fcinfo, &c.bytes, total, rows)
    })
}
pub fn inspect_sections(fcinfo: &sift_abi::HostCallInfo, relid: u32, exact: bool) -> Result<(), SiftError> {
    insp_open(relid, false, |rel, info| {
        let nleaf = if info.is_col { usize::try_from(info.ncols).unwrap_or(0) } else { 0 };
        let mut c = Census::new(nleaf, exact);
        let _ = size_census(rel, info, &mut c)?;
        sift_f2s3_insp_emit_sections_try(fcinfo, rel, &c.leaf, &c.bytes)
    })
}
pub fn inspect_shrink_detail(fcinfo: &sift_abi::HostCallInfo, relid: u32) -> Result<Option<u64>, SiftError> {
    insp_open(relid, false, |rel, info| {
        let mut d = 0usize;
        sift_f2s3_insp_shrink_detail_try(fcinfo, rel, info.is_empty, &mut d)?;
        Ok((!info.is_empty).then_some(d as u64))
    })
}
pub fn inspect_granules(fcinfo: &sift_abi::HostCallInfo, relid: u32) -> Result<(), SiftError> {
    insp_open(relid, true, |rel, info| {
        sift_f2s3_insp_granules_run_try(fcinfo, rel, info.is_proj, info.is_derived, info.major)
    })
}
pub extern "C" fn sift_f2s3_inspect_breakdown_rs(fcinfo: &sift_abi::HostCallInfo, relid: u32, exact: bool) -> usize {
    with_insp_rel(relid, false, |rel, info| {
        let mut c = Census::new(0, exact);
        let (total, rows) = size_census(rel, info, &mut c)?;
        sift_f2s3_insp_emit_breakdown_try(fcinfo, &c.bytes, total, rows)?;
        Ok(0usize)
    })
}
pub extern "C" fn sift_f2s3_inspect_sections_rs(fcinfo: &sift_abi::HostCallInfo, relid: u32, exact: bool) -> usize {
    with_insp_rel(relid, false, |rel, info| {
        let nleaf = if info.is_col { usize::try_from(info.ncols).unwrap_or(0) } else { 0 };
        let mut c = Census::new(nleaf, exact);
        let _ = size_census(rel, info, &mut c)?;
        sift_f2s3_insp_emit_sections_try(fcinfo, rel, &c.leaf, &c.bytes)?;
        Ok(0usize)
    })
}
pub extern "C" fn sift_f2s3_inspect_shrink_detail_rs(
    fcinfo: &sift_abi::HostCallInfo,
    relid: u32,
    isnull_out: &mut bool,
) -> usize {
    with_insp_rel(relid, false, |rel, info| {
        let mut d = 0usize;
        sift_f2s3_insp_shrink_detail_try(fcinfo, rel, info.is_empty, &mut d)?;
        *isnull_out = info.is_empty;
        Ok(d)
    })
}
pub extern "C" fn sift_f2s3_inspect_granules_rs(fcinfo: &sift_abi::HostCallInfo, relid: u32) -> usize {
    with_insp_rel(relid, true, |rel, info| {
        sift_f2s3_insp_granules_run_try(fcinfo, rel, info.is_proj, info.is_derived, info.major)?;
        Ok(0usize)
    })
}
pub fn sift_f2_index_stats(index: &HostRel, sr: &mut CSiftIndexStats) {
    unsafe {
        let cx = sift_f2s3_tail_mcxt_current();
        let v: *const CSiftPlanSnapshot = sift_plan_cache_get(index.as_ptr(), cx);
        let vr = &*v;
        sr.segments += vr.total_nparts() as i64;
        sr.rows = vr.total_rows as i64;
        sr.dead_rows = vr.total_dead as i64;
    }
}
