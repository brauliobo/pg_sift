use super::CScopeEmSpan;
use super::SEC_SCOPE_HDR;
use super::ctree_flip::{sift_rs_f2b_ctree_populate_reader, sift_rs_f2b_ctree_validate_hdr};
use super::pack_open::sift_rs_f2b_ctree_open;
use super::pg_leaf::{
    sift_f2b_hook_ctree_packed_read, sift_host_current_mcxt, sift_pg_corrupt, sift_pg_part_open, sift_pg_part_section,
    sift_pg_part_set_read_page_if_unset, sift_pg_rel_locator_hash,
};
use crate::c::sift_host_free;
use crate::cube::abi::Section;
use crate::cube::ent_month_read::em_read_header;
use crate::f2::consts::{SEC_SCOPE_COW_DIR, SEC_SCOPE_ROOT, SIFT_SMETA_OPEN_NO_CACHE_PUT};
use crate::f2::cube::abi::{
    SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH, SiftScopeEntityMonthEntryC, SiftScopeMetaC,
};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_open_range;
use crate::f2::scope::common::{SEC_SCOPE_DELTA_JOURNAL, SIFT_PART_READ_PAGE_SIZE};
use crate::host::maxalign64 as maxalign;
use crate::host::sift_scope_spans_valid;
use crate::preagg::pdl::{PDL_ELEVEL_WARNING, PDL_ERR_OBJ_NOT_IN_STATE, ereport_pg, rel_name};
use crate::scope::store::chunk::cow::{CScopeCowSpan, sift_rs_f2b_cow_open};
use crate::scope::store::chunk::tree_opt::{sift_rs_f2b_ctree_read_em_dir, sift_scope_ctree_opt_blob_valid};
use crate::scope::store::chunk::tree_types::{
    CScopeChunkReader, CScopeChunkTreeHdr, CScopeSubLruSlot, SIFT_SCOPE_SUB_LRU_SLOTS,
};
use crate::scope::store::cow::root::sift_rs_f2b_scope_root_read;
use crate::scope::store::delta::journal::sift_rs_f2b_dj_open;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftManifestScopeRef;
use sift_abi::{HostRel, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use std::ffi::CString;
/* ---- pack & chunk_tree_open ---- */
unsafe extern "C" fn ctree_close_cb(_arg: *mut c_void) {}
unsafe extern "C" fn ctree_trim_cb(arg: *mut c_void) {
    unsafe {
        let r = &mut *arg.cast::<CScopeChunkReader>();
        if r.lru_clock.wrapping_sub(r.trim_clock) < (SIFT_SCOPE_SUB_LRU_SLOTS as u64) {
            return;
        }
        for slot in &mut r.lru {
            if !slot.bytes.is_null() && slot.used <= r.trim_clock {
                sift_host_free(slot.bytes);
                *slot = CScopeSubLruSlot { stream_id: 0, sub_idx: 0, len: 0, pad: 0, used: 0, bytes: ptr::null_mut() };
            }
        }
        r.trim_clock = r.lru_clock;
    }
}
unsafe extern "C" fn ctree_set_rel_cb(arg: *mut c_void, rel: *mut HostRel) {
    unsafe {
        if !arg.is_null() {
            let r = &mut *arg.cast::<CScopeChunkReader>();
            r.rel = rel;
            if !rel.is_null() {
                sift_pg_rel_locator_hash(rel, &mut r.locator, &mut r.relhash);
            }
        }
    }
}
pub(crate) unsafe fn sift_f2b_hook_scope_open_part_run(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    m: *mut SiftScopeMetaC,
    flags: u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        let cx = crate::f2::scope::store::common::mcxt_create_child(c"sift scope summary", false)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let mut ok = false;
        let is_dj = !sift_pg_part_section(part, SEC_SCOPE_DELTA_JOURNAL).is_null();
        let res = if is_dj {
            sift_pg_base::guard::call_host(|err| {
                crate::guard::run_ffi(err, || sift_rs_f2b_dj_open(rel, part, m.cast(), flags, &mut ok))
            })
        } else {
            sift_rs_f2b_ctree_open(rel, part, m.cast(), flags, &mut ok)
        };
        drop(_mcxt);
        if let Err(e) = res {
            sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
            return Err(e);
        }
        if ok {
            (*m.cast::<SiftScopeMetaC>()).owner = cx;
        } else {
            host_mcxt_delete(cx)?;
        }
        *ok_out = ok;
        Ok(())
    }
}
pub(crate) unsafe fn open_part_then(
    rel: *mut HostRel,
    blk: u32,
    gen_id: u64,
    opener: impl FnOnce(*const sift_pg_col::host::types::CSiftPart) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    let mut part = ptr::null_mut();
    unsafe { sift_pg_part_open(rel, blk, gen_id, 0, &mut part) }?;
    opener(part)
}
pub(crate) unsafe fn sift_f2b_hook_scope_open_ref_run(
    rel: *mut HostRel,
    sref_ptr: *const CSiftManifestScopeRef,
    m: *mut c_void,
    flags: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (sref, mut ok) = (&*sref_ptr, false);
        open_part_then(rel, sref.header_blk, sref.meta_gen, |part| {
            sift_f2b_hook_scope_open_part_run(rel, part, m.cast(), flags, &mut ok)
        })?;
        if !ok {
            let msg = format!("The summary of scope {} is damaged.", sref.scope_ord);
            let cmsg = CString::new(msg).unwrap_or_default();
            return sift_pg_corrupt(rel, cmsg.as_ptr());
        }
        Ok(())
    }
}
// Before the writer preserved masks, compact spans advanced past cubes but not their masks.
// Compare the last reconstructed cube end with the next independent offset.
fn missing_mask_bytes(sec: Section<'_>, spans: &[CScopeEmSpan]) -> Result<bool, sift_host::SiftError> {
    let mut compact = spans.iter().filter(|s| s.entries != 0).peekable();
    if compact.peek().is_none() {
        return Ok(false);
    }
    let damaged = || sift_host::SiftError::corrupt_index("damaged entity-month directory");
    let hdr = em_read_header(sec)?.ok_or_else(damaged)?;
    let size = size_of::<SiftScopeEntityMonthEntryC>() as u64;
    let end = hdr.entries_off + u64::from(hdr.nentries) * size;
    for span in compact {
        let next = span.raw_off + u64::from(span.raw_len);
        if span.raw_off < hdr.entries_off || next > end || !(end - next).is_multiple_of(size) {
            return Err(damaged());
        }
        let last: SiftScopeEntityMonthEntryC = sec.read(next - size)?;
        let at = last.cube_off.checked_add(u64::from(last.cube_len)).ok_or_else(damaged)?;
        let gap = if next == end {
            let limit = hdr.fences_off.checked_sub(hdr.cubes_off).ok_or_else(damaged)?;
            limit.checked_sub(at).ok_or_else(damaged)? > 7
        } else {
            let following: SiftScopeEntityMonthEntryC = sec.read(next)?;
            following.cube_off.checked_sub(at).ok_or_else(damaged)? > 0
        };
        if gap {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) unsafe fn sift_f2b_hook_ctree_open_run(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    m_ptr: *mut SiftScopeMetaC,
    flags: u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        let mut sec = sift_pg_part_section(part, SEC_SCOPE_HDR);
        let mut cow = ptr::null();
        if !sift_pg_part_section(part, SEC_SCOPE_COW_DIR).is_null() {
            sift_rs_f2b_cow_open(rel, part, sec.cast(), &mut cow)?;
        }
        let mut root_prefix = 0u32;
        let mut nextents = 0u32;
        let mut extents = ptr::null_mut();
        let root = sift_pg_part_section(part, SEC_SCOPE_ROOT);
        if !root.is_null() {
            sec = root;
            sift_rs_f2b_scope_root_read(rel, part, sec.cast(), &raw mut extents, &mut nextents, &mut root_prefix)?;
        }
        let packed_len = if !cow.is_null() {
            (*cow).len
        } else if !sec.is_null() {
            (*sec).len - u64::from(root_prefix)
        } else {
            0
        };
        if packed_len < (size_of::<CScopeChunkTreeHdr>() as u64) {
            return Ok(());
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
        r.rel = rel;
        r.part = part;
        r.sec = sec.cast();
        r.cow = cow;
        r.root_prefix = root_prefix;
        r.nextents = nextents;
        r.extents = extents;
        r.cx = sift_host_current_mcxt();
        r.no_put = want_cache;
        r.nlru = SIFT_SCOPE_SUB_LRU_SLOTS as u32;
        if want_cache {
            r.cow_read_page = r_raw.byte_add(r_aligned).cast();
            sift_pg_part_set_read_page_if_unset(part.cast_mut(), r.cow_read_page, 15);
        }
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
            for i in 0..cn {
                end += (*cow.add(1).cast::<CScopeCowSpan>().add(i)).len;
                cow_ends_s[i] = end;
            }
        }
        let mut first = [0u8; 4096];
        let head_n = packed_len.min(4096);
        sift_f2b_hook_ctree_packed_read(r_raw.cast(), 0, head_n, first.as_mut_ptr().cast())?;
        let mut hdr = CScopeChunkTreeHdr::default();
        let mut nspans_i = 0u32;
        if !sift_rs_f2b_ctree_validate_hdr(
            opt_slice(first.as_ptr(), 64),
            packed_len,
            !cow.is_null(),
            nextents,
            &mut hdr,
            &mut nspans_i,
        ) {
            return Ok(());
        }
        let mut halloc: Vec<u8> = Vec::new();
        let hbuf_ptr = if u64::from(hdr.hot_hdr_off) > head_n {
            halloc.resize(hdr.hot_hdr_off as usize, 0);
            halloc[..head_n as usize].copy_from_slice(&first[..head_n as usize]);
            sift_f2b_hook_ctree_packed_read(
                r_raw.cast(),
                head_n,
                u64::from(hdr.hot_hdr_off) - head_n,
                halloc.as_mut_ptr().add(head_n as usize).cast(),
            )?;
            halloc.as_ptr()
        } else {
            first.as_ptr()
        };
        sift_pg_rel_locator_hash(rel, &mut r.locator, &mut r.relhash);
        r.hdr = hdr;
        let mut pop_ok = false;
        sift_rs_f2b_ctree_populate_reader(r_raw.cast(), hbuf_ptr, nspans_i, packed_len, !cow.is_null(), &mut pop_ok)?;
        if !pop_ok {
            return Ok(());
        }
        let spans_ok = sift_scope_spans_valid(r.spans.as_ptr().cast(), r.nspans, r.rawlen)
            && sift_scope_ctree_opt_blob_valid(r, &r.monthmap, r.cold_end, packed_len)
            && sift_scope_ctree_opt_blob_valid(r, &r.dset_stream, r.tail_start, packed_len)
            && sift_scope_ctree_opt_blob_valid(r, &r.lazy_groups, r.tail_start, packed_len)
            && sift_scope_ctree_opt_blob_valid(r, &r.opt_dir, r.tail_start, packed_len);
        if !spans_ok {
            return Ok(());
        }
        if !cow.is_null() && r.em_start < r.route_start {
            let mut em_ok = false;
            sift_rs_f2b_ctree_read_em_dir(r, packed_len, &mut em_ok)?;
            if !em_ok {
                return Ok(());
            }
        }
        let spans = opt_slice(r.em_spans, r.nem_spans as usize);
        let obj = Section::shared(ptr::from_mut(r), r.rawlen);
        if sift_rs_f2a_scope_meta_open_range(m_ptr.cast::<SiftScopeMetaC>(), obj, flags)? {
            let m = &mut *m_ptr.cast::<SiftScopeMetaC>();
            if m.hdr.flags & SIFT_SMETA_EM_DAY_MASKS != 0 && missing_mask_bytes(m.entity_month.get(), spans)? {
                m.entity_month.set(Section::EMPTY);
                m.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
                ereport_pg(
                    PDL_ELEVEL_WARNING,
                    PDL_ERR_OBJ_NOT_IN_STATE,
                    &format!("ignoring damaged entity-month summary in sift index \"{}\"", rel_name(rel)),
                    None,
                    Some("Run REINDEX INDEX on the sift_scope index to rebuild the summary."),
                )?;
            }
            m.chunk_reader = r_raw.cast();
            m.chunk_close = (ctree_close_cb as *const u8).cast();
            m.chunk_rebind = (ctree_set_rel_cb as *const u8).cast();
            m.chunk_trim = (ctree_trim_cb as *const u8).cast();
            *ok_out = true;
        }
        Ok(())
    }
}
