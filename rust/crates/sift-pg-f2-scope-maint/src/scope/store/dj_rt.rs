use super::SIFT_SMETA_DICT64;
use super::impact_members::CScopeKeyRangeChunk;
use super::pack_open::{sift_rs_f2b_ctree_open, sift_rs_f2b_scope_open_ref};
use super::pg_leaf::{
    sift_pg_col_meta_caps, sift_pg_invariant_fail, sift_pg_maint_can_write_since, sift_pg_manifest_new_gen,
    sift_pg_part_header_blk, sift_pg_part_open, sift_pg_part_read_sec_bytes, sift_pg_part_section,
    sift_pg_part_write_cost, sift_pg_seg_corrupt,
};
use super::route_members::CSiftPairCkptV2Hdr;
use super::scan_storage::sift_rs_f2b_write_sections;
use super::types::CScopeStorageFull;
use crate::c::sift_host_free;
use crate::cube::abi::Section;
use crate::f2::cube::abi::{SiftPairCkptV2HdrC, SiftScopeMetaC, SiftScopePoolC};

use crate::f2::cube::object::{sift_rs_f2a_scope_meta_close, sift_rs_f2a_scope_meta_open_range};
use crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_read_hdr;
use crate::f2::scope::common::{
    SEC_SCOPE_DELTA_JOURNAL, SIFT_F25_SCOPE_OPT_SPLIT, SIFT_SEC_FLAG_REQUIRED, SIFT_SMETA_NATIVE_V3,
};
pub(crate) use crate::host::sift_fsm_note_orphans;
use crate::scope::store::chunk::planes_io::sift_rs_f2b_ctree_verify;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
pub(crate) use crate::scope::store::pg::{
    sift_pg_bridge_pin_rel, sift_pg_bridge_register_cbs, sift_pg_bridge_register_mcxt, sift_pg_bridge_unpin_lockrel,
    sift_pg_col_meta_upgrade_minor, sift_pg_delta_stats_merge, sift_pg_key_members_run, sift_pg_par_bg_env,
    sift_pg_par_maint_ok, sift_pg_scope_key_datum, sift_pg_spool_read_row, sift_pg_spool_rewind,
    sift_pg_spool_write_row, sift_pg_unnamed_register, sift_pg_unnamed_rel_info, sift_pg_unnamed_xact_touch,
};
use crate::shared::CSecInput;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::{CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5};
use sift_abi::{HostRel, SiftStatus};
use sift_f2_scope_store::delta_journal::{SIFT_SCOPE_DJ_HDR_LEN, SIFT_SCOPE_DJ_INLINE_CAP, ScopeDeltaJournalHeader};
use sift_f2_wire::page::SIFT_PAGE_PAYLOAD;
pub(crate) use sift_fsm_note_orphans as sift_pg_unnamed_note_orphans;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::pg::PgSlice;
use sift_pg_base::zero::FromZeros;
use std::ffi::CString;
/* ---- delta_journal pure-Rust hooks ---- */
pub(crate) unsafe fn journal_len(part: &sift_pg_col::host::types::CSiftPart) -> Option<u64> {
    unsafe { sift_pg_part_section(part, SEC_SCOPE_DELTA_JOURNAL).as_ref().map(|sec| sec.len) }
}
pub(crate) unsafe fn read_journal_bytes(
    rel: Option<&HostRel>,
    part: &sift_pg_col::host::types::CSiftPart,
    off: u64,
    dst: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sec = sift_pg_part_section(part, SEC_SCOPE_DELTA_JOURNAL);
        sift_pg_part_read_sec_bytes(rel, part, sec, off, dst.len() as u64, dst.as_mut_ptr())
    }
}
pub(crate) unsafe fn attach_journal(
    rel: Option<&HostRel>,
    hdr: &ScopeDeltaJournalHeader,
    raw: PgSlice<'_, u8>,
    m: &mut SiftScopeMetaC,
    flags: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut ctree_ok = false;
        super::ctree_open_rt::open_part_then(rel, hdr.base_header_blk, hdr.base_part_gen, |part| {
            sift_rs_f2b_ctree_open(rel, &*part, ptr::from_mut(m).cast(), flags, &mut ctree_ok)
        })?;
        if !ctree_ok {
            return Ok(false);
        }
        let dm_raw = crate::f2::scope::store::common::host_palloc(size_of::<SiftScopeMetaC>(), true)?;
        let dm = dm_raw.cast::<SiftScopeMetaC>();
        let dm_ok = sift_rs_f2a_scope_meta_open_range(dm, (&*raw).into(), flags)?;
        if !dm_ok {
            let _ = sift_rs_f2a_scope_meta_close(m);
            sift_host_free(dm_raw);
            return Ok(false);
        }
        let dmr = &mut *dm;
        let m_v3 = (m.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0;
        let dm_v3 = (dmr.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0;
        if m_v3 != dm_v3 {
            let _ = sift_rs_f2a_scope_meta_close(&mut *dm);
            let _ = sift_rs_f2a_scope_meta_close(m);
            sift_host_free(dm_raw);
            return Ok(false);
        }
        if dmr.l0.is_empty() && !m.l0.is_empty() {
            dmr.l0.set(m.l0.get());
            dmr.slices_off = m.slices_off;
            dmr.l0_off64 = m.l0_off64;
            dmr.hdr.nl0_slices = m.hdr.nl0_slices;
        }
        m.delta_overlay = dm;
        m.delta_buf = raw.into_raw().cast();
        m.delta_base_gen = hdr.base_part_gen;
        m.delta_base_blk = hdr.base_header_blk;
        let eff_base = hdr.effective_base_nbytes();
        m.delta_base_nbytes = eff_base.min(u64::from(u32::MAX)) as u32;
        m.delta_journal_bytes = (SIFT_SCOPE_DJ_HDR_LEN as u64) + u64::from(hdr.comp_len);
        m.hdr.nparts = dmr.hdr.nparts;
        m.hdr.max_part_gen = dmr.hdr.max_part_gen;
        m.hdr.total_granules = dmr.hdr.total_granules;
        m.hdr.meta_epoch = dmr.hdr.meta_epoch;
        m.hdr.stamps = dmr.hdr.stamps;
        m.parts = dmr.parts;
        m.partmap.set(dmr.partmap.get());
        if !dmr.part_owner.is_empty() {
            m.part_owner.set(dmr.part_owner.get());
        }
        if !dmr.part_dir.is_empty() {
            m.part_dir.set(dmr.part_dir.get());
            m.root_v3 = dmr.root_v3;
        }
        if !dmr.dict.is_empty() {
            m.dict.set(dmr.dict.get());
            m.hdr.flags = (m.hdr.flags & !SIFT_SMETA_DICT64) | (dmr.hdr.flags & SIFT_SMETA_DICT64);
        }
        m.absorbed.set(dmr.absorbed.get());
        Ok(true)
    }
}
pub(crate) unsafe fn sift_f2b_hook_dj_verify_finish(
    rel: &HostRel,
    pgen: u64,
    hdr: &ScopeDeltaJournalHeader,
    raw: PgSlice<'_, u8>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut dm: SiftScopeMetaC = FromZeros::new_zeroed();
        let ok = sift_rs_f2a_scope_meta_open_range(&mut dm, (&*raw).into(), 0)?;
        if !ok {
            return sift_pg_seg_corrupt(rel.as_ptr(), pgen, c"Invalid scope delta journal object.".as_ptr());
        }
        let close_res = sift_rs_f2a_scope_meta_close(&mut dm);
        drop(raw);
        close_res?;
        let mut base_part = ptr::null_mut();
        sift_pg_part_open(Some(rel), hdr.base_header_blk, hdr.base_part_gen, 0, &mut base_part)?;
        sift_pg_base::guard::call_host(|err| sift_rs_f2b_ctree_verify(rel.as_ptr(), &*base_part, err))
    }
}
pub(crate) unsafe fn journal_base(old: &SiftScopeMetaC) -> Option<(u64, u32, u64)> {
    unsafe {
        let ocr = old.chunk_reader.cast::<CScopeChunkReader>().as_ref()?;
        let part = ocr.part.as_ref()?;
        let raw_b = if !ocr.cow.is_null() {
            (*ocr.cow).len
        } else if !ocr.sec.is_null() {
            (*ocr.sec.cast::<CSiftSecDirEntry>()).len
        } else {
            ocr.hdr.raw_total_len
        };
        Some(if old.delta_base_gen != 0 {
            (old.delta_base_gen, old.delta_base_blk, if raw_b > 0 { raw_b } else { u64::from(old.delta_base_nbytes) })
        } else {
            (part.hdr().part_gen, sift_pg_part_header_blk(ocr.part), raw_b)
        })
    }
}
pub(crate) unsafe fn commit_journal(
    storage: &CScopeStorageFull,
    ord: i32,
    buf: &[u8],
    total_nkeys: u32,
    ref_out: &mut CSiftManifestScopeRef,
    summary: Option<&mut CSiftPartDesc>,
    started: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sec_len = buf.len() as u64;
        let (rel, pub_cost) = (storage.summaries, storage.publication_cost);
        let (pages, ninline) = if sec_len > SIFT_SCOPE_DJ_INLINE_CAP as u64 {
            (sec_len.div_ceil(SIFT_PAGE_PAYLOAD as u64), 0u32)
        } else {
            (0u64, 1u32)
        };
        let cost = sift_pg_part_write_cost(rel.cast(), pages, ninline) + pub_cost;
        if !sift_pg_maint_can_write_since(cost, true, started) {
            *ref_out = sift_pg_base::zero::FromZeros::new_zeroed();
            return Ok(());
        }
        let (mut _is_am, mut _minor, mut _ext, mut f25_ok) = (false, 0u16, false, false);
        sift_pg_col_meta_caps(rel.cast(), &mut _is_am, &mut _minor, &mut _ext, &mut f25_ok);
        sift_pg_base::guard::call_host(|err| {
            sift_pg_col_meta_upgrade_minor(
                sift_pg_base::pg::held(rel.cast::<sift_abi::HostRel>()),
                if f25_ok { SIFT_F2_FMT_2_5 } else { SIFT_F2_FMT_2_4 },
                SIFT_F25_SCOPE_OPT_SPLIT,
                err,
            );
            SiftStatus::Ok
        })?;
        let mut gen_id = 0;
        sift_pg_manifest_new_gen(rel.cast(), 1, &mut gen_id)?;
        let sec = CSecInput {
            tag: SEC_SCOPE_DELTA_JOURNAL,
            flags: SIFT_SEC_FLAG_REQUIRED,
            _pad0: 0,
            data: buf.as_ptr().cast(),
            len: sec_len,
            inline_in_header: false,
            _pad1: [0; 7],
            fill: None,
            fill_arg: ptr::null_mut(),
        };
        sift_rs_f2b_write_sections(
            sift_pg_base::pg::held(rel.cast::<sift_abi::HostRel>()),
            ord,
            &sec,
            1,
            gen_id,
            total_nkeys,
            summary.map_or(ptr::null_mut(), ptr::from_mut),
            ref_out,
        )
    }
}
/* ---- unnamed / chunk_part / route_members / ocr pure-Rust hooks ---- */
pub(crate) unsafe fn sift_f2b_hook_unnamed_invariant(count: i32) -> Result<(), sift_host::SiftError> {
    let msg = format!("scope: summaries of {count} relations unnamed at once");
    let cmsg = CString::new(msg).unwrap_or_default();
    unsafe { sift_pg_invariant_fail(cmsg.as_ptr()) }
}
pub(crate) unsafe fn sift_f2b_hook_preserve_check(obj: Section<'_>, old: &CScopeChunkReader, hot: bool) -> bool {
    let cr = old;
    let start = if hot { cr.hot_start } else { cr.cold_start };
    if start.is_null() {
        return false;
    }
    obj.reader::<SiftScopePoolC>()
        .is_some_and(|pool| unsafe { (*pool).borrow_source } == core::ptr::from_ref(old).cast())
}
pub(crate) unsafe fn sift_f2b_hook_pck2_read_hdr(
    s: Section<'_>,
    h_out: &mut CSiftPairCkptV2Hdr,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_f2a_pck2_read_hdr(s, core::ptr::from_mut(h_out).cast::<SiftPairCkptV2HdrC>(), ok_out) }
}
pub(crate) fn sift_f2b_hook_ocr_key_chunks(
    ocr_ptr: &CScopeChunkReader,
    nchunks_out: &mut u16,
    nkey_chunks_out: &mut u16,
    key_chunks_out: &mut *const u16,
    max_hi_out: &mut *const i64,
    chunks_out: &mut *const CScopeKeyRangeChunk,
) {
    let ocr = ocr_ptr;
    *nchunks_out = ocr.hdr.nchunks;
    *nkey_chunks_out = ocr.nkey_chunks;
    *key_chunks_out = ocr.key_chunks;
    *max_hi_out = ocr.key_chunk_max_hi;
    *chunks_out = ocr.chunks;
}
pub(crate) unsafe fn open_active_ref_lazy(
    index: Option<&HostRel>,
    header_blk: u32,
    meta_gen: u64,
    meta: &mut SiftScopeMetaC,
) -> Result<(), sift_host::SiftError> {
    let sref = CSiftManifestScopeRef { scope_ord: 0, flags: 1, pad: 0, header_blk, meta_gen };
    unsafe { sift_rs_f2b_scope_open_ref(index, &sref, core::ptr::from_mut(meta).cast(), 1) }
}
pub(crate) unsafe fn open_desc_lazy(
    index: Option<&HostRel>,
    header_blk: u32,
    meta_gen: u64,
) -> Result<SiftScopeMetaC, sift_host::SiftError> {
    unsafe {
        let mut meta: SiftScopeMetaC = FromZeros::new_zeroed();
        open_active_ref_lazy(index, header_blk, meta_gen, &mut meta)?;
        Ok(meta)
    }
}
pub(crate) use super::impact_rt::sift_f2b_hook_impact_plan_run;
