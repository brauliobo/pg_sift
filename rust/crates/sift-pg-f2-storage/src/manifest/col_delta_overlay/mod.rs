pub mod iter;
pub mod map;
use super::{SiftPageOpaque, internal_err, page_used, sift_r3_pfree, tid_block_bit, try_alloc, try_realloc};
use crate::f2::manifest::col_delta_batch::{
    sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next, sift_col_delta_recs_patch,
};
use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaPatch, CSiftColDeltaRecs, SIFT_CDCOL_IS_NULL, SIFT_CDENT_FLAG_BATCH, SIFT_CELL_STR, col_kind, hdr_tid,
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
use sift_pg_base::pg::xact;
use sift_pg_base::pg::{McxtOps as _, McxtRef};
pub(crate) use sift_pg_table::types::SIFT_COL_DELTA_MAP_LAYERS;
const COLLECT_STR_CHUNK: usize = 65_536;
pub use crate::abi::sift_types::CSiftStrCell;
pub use crate::f2::storage::col_delta::delta_reader::CSiftColDeltaGranMap;
pub use sift_pg_table::types::{CSiftColDeltaCollector, CSiftColDeltaPartMap, CSiftColDeltaPatchIter};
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
    pm_unref_cb, sift_r3_cd_ops_visible_try, sift_r3_phase_visit_pm_ref, sift_r3_phase_visit_pm_unref,
};
#[inline]
pub(super) fn cell_cmp(ga: u32, a: &CSiftColDeltaPatch, gb: u32, b: &CSiftColDeltaPatch) -> Ordering {
    ga.cmp(&gb).then_with(|| a.attnum.cmp(&b.attnum)).then_with(|| a.row_ordinal.cmp(&b.row_ordinal))
}
#[inline]
pub(super) fn is_string(p: &CSiftColDeltaPatch) -> bool {
    col_kind(p.flags) == SIFT_CELL_STR && (p.flags & SIFT_CDCOL_IS_NULL) == 0
}
#[inline]
fn record_cut(page: &[u8; BLCKSZ], end: usize) -> u64 {
    let pgen = SiftPageOpaque::decode(page).generation;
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
pub fn sift_rs_col_delta_collector_new(
    cx: McxtRef<'_>,
) -> Result<sift_pg_base::pg::PgBox<'_, CSiftColDeltaCollector>, SiftError> {
    cx.boxed(CSiftColDeltaCollector {
        v: ptr::null_mut(),
        n: 0,
        cap: 0,
        seq: 0,
        cur_cut: 0,
        tid_bloom: 0,
        strs: ptr::null_mut(),
    })
}
pub fn sift_col_delta_collector_free(mut col: sift_pg_base::pg::PgBox<'_, CSiftColDeltaCollector>) {
    unsafe {
        while !col.strs.is_null() {
            let next = (*col.strs).next;
            sift_r3_pfree(col.strs);
            col.strs = next;
        }
        if !col.v.is_null() {
            sift_r3_pfree(col.v);
        }
    }
}
fn collector_keep(c: &mut CSiftColDeltaCollector, patch: &mut CSiftColDeltaPatch) -> Result<(), SiftError> {
    let bytes = unsafe { sift_pg_base::guard::opt_slice(patch.val_bits as usize as *const u8, patch.vlen as usize) };
    let len = bytes.len();
    unsafe {
        if c.strs.is_null() || (*c.strs).left < len {
            let cap = COLLECT_STR_CHUNK.max(len);
            let k: *mut StrChunk = try_alloc::<StrChunk>(
                McxtRef::from_raw(xact::current_context()),
                1 + cap.div_ceil(size_of::<StrChunk>()),
                false,
            )?
            .into_raw()
            .cast();
            *k = StrChunk { next: c.strs, left: cap, at: k.add(1).cast() };
            c.strs = k;
        }
        let chunk = &mut *c.strs;
        let dst = chunk.at;
        if len > 0 {
            sift_pg_base::guard::copy_opt(bytes.as_ptr(), dst, len);
        }
        chunk.at = chunk.at.add(len);
        chunk.left -= len;
        patch.val_bits = dst as usize as u64;
        Ok(())
    }
}
fn collect_patch(
    c: &mut CSiftColDeltaCollector,
    h: &SiftColDeltaEntryHdr,
    mut p: CSiftColDeltaPatch,
) -> Result<(), SiftError> {
    let c_raw = c as *mut CSiftColDeltaCollector;
    unsafe {
        if is_string(&p) {
            collector_keep(c, &mut p)?;
        }
        if (*c_raw).n == (*c_raw).cap {
            let cap = ((*c_raw).cap * 2).max(64);

            (*c_raw).v = if (*c_raw).v.is_null() {
                try_alloc::<Collected>(McxtRef::from_raw(xact::current_context()), cap as usize, true)?
                    .into_raw()
                    .cast()
            } else {
                try_realloc::<Collected>(
                    sift_pg_base::guard::opt_slice_mut((*c_raw).v.cast(), (*c_raw).cap as usize),
                    cap as usize,
                    true,
                )?
                .into_raw()
                .cast()
            };
            (*c_raw).cap = cap;
        }
        (*c_raw).v.add((*c_raw).n as usize).write(Collected {
            granule: h.granule_id,
            seq: (*c_raw).seq,
            cut: (*c_raw).cur_cut,
            p,
        });
        (*c_raw).n += 1;
        Ok(())
    }
}
#[inline]
fn collect_done(c: &mut CSiftColDeltaCollector, h: &SiftColDeltaEntryHdr) {
    c.seq = c.seq.wrapping_add(1);
    c.tid_bloom |= tid_block_bit(hdr_tid(h));
}
pub fn collect_record_inner(
    c: &mut CSiftColDeltaCollector,
    record: &[u8],
    h: &SiftColDeltaEntryHdr,
) -> Result<(), SiftError> {
    let invalid = || internal_err("a column delta page was read before it was checked");
    let mut bytes = record.get(size_of::<SiftColDeltaEntryHdr>()..).ok_or_else(invalid)?;
    for _ in 0..h.ncols {
        let (mut patch, _) = decode_col(&mut bytes).ok_or_else(invalid)?;
        patch.row_ordinal = h.row_ordinal;
        collect_patch(c, h, patch)?;
    }
    collect_done(c, h);
    Ok(())
}
fn collect_entry(c: &mut CSiftColDeltaCollector, record: &[u8], h: &SiftColDeltaEntryHdr) -> Result<(), SiftError> {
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
                collect_record_inner(c, sift_pg_base::guard::opt_slice(rec, usize::from(row.rec_bytes)), &row)?;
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
pub fn sift_rs_col_delta_page_cut(
    buf: &[u8; BLCKSZ],
    from_used: u32,
    part_gen: u64,
    mut keep: impl FnMut(u32) -> Result<bool, SiftError>,
) -> Result<u32, SiftError> {
    let used = page_used(buf) as u32;
    if part_gen != 0 && page_part_gen_bloom(buf) & cd_part_bit(part_gen) == 0 {
        return Ok(used);
    }
    let mut cut = used;
    visit_records(&buf[SIFT_PAGE_DATA_OFFSET..], from_used, used, |at, _, h| {
        if (part_gen == 0 || h.part_gen == part_gen) && !keep(h.xmin)? {
            cut = at as u32;
            return Ok(false);
        }
        Ok(true)
    })?;
    Ok(cut)
}

pub(super) fn collect_page_inner(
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
    visit_records(&buf[SIFT_PAGE_DATA_OFFSET..], from_used, to_used, |at, record, h| {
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
                collect_entry(c, record, h)?;
            }
        }
        Ok(true)
    })?;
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
pub fn sift_rs_col_delta_collect_page(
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
            |xmin, cid| sift_r3_cd_ops_visible_try(&*ops.cast(), xmin, cid),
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
pub fn sift_rs_col_delta_collect_page_by_gen(
    buf: &[u8; BLCKSZ],
    from_used: u32,
    to_used: u32,
    ops: &sift_pg_table::leaf::cd_exec::CSiftColDeltaOps,
    mut with_collector: impl FnMut(
        u64,
        u32,
        &mut dyn FnMut(&mut CSiftColDeltaCollector) -> Result<(), SiftError>,
    ) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    {
        visit_records(&buf[SIFT_PAGE_DATA_OFFSET..], from_used, to_used, |at, record, h| {
            if sift_r3_cd_ops_visible_try(ops, h.xmin, h.cid)? {
                with_collector(h.part_gen, h.granule_id, &mut |col| {
                    col.cur_cut = record_cut(buf, at + record.len());
                    collect_entry(col, record, h)
                })?;
            }
            Ok(true)
        })
    }
}
