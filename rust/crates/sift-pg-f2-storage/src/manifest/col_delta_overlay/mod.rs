pub mod iter;
pub mod map;
use super::{
    internal_err, page_get_used, page_opaque_gen, sift_r3_current_mcxt, sift_r3_pfree,
    sift_tid_block_bit, try_alloc, try_realloc,
};
use crate::f2::manifest::col_delta_batch::{
    sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next, sift_col_delta_recs_patch,
};
use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaPatch, CSiftColDeltaRecs, SIFT_CDCOL_IS_NULL, SIFT_CDENT_FLAG_BATCH,
    SIFT_CELL_STR, col_kind, hdr_tid,
};
use crate::manifest::col_delta::{CSiftColDeltaPageData, cd_part_bit, decode_col};
use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::AtomicPtr;
pub use iter::{sift_col_delta_patches_all, sift_col_delta_patches_of};
use sift_abi::HostMemCtx;
use sift_f2_manifest::col_delta::{SiftColDeltaEntryHdr, visit_records};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;
pub(crate) use sift_pg_table::types::SIFT_COL_DELTA_MAP_LAYERS;
const COLLECT_STR_CHUNK: usize = 65_536;
pub use crate::abi::sift_types::CSiftStrCell;
pub use crate::f2::storage::col_delta::delta_reader::CSiftColDeltaGranMap;
pub use sift_pg_table::types::{
    CSiftColDeltaCollector, CSiftColDeltaPartMap, CSiftColDeltaPatchIter,
};
pub(crate) use sift_pg_table::types::{Collected, StrChunk};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COverlayCells {
    pub kind: u32,
    pub i: *mut i64,
    pub f: *mut f64,
    pub s: *mut CSiftStrCell,
    pub isnull: *mut bool,
    pub tagp: *mut *mut u8,
    pub nrows: u32,
    pub cx: *mut HostMemCtx,
}
pub(super) static PM_ROOT: AtomicPtr<HostMemCtx> = AtomicPtr::new(ptr::null_mut());
pub(super) use crate::manifest::fm::{
    sift_r3_cache_create_context_in_try, sift_r3_cache_create_context_try,
    sift_r3_cache_delete_context, sift_r3_cd_for_gen_try, sift_r3_cd_keep_try,
    sift_r3_cd_observer_notify_try, sift_r3_cd_ops_visible_try, sift_r3_lru_hold,
    sift_r3_lru_release, sift_r3_mem_release_os, sift_r3_phase_visit_pm_ref,
    sift_r3_phase_visit_pm_unref, sift_r3_register_pm_hold_try,
};
#[inline]
pub(super) fn cell_cmp(
    ga: u32,
    a: &CSiftColDeltaPatch,
    gb: u32,
    b: &CSiftColDeltaPatch,
) -> Ordering {
    ga.cmp(&gb)
        .then_with(|| a.attnum.cmp(&b.attnum))
        .then_with(|| a.row_ordinal.cmp(&b.row_ordinal))
}
#[inline]
pub(super) fn is_string(p: &CSiftColDeltaPatch) -> bool {
    col_kind(p.flags) == SIFT_CELL_STR && (p.flags & SIFT_CDCOL_IS_NULL) == 0
}
#[inline]
fn record_cut(page: &[u8; BLCKSZ], end: usize) -> u64 {
    let pgen = page_opaque_gen(page);
    if pgen == 0 {
        return 0;
    }
    let pos = ((end - size_of::<CSiftColDeltaPageData>()) >> 3) as u16;
    (pgen << 16) | u64::from(pos)
}
#[inline]
pub(super) fn page_part_gen_bloom(page: &[u8; BLCKSZ]) -> u64 {
    let off = SIFT_PAGE_DATA_OFFSET + 40;
    let mut b = [0u8; 8];
    b.copy_from_slice(&page[off..off + 8]);
    u64::from_ne_bytes(b)
}
fn alloc_collector_in_current_cx() -> Result<*mut CSiftColDeltaCollector, SiftError> {
    unsafe {
        let cx = sift_r3_current_mcxt();
        Ok(try_alloc(cx, size_of::<CSiftColDeltaCollector>(), true, false)?.cast())
    }
}
pub unsafe fn sift_rs_col_delta_collector_new(
    out: *mut *mut CSiftColDeltaCollector,
) -> Result<(), sift_host::SiftError> {
    unsafe { *out = alloc_collector_in_current_cx()? };
    Ok(())
}
pub unsafe fn sift_col_delta_collector_free(c: *mut CSiftColDeltaCollector) {
    unsafe {
        let col = &mut *c;
        while !col.strs.is_null() {
            let next = (*col.strs).next;
            sift_r3_pfree(col.strs);
            col.strs = next;
        }
        if !col.v.is_null() {
            sift_r3_pfree(col.v);
        }
        sift_r3_pfree(c);
    }
}
pub unsafe fn sift_col_delta_collected(c: *const CSiftColDeltaCollector) -> u64 {
    unsafe { (*c).n }
}
pub unsafe fn sift_col_delta_collector_page(c: *mut CSiftColDeltaCollector, depth: u16) {
    unsafe { (*c).seq = u32::from(depth) << 16 };
}
pub unsafe fn sift_col_delta_collector_set_cut(c: *mut CSiftColDeltaCollector, cut: u64) {
    unsafe { (*c).cur_cut = cut };
}
unsafe fn collector_keep(
    c: &mut CSiftColDeltaCollector,
    s: *const u8,
    len: usize,
) -> Result<*const u8, SiftError> {
    unsafe {
        if c.strs.is_null() || (*c.strs).left < len {
            let cap = COLLECT_STR_CHUNK.max(len);
            let k: *mut StrChunk = try_alloc(
                sift_r3_current_mcxt(),
                size_of::<StrChunk>() + cap,
                false,
                false,
            )?
            .cast();
            *k = StrChunk {
                next: c.strs,
                left: cap,
                at: k.add(1).cast(),
            };
            c.strs = k;
        }
        let chunk = &mut *c.strs;
        let dst = chunk.at;
        if len > 0 {
            sift_pg_base::guard::copy_opt(s, dst, len);
        }
        chunk.at = chunk.at.add(len);
        chunk.left -= len;
        Ok(dst)
    }
}
unsafe fn collect_patch(
    c: &mut CSiftColDeltaCollector,
    h: &SiftColDeltaEntryHdr,
    mut p: CSiftColDeltaPatch,
) -> Result<(), SiftError> {
    unsafe {
        if is_string(&p) {
            let kept = collector_keep(c, p.val_bits as usize as *const u8, p.vlen as usize)?;
            p.val_bits = kept as usize as u64;
        }
        if c.n == c.cap {
            let cap = (c.cap * 2).max(64);
            let bytes = (cap as usize) * size_of::<Collected>();
            c.v = if c.v.is_null() {
                try_alloc(sift_r3_current_mcxt(), bytes, false, true)?.cast()
            } else {
                try_realloc(c.v.cast(), bytes, true)?.cast()
            };
            c.cap = cap;
        }
        c.v.add(c.n as usize).write(Collected {
            granule: h.granule_id,
            seq: c.seq,
            cut: c.cur_cut,
            p,
        });
        c.n += 1;
        Ok(())
    }
}
#[inline]
fn collect_done(c: &mut CSiftColDeltaCollector, h: &SiftColDeltaEntryHdr) {
    c.seq = c.seq.wrapping_add(1);
    c.tid_bloom |= sift_tid_block_bit(hdr_tid(h));
}
unsafe fn collect_record_inner(
    c: &mut CSiftColDeltaCollector,
    record: &[u8],
    h: &SiftColDeltaEntryHdr,
) -> Result<(), SiftError> {
    let invalid = || internal_err("a column delta page was read before it was checked");
    let mut bytes = record
        .get(size_of::<SiftColDeltaEntryHdr>()..)
        .ok_or_else(invalid)?;
    for _ in 0..h.ncols {
        let (mut patch, _) = decode_col(&mut bytes).ok_or_else(invalid)?;
        patch.row_ordinal = h.row_ordinal;
        unsafe { collect_patch(c, h, patch)? };
    }
    collect_done(c, h);
    Ok(())
}
pub unsafe fn sift_rs_col_delta_collect_record(
    c: &mut CSiftColDeltaCollector,
    rec: *const u8,
    h: &SiftColDeltaEntryHdr,
) -> Result<(), SiftError> {
    unsafe {
        collect_record_inner(
            c,
            sift_pg_base::guard::opt_slice(rec, usize::from(h.rec_bytes)),
            h,
        )
    }
}
unsafe fn collect_entry(
    c: &mut CSiftColDeltaCollector,
    record: &[u8],
    h: &SiftColDeltaEntryHdr,
) -> Result<(), SiftError> {
    unsafe {
        if (h.flags & SIFT_CDENT_FLAG_BATCH) == 0 {
            return collect_record_inner(c, record, h);
        }
        let mut recs = Box::new(<CSiftColDeltaRecs as sift_pg_base::zero::FromZeros>::new_zeroed());
        let range = record.as_ptr_range();
        sift_col_delta_recs_init_hdrs(&mut *recs, range.start, range.end);
        let recs_ref = &mut *recs;
        let (mut row, mut rec) = (SiftColDeltaEntryHdr::default(), ptr::null());
        while sift_col_delta_recs_next(recs_ref, &mut rec, &mut row) {
            if !rec.is_null() {
                sift_rs_col_delta_collect_record(c, rec, &row)?;
            } else {
                for k in 0..usize::from(row.ncols) {
                    collect_patch(c, &row, sift_col_delta_recs_patch(recs_ref, k))?;
                }
                collect_done(c, &row);
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_page_cut(
    page: *const u8,
    from_used: u32,
    part_gen: u64,
    keep: *const c_void,
    ctx: *mut c_void,
    out_cut: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let buf = &*page.cast::<[u8; BLCKSZ]>();
        let used = page_get_used(buf);
        if part_gen != 0 && (page_part_gen_bloom(buf) & cd_part_bit(part_gen)) == 0 {
            *out_cut = used;
            return Ok(());
        }
        let mut cut = used;
        visit_records(
            &buf[SIFT_PAGE_DATA_OFFSET..],
            from_used,
            used,
            |at, _, h| {
                if part_gen == 0 || h.part_gen == part_gen {
                    let mut ok = false;
                    { sift_r3_cd_keep_try(keep, ctx, h.xmin, &mut ok) }?;
                    if !ok {
                        cut = at as u32;
                        return Ok(false);
                    }
                }
                Ok(true)
            },
        )?;
        *out_cut = cut;
        Ok(())
    }
}

pub(super) unsafe fn collect_page_inner(
    c: &mut CSiftColDeltaCollector,
    buf: &[u8; BLCKSZ],
    from_used: u32,
    to_used: u32,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    max_cut: u64,
    visible: impl Fn(u32, u32) -> Result<bool, SiftError>,
) -> Result<Option<&'static core::ffi::CStr>, SiftError> {
    if (page_part_gen_bloom(buf) & cd_part_bit(part_gen)) == 0 {
        return Ok(None);
    }
    let mut why = None;
    visit_records(
        &buf[SIFT_PAGE_DATA_OFFSET..],
        from_used,
        to_used,
        |at, record, h| {
            if h.part_gen != part_gen || !visible(h.xmin, h.cid)? {
                return Ok(true);
            }
            if h.granule_id >= ngranules {
                why = Some(c"a column delta record names a granule the part does not have");
                return Ok(false);
            }
            if granule == u32::MAX || h.granule_id == granule {
                let cut = record_cut(buf, at + record.len());
                if cut <= max_cut {
                    c.cur_cut = cut;
                    unsafe { collect_entry(c, record, h)? };
                }
            }
            Ok(true)
        },
    )?;
    Ok(why)
}
#[derive(Debug)]
pub struct SiftRsColDeltaCollectPageArgs {
    pub c: *mut CSiftColDeltaCollector,
    pub page: *const u8,
    pub from_used: u32,
    pub to_used: u32,
    pub part_gen: u64,
    pub ngranules: u32,
    pub granule: u32,
    pub ops: *const c_void,
    pub why: *mut *const c_char,
    pub out_ok: *mut bool,
}
pub unsafe fn sift_rs_col_delta_collect_page(
    SiftRsColDeltaCollectPageArgs {
        c,
        page,
        from_used,
        to_used,
        part_gen,
        ngranules,
        granule,
        ops,
        why,
        out_ok,
    }: SiftRsColDeltaCollectPageArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let buf = &*page.cast::<[u8; BLCKSZ]>();
        let reason = collect_page_inner(
            &mut *c,
            buf,
            from_used,
            to_used,
            part_gen,
            ngranules,
            granule,
            u64::MAX,
            |xmin, cid| sift_r3_cd_ops_visible_try(ops, xmin, cid),
        )?;
        if let Some(reason) = reason
            && !why.is_null()
        {
            *why = reason.as_ptr();
        }
        *out_ok = reason.is_none();
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_collect_page_by_gen(
    page: *const u8,
    from_used: u32,
    to_used: u32,
    ops: *const c_void,
    for_gen: *const c_void,
    ctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let buf = &*page.cast::<[u8; BLCKSZ]>();
        visit_records(
            &buf[SIFT_PAGE_DATA_OFFSET..],
            from_used,
            to_used,
            |at, record, h| {
                if sift_r3_cd_ops_visible_try(ops, h.xmin, h.cid)? {
                    let mut col = ptr::null_mut();
                    sift_r3_cd_for_gen_try(for_gen, ctx, h.part_gen, h.granule_id, &mut col)?;
                    if !col.is_null() {
                        let rec_end = at + record.len();
                        (*col).cur_cut = record_cut(buf, rec_end);
                        collect_entry(&mut *col, record, h)?;
                    }
                }
                Ok(true)
            },
        )
    }
}
