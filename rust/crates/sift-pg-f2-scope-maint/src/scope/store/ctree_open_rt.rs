use super::SEC_SCOPE_HDR;
use super::ctree_flip::populate_reader;

use super::pg_leaf::{
    ctree_packed_read, relation_identity, sift_host_current_mcxt, sift_pg_corrupt, sift_pg_part_open,
    sift_pg_part_section, sift_pg_part_set_read_page_if_unset,
};
use crate::c::sift_host_free;
use crate::cube::abi::Section;
use crate::cube::ent_month_read::em_read_header;
use crate::f2::consts::{SEC_SCOPE_ROOT, SIFT_SMETA_OPEN_NO_CACHE_PUT};
use crate::f2::cube::abi::{SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH, SiftScopeMetaC};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_open_range;
use crate::f2::scope::common::{SEC_SCOPE_DELTA_JOURNAL, SIFT_PART_READ_PAGE_SIZE};
use crate::host::maxalign64 as maxalign;
use crate::preagg::pdl::derived_run::sift_host_derived_rel_oid;
use crate::preagg::pdl::preagg::sift_host_preagg_is_parallel_worker;
use crate::preagg::pdl::{PDL_ELEVEL_WARNING, PDL_ERR_OBJ_NOT_IN_STATE, ereport_pg, rel_name};
use crate::scope::store::chunk::cow::{cow_spans, open_directory};
use crate::scope::store::chunk::tree_opt::{sift_rs_f2b_ctree_read_em_dir, sift_scope_ctree_opt_blob_valid};
use crate::scope::store::chunk::tree_types::{
    CScopeChunkReader, CScopeChunkTreeHdr, CScopeSubLruSlot, SIFT_SCOPE_SUB_LRU_SLOTS,
};
use crate::scope::store::cow::packed_rt::read_root_hdr;
use crate::scope::store::delta::journal::open_journal;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftManifestScopeRef;
use sift_abi::{HostRel, SiftStatus};
use sift_f2_scope_store::chunk_planes::spans_valid;
use sift_f2_scope_store::chunk_wire::missing_mask_bytes;
use sift_f2_scope_store::ctree_flip_exec::validate_ctree_hdr_prefix;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use std::ffi::CString;
pub(crate) const OPEN_CHECK_EM: u32 = 4;
pub(crate) const OPEN_SKIP_EM: u32 = 8;
/* ---- pack & chunk_tree_open ---- */
extern "C" fn ctree_close_cb(_arg: Option<&mut CScopeChunkReader>) {}
extern "C" fn ctree_trim_cb(arg: Option<&mut CScopeChunkReader>) {
    let Some(r) = arg else {
        return;
    };
    if r.lru_clock.wrapping_sub(r.trim_clock) < (SIFT_SCOPE_SUB_LRU_SLOTS as u64) {
        return;
    }
    for slot in &mut r.lru {
        if !slot.bytes.is_null() && slot.used <= r.trim_clock {
            unsafe { sift_host_free(slot.bytes) };
            *slot = CScopeSubLruSlot { stream_id: 0, sub_idx: 0, len: 0, pad: 0, used: 0, bytes: ptr::null_mut() };
        }
    }
    r.trim_clock = r.lru_clock;
}
extern "C" fn ctree_set_rel_cb(arg: Option<&mut CScopeChunkReader>, rel: Option<&HostRel>) {
    if let Some(r) = arg {
        r.rel = rel.map_or(ptr::null_mut(), HostRel::as_ptr);
        if let Some(rel) = rel {
            (r.locator, r.relhash) = relation_identity(rel);
        }
    }
}
use sift_pg_col::host::types::CSiftPart;
pub(crate) enum SummaryPart<'a> {
    Borrowed(&'a CSiftPart),
    Opened(&'a mut CSiftPart),
}
impl core::ops::Deref for SummaryPart<'_> {
    type Target = CSiftPart;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(p) => p,
            Self::Opened(p) => p,
        }
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) open_summary_part(rel: &HostRel, part: SummaryPart<'_>, m: &mut SiftScopeMetaC, flags: u32,) -> Result<bool, sift_host::SiftError> => { let cx = crate::f2::scope::store::common::mcxt_create_child(c"sift scope summary", false)?; let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx); let res = if !sift_pg_part_section(&part, SEC_SCOPE_DELTA_JOURNAL).is_null() { open_journal(rel, &part, m, flags) } else { open_tree(rel, part, m, flags) }; drop(_mcxt); let ok = res.inspect_err(|_| sift_pg_base::pg::mcxt::pg_mcxt_delete(cx.cast()))?; if ok { m.owner = cx; } else { host_mcxt_delete(cx)?; } Ok(ok) };
}
pub(crate) fn open_part_then<T>(
    rel: &HostRel,
    blk: u32,
    gen_id: u64,
    opener: impl FnOnce(SummaryPart<'_>) -> Result<T, sift_host::SiftError>,
) -> Result<T, sift_host::SiftError> {
    let mut part = sift_pg_part_open(rel, blk, gen_id)?;
    opener(SummaryPart::Opened(unsafe { part.as_mut() }))
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) open_summary_ref(rel: &HostRel, sref: &CSiftManifestScopeRef, m: &mut SiftScopeMetaC, flags: u32,) -> Result<(), sift_host::SiftError> => { let ok = open_part_then(rel, sref.header_blk, sref.meta_gen, |part| open_summary_part(rel, part, m, flags))?; if !ok { let msg = format!("The summary of scope {} is damaged.", sref.scope_ord); let cmsg = CString::new(msg).unwrap_or_default(); return sift_pg_corrupt(rel.as_ptr(), cmsg.as_ptr()); } Ok(()) };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) open_tree(
    rel: &HostRel,
    part: SummaryPart<'_>,
    m_ptr: &mut SiftScopeMetaC,
    flags: u32,
) -> Result<bool, sift_host::SiftError> => {
        let mut sec = sift_pg_part_section(&part, SEC_SCOPE_HDR);
        let cow = open_directory(rel, &part)?.map_or(ptr::null(), |d| d.raw);
        let directory = if let Some(root) = sift_pg_part_section(&part, SEC_SCOPE_ROOT).as_ref() {
            sec = root;
            Some(read_root_hdr(Some(rel), &part, root)?)
        } else {
            None
        };
        let root_prefix = directory.as_ref().map_or(0, |d| d.prefix());
        let nextents = directory.as_ref().map_or(0, |d| d.hdr.nextents);
        let packed_len = if !cow.is_null() {
            (*cow).len
        } else if !sec.is_null() {
            (*sec).len - u64::from(root_prefix)
        } else {
            0
        };
        if packed_len < (size_of::<CScopeChunkTreeHdr>() as u64) {
            return Ok(false);
        }
        let want_cache = (flags & SIFT_SMETA_OPEN_NO_CACHE_PUT) != 0;
        let r_aligned = maxalign(size_of::<CScopeChunkReader>() as u64) as usize;
        let alloc_sz =
            if want_cache { r_aligned + 16 * SIFT_PART_READ_PAGE_SIZE } else { size_of::<CScopeChunkReader>() };
        let r_raw = crate::f2::scope::store::common::host_palloc(alloc_sz, true)?;
        if r_raw.is_null() {
            return Err(crate::err_of(SiftStatus::ErrOom, "out of memory"));
        }
        let r = &mut *r_raw.cast::<CScopeChunkReader>();
        r.rel = rel.as_ptr();

        r.sec = sec.cast();
        r.cow = cow;
        r.root_prefix = root_prefix;
        r.nextents = nextents;
        r.extents = directory.map_or(ptr::null_mut(), |d| d.extents.into_raw().cast());
        r.cx = sift_host_current_mcxt();
        r.no_put = want_cache;
        r.nlru = SIFT_SCOPE_SUB_LRU_SLOTS as u32;
        if want_cache {
            r.cow_read_page = r_raw.byte_add(r_aligned).cast();
        }
        r.part = match part {
            SummaryPart::Opened(p) => {
                if want_cache && let Some(rp) = r.cow_read_page.as_mut() {
                    sift_pg_part_set_read_page_if_unset(&mut *p, rp, 15);
                }
                p
            }
            SummaryPart::Borrowed(p) => p,
        };
        if !cow.is_null() {
            let cn = (*cow).n as usize;
            let cp = crate::f2::scope::store::common::host_palloc(cn.max(1) * size_of::<*mut c_void>(), true)?;
            let ce = crate::f2::scope::store::common::host_palloc(cn.max(1) * size_of::<u64>(), false)?;
            if cp.is_null() || ce.is_null() {
                return Err(crate::err_of(SiftStatus::ErrOom, "out of memory"));
            }
            r.cow_parts = cp.cast();
            r.cow_ends = ce.cast();
            let mut end = 0u64;
            let cow_ends_s = sift_pg_base::guard::opt_slice_mut(r.cow_ends, cn);
            for (out, span) in cow_ends_s.iter_mut().zip(cow_spans(&*cow)) {
                end += span.len;
                *out = end;
            }
        }
        let mut first = [0u8; 4096];
        let head_n = packed_len.min(4096);
        ctree_packed_read(r, 0, &mut first[..head_n as usize])?;
        let Some((hdr, nspans)) = validate_ctree_hdr_prefix(&first[..64], packed_len, !cow.is_null(), nextents) else {
            return Ok(false);
        };
        let mut halloc: Vec<u8> = Vec::new();
        let hbuf = if u64::from(hdr.hot_hdr_off) > head_n {
            halloc.resize(hdr.hot_hdr_off as usize, 0);
            halloc[..head_n as usize].copy_from_slice(&first[..head_n as usize]);
            ctree_packed_read(r, head_n, &mut halloc[head_n as usize..])?;
            &halloc[..]
        } else {
            &first[..hdr.hot_hdr_off as usize]
        };
        (r.locator, r.relhash) = relation_identity(rel);
        r.hdr = hdr;
        if !populate_reader(r, hbuf, nspans, packed_len, !cow.is_null())? {
            return Ok(false);
        }
        let spans_ok = spans_valid(&r.spans[..r.nspans as usize], r.rawlen)
            && sift_scope_ctree_opt_blob_valid(r, &r.monthmap, r.cold_end, packed_len)
            && sift_scope_ctree_opt_blob_valid(r, &r.dset_stream, r.tail_start, packed_len)
            && sift_scope_ctree_opt_blob_valid(r, &r.lazy_groups, r.tail_start, packed_len)
            && sift_scope_ctree_opt_blob_valid(r, &r.opt_dir, r.tail_start, packed_len);
        if !spans_ok {
            return Ok(false);
        }
        let skip_em = (flags & OPEN_SKIP_EM) != 0;
        if !skip_em && !cow.is_null() && r.em_start < r.route_start && !sift_rs_f2b_ctree_read_em_dir(r, packed_len)? {
            return Ok(false);
        }
        let spans = opt_slice(r.em_spans, r.nem_spans as usize);
        let obj = Section::shared(r, r.rawlen);
        if sift_rs_f2a_scope_meta_open_range(m_ptr, obj, flags & !(OPEN_CHECK_EM | OPEN_SKIP_EM))? {
            let m = m_ptr;
            if skip_em {
                m.entity_month.set(Section::EMPTY);
                m.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
            } else {
                let sec = m.entity_month.get();
                if m.hdr.flags & SIFT_SMETA_EM_DAY_MASKS != 0
                    && missing_mask_bytes(spans, || em_read_header(sec), |at| sec.read(at))?
                {
                    m.entity_month.set(Section::EMPTY);
                    m.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
                    if flags & OPEN_CHECK_EM != 0 {
                        return sift_pg_corrupt(
                            rel.as_ptr(),
                            c"Entity-month section damaged by an older version. REINDEX the index.".as_ptr(),
                        )
                        .map(|()| false);
                    }
                    if !sift_host_preagg_is_parallel_worker()
                        && super::open::first_em_warning(sift_host_derived_rel_oid(Some(rel)))
                    {
                        ereport_pg(
                            PDL_ELEVEL_WARNING,
                            PDL_ERR_OBJ_NOT_IN_STATE,
                            &format!("ignoring damaged entity-month summary in sift index \"{}\"", rel_name(rel.as_ptr())),
                            None,
                            Some("Run REINDEX INDEX on the sift_scope index to rebuild the summary."),
                        )?;
                    }
                }
            }
            m.chunk_reader = r_raw.cast();
            m.chunk_close = (ctree_close_cb as *const u8).cast();
            m.chunk_rebind = (ctree_set_rel_cb as *const u8).cast();
            m.chunk_trim = (ctree_trim_cb as *const u8).cast();
            return Ok(true);
        }
        Ok(false)
    };
}
