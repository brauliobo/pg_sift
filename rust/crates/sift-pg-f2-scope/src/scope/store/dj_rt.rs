//! Pure-Rust delta-journal, route-meta-secs, pck2/rmask, chunk-part preserve,
//! and OCR key-chunk helpers (replaces non-leaf C hooks of `f2_scope_pg_dj.c`).

pub(crate) use crate::scope::store::pg::sift_pg_bridge_pin_rel;
pub(crate) use crate::scope::store::pg::sift_pg_bridge_register_cbs;
pub(crate) use crate::scope::store::pg::sift_pg_bridge_register_mcxt;
pub(crate) use crate::scope::store::pg::sift_pg_bridge_unpin_lockrel;
pub(crate) use crate::scope::store::pg::sift_pg_col_meta_upgrade_minor;
pub(crate) use crate::scope::store::pg::sift_pg_delta_stats_merge;
pub(crate) use crate::scope::store::pg::sift_pg_key_members_run;
pub(crate) use crate::scope::store::pg::sift_pg_meta_probe_step;
pub(crate) use crate::scope::store::pg::sift_pg_par_bg_env;
pub(crate) use crate::scope::store::pg::sift_pg_par_maint_ok;
pub(crate) use crate::scope::store::pg::sift_pg_scope_key_datum;
pub(crate) use crate::scope::store::pg::sift_pg_spool_read_row;
pub(crate) use crate::scope::store::pg::sift_pg_spool_rewind;
pub(crate) use crate::scope::store::pg::sift_pg_spool_write_row;
pub(crate) use crate::scope::store::pg::sift_pg_unnamed_register;
pub(crate) use crate::scope::store::pg::sift_pg_unnamed_rel_info;
pub(crate) use crate::scope::store::pg::sift_pg_unnamed_xact_touch;
pub(crate) use crate::scope::store::pg::sift_pg_xs_explain_info;
pub(crate) use crate::scope::store::pg::sift_pg_xs_group;
pub(crate) use crate::scope::store::pg::sift_pg_xs_prop_text;
pub(crate) use crate::scope::store::pg::sift_pg_xs_prop_u64;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::ffi::{CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::c::sift_host_free;
use crate::f2::cube::abi::{
    SiftPairCkptV2HdrC, SiftScopeMetaC, SiftScopePoolC, SiftScopeReadMaskC, SiftScopeSectionC,
    sift_f2a_scpool_read_fn,
};
use crate::f2::cube::mask::sift_rs_f2a_scope_rmask_members;
use crate::f2::cube::object::{sift_rs_f2a_scope_meta_close, sift_rs_f2a_scope_meta_open_range};
use crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_read_hdr;
use sift_pg_base::abi::sift_types::CSiftPartDesc;

use super::impact_members::CScopeKeyRangeChunk;
use super::pack_open::{sift_rs_f2b_ctree_open, sift_rs_f2b_scope_open_ref};
use super::pg_leaf::{
    PartHdrPrefix, sift_pg_col_meta_caps, sift_pg_invariant_fail, sift_pg_maint_can_write_since,
    sift_pg_manifest_new_gen, sift_pg_part_header_blk, sift_pg_part_open,
    sift_pg_part_read_sec_bytes, sift_pg_part_section, sift_pg_part_write_cost,
    sift_pg_seg_corrupt,
};
use super::route_members::{CSiftPairCkptV2Hdr, CSiftScopeReadMask};
use super::scan_storage::{CSiftScopeStorage, sift_rs_f2b_write_sections};
use super::{CScopeDeltaJournalHdr, CSiftScopeSection, SIFT_SMETA_DICT64};
use crate::scope::store::chunk::planes_io::sift_rs_f2b_ctree_verify;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;

use crate::f2::scope::common::{
    SEC_SCOPE_DELTA_JOURNAL, SIFT_F25_SCOPE_OPT_SPLIT, SIFT_SEC_FLAG_REQUIRED, SIFT_SMETA_NATIVE_V3,
};

use crate::shared::CSecInput;

#[inline]
pub(crate) unsafe fn sift_pg_mem_would_exceed(mem: *mut c_void, bytes: usize) -> bool {
    unsafe { crate::host::sift_mem_would_exceed(mem.cast(), bytes) }
}

pub(crate) use sift_fsm_note_orphans as sift_pg_unnamed_note_orphans;

pub(crate) use crate::host::sift_fsm_note_orphans;

/* ---- delta_journal pure-Rust hooks ---- */

pub(crate) unsafe fn sift_f2b_hook_dj_sec_info(
    part: *const sift_pg_col::host::types::CSiftPart,
    sec_len_out: &mut u64,
    has_sec_out: &mut bool,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sec = sift_pg_part_section(part, SEC_SCOPE_DELTA_JOURNAL);

        *has_sec_out = !sec.is_null();
        *sec_len_out = if sec.is_null() { 0 } else { (*sec).len };
    }
}

pub(crate) unsafe fn sift_f2b_hook_dj_read_sec(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads bytes from `SEC_SCOPE_DELTA_JOURNAL`.
    unsafe {
        let sec = sift_pg_part_section(part, SEC_SCOPE_DELTA_JOURNAL);
        sift_pg_part_read_sec_bytes(rel, part, sec, off, len, dst, err)
    }
}

pub(crate) unsafe fn sift_f2b_hook_dj_open_attach(
    rel: *mut HostRel,
    hdr_ptr: *const CScopeDeltaJournalHdr,
    raw: *mut u8,
    m_ptr: *mut c_void,
    flags: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *ok_out = false;
        let hdr = &*hdr_ptr;
        let mut ctree_ok = false;
        crate::try_status!(super::ctree_open_rt::open_part_then(
            rel,
            hdr.base_header_blk,
            hdr.base_part_gen,
            err,
            |part| sift_rs_f2b_ctree_open(rel, part, m_ptr, flags, &mut ctree_ok, err),
        ));
        if !ctree_ok {
            sift_host_free(raw);
            return SiftStatus::Ok;
        }
        let dm_raw =
            crate::f2::scope::store::common::host_alloc_cur(size_of::<SiftScopeMetaC>(), true, err);
        if dm_raw.is_null() {
            return SiftStatus::ErrOom;
        }
        let dm = dm_raw.cast::<SiftScopeMetaC>();
        let dsec = SiftScopeSectionC {
            p: raw.cast::<c_char>(),
            off: 0,
            len: u64::from(hdr.raw_len),
            read: ptr::null(),
            arg: ptr::null_mut(),
        };
        let mut dm_ok = false;
        crate::try_status!(sift_rs_f2a_scope_meta_open_range(
            dm, &dsec, flags, &mut dm_ok, err
        ));
        let m = &mut *m_ptr.cast::<SiftScopeMetaC>();
        if !dm_ok {
            let _ = sift_rs_f2a_scope_meta_close(m, err);

            sift_host_free(dm_raw);
            sift_host_free(raw);

            return SiftStatus::Ok;
        }
        let dmr = &mut *dm;
        let m_v3 = (m.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0;
        let dm_v3 = (dmr.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0;
        if m_v3 != dm_v3 {
            let _ = sift_rs_f2a_scope_meta_close(dm, err);
            let _ = sift_rs_f2a_scope_meta_close(m, err);

            sift_host_free(dm_raw);
            sift_host_free(raw);

            return SiftStatus::Ok;
        }
        if dmr.l0.len == 0 && m.l0.len > 0 {
            dmr.l0 = m.l0;
            dmr.slices_off = m.slices_off;
            dmr.l0_off64 = m.l0_off64;
            dmr.hdr.nl0_slices = m.hdr.nl0_slices;
        }
        m.delta_overlay = dm;
        m.delta_buf = raw.cast::<c_char>();
        m.delta_base_gen = hdr.base_part_gen;
        m.delta_base_blk = hdr.base_header_blk;
        m.delta_base_nbytes = hdr.base_nbytes;
        m.delta_journal_bytes =
            (size_of::<CScopeDeltaJournalHdr>() as u64) + u64::from(hdr.comp_len);
        m.hdr.nparts = dmr.hdr.nparts;
        m.hdr.max_part_gen = dmr.hdr.max_part_gen;
        m.hdr.total_granules = dmr.hdr.total_granules;
        m.hdr.meta_epoch = dmr.hdr.meta_epoch;
        m.hdr.stamps = dmr.hdr.stamps;
        m.parts = dmr.parts;
        m.partmap = dmr.partmap;
        if dmr.part_owner.len > 0 {
            m.part_owner = dmr.part_owner;
        }
        if dmr.part_dir.len > 0 {
            m.part_dir = dmr.part_dir;
            m.root_v3 = dmr.root_v3;
        }
        if dmr.dict.len > 0 {
            m.dict = dmr.dict;
            m.hdr.flags = (m.hdr.flags & !SIFT_SMETA_DICT64) | (dmr.hdr.flags & SIFT_SMETA_DICT64);
        }
        m.absorbed = dmr.absorbed;
        *ok_out = true;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_f2b_hook_dj_verify_finish(
    rel: *mut HostRel,
    part: *const PartHdrPrefix,
    hdr_ptr: *const CScopeDeltaJournalHdr,
    raw: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let hdr = &*hdr_ptr;
        let mut dm: SiftScopeMetaC = core::mem::zeroed();
        let dsec = SiftScopeSectionC {
            p: raw.cast::<c_char>(),
            off: 0,
            len: u64::from(hdr.raw_len),
            read: ptr::null(),
            arg: ptr::null_mut(),
        };
        let mut ok = false;
        crate::try_status!(sift_rs_f2a_scope_meta_open_range(
            &mut dm, &dsec, 0, &mut ok, err
        ));
        if !ok {
            let pgen = (*part).part_gen;
            return sift_pg_seg_corrupt(
                rel,
                pgen,
                c"Invalid scope delta journal object.".as_ptr(),
                err,
            );
        }
        let st = sift_rs_f2a_scope_meta_close(&mut dm, err);
        sift_host_free(raw);
        sift_pg_base::try_status!(st);
        let mut base_part = ptr::null_mut();
        crate::try_status!(sift_pg_part_open(
            rel,
            hdr.base_header_blk,
            hdr.base_part_gen,
            0,
            &mut base_part,
            err,
        ));
        sift_rs_f2b_ctree_verify(rel, base_part, err)
    }
}

pub(crate) unsafe fn sift_f2b_hook_dj_corrupt(
    rel: *mut HostRel,
    part: *const PartHdrPrefix,
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pgen = unsafe { (*part).part_gen };
    unsafe { sift_pg_seg_corrupt(rel, pgen, msg, err) }
}

pub(crate) unsafe fn sift_f2b_hook_dj_write_base_info(
    old_ptr: *const SiftScopeMetaC,
    base_gen: &mut u64,
    base_blk: &mut u32,
    base_nbytes: &mut u32,
    ok_out: &mut bool,
) {
    let old = unsafe { &*old_ptr };
    let ocr_ptr = old.chunk_reader.cast::<CScopeChunkReader>();
    if ocr_ptr.is_null() || unsafe { (*ocr_ptr).part.is_null() } {
        *ok_out = false;
        return;
    }
    let ocr = unsafe { &*ocr_ptr };
    unsafe {
        if old.delta_base_gen != 0 {
            *base_gen = old.delta_base_gen;
            *base_blk = old.delta_base_blk;
            *base_nbytes = old.delta_base_nbytes;
        } else {
            *base_gen = (*ocr.part.cast::<PartHdrPrefix>()).part_gen;
            *base_blk = sift_pg_part_header_blk(ocr.part);
            let raw_b = if !ocr.cow.is_null() {
                (*ocr.cow).len
            } else if !ocr.sec.is_null() {
                (*ocr.sec.cast::<CSiftSecDirEntry>()).len
            } else {
                ocr.hdr.raw_total_len
            };
            *base_nbytes = raw_b.min(u64::from(u32::MAX)) as u32;
        }
        *ok_out = true;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_dj_write_commit(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    buf: *const u8,
    sec_len: u64,
    mut gen_id: u64,
    total_nkeys: u32,
    ref_out: *mut CSiftManifestScopeRef,
    summary: *mut CSiftPartDesc,
    started: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let storage = unsafe { &*storage_ptr };
    let rel = storage.summaries;
    let pub_cost = storage.publication_cost;
    let cost = unsafe { sift_pg_part_write_cost(rel.cast(), 0, 1) } + pub_cost;
    if !sift_pg_maint_can_write_since(cost, true, started) {
        unsafe { ptr::write_bytes(ref_out, 0, 1) };
        return SiftStatus::Ok;
    }
    let (mut _is_am, mut _minor, mut _ext, mut f25_ok) = (false, 0u16, false, false);
    unsafe {
        sift_pg_col_meta_caps(rel.cast(), &mut _is_am, &mut _minor, &mut _ext, &mut f25_ok);
        sift_pg_col_meta_upgrade_minor(
            rel.cast(),
            if f25_ok {
                SIFT_F2_FMT_2_5
            } else {
                SIFT_F2_FMT_2_4
            },
            SIFT_F25_SCOPE_OPT_SPLIT,
            err,
        );
    }
    if gen_id == 0 {
        crate::try_status!(unsafe { sift_pg_manifest_new_gen(rel.cast(), 1, &mut gen_id, err) });
    }
    let sec = CSecInput {
        tag: SEC_SCOPE_DELTA_JOURNAL,
        flags: SIFT_SEC_FLAG_REQUIRED,
        _pad0: 0,
        data: buf.cast(),
        len: sec_len,
        inline_in_header: false,
        _pad1: [0; 7],
        fill: None,
        fill_arg: ptr::null_mut(),
    };
    let mut desc: CSiftPartDesc = unsafe { core::mem::zeroed() };
    let st = unsafe {
        sift_rs_f2b_write_sections(
            rel.cast(),
            ord,
            &raw const sec,
            1,
            gen_id,
            total_nkeys,
            &raw mut desc,
            ref_out,
            err,
        )
    };
    if st == SiftStatus::Ok && !summary.is_null() {
        unsafe { ptr::write(summary, desc) };
    }
    st
}

/* ---- unnamed / chunk_part / route_members / ocr pure-Rust hooks ---- */

pub(crate) unsafe fn sift_f2b_hook_unnamed_invariant(
    count: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let msg = format!("scope: summaries of {count} relations unnamed at once");
    let cmsg = CString::new(msg).unwrap_or_default();
    unsafe { sift_pg_invariant_fail(cmsg.as_ptr(), err) }
}

pub(crate) unsafe fn sift_f2b_hook_preserve_check(
    obj: *const CSiftScopeSection,
    old: *const c_void,
    hot: bool,
) -> bool {
    let cr = unsafe { &*old.cast::<CScopeChunkReader>() };
    let start = if hot { cr.hot_start } else { cr.cold_start };
    if start.is_null() {
        return false;
    }
    let sr = unsafe { &*obj.cast::<SiftScopeSectionC>() };
    if sr.read != sift_f2a_scpool_read_fn() {
        return false;
    }
    let p = unsafe { &*sr.arg.cast::<SiftScopePoolC>() };
    p.borrow_source == old
}

pub(crate) unsafe fn sift_f2b_hook_pck2_read_hdr(
    s: *const CSiftScopeSection,
    h_out: *mut CSiftPairCkptV2Hdr,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_rs_f2a_pck2_read_hdr(
            s.cast::<SiftScopeSectionC>(),
            h_out.cast::<SiftPairCkptV2HdrC>(),
            ok_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_f2b_hook_meta_route_secs(
    m_ptr: *const SiftScopeMetaC,
    member_keys_out: &mut *const CSiftScopeSection,
    pair_ckpt_v2_out: &mut *const CSiftScopeSection,
) {
    let m = unsafe { &*m_ptr };
    *member_keys_out = (&raw const m.member_keys).cast::<CSiftScopeSection>();
    *pair_ckpt_v2_out = (&raw const m.pair_ckpt_v2).cast::<CSiftScopeSection>();
}

pub(crate) unsafe fn sift_f2b_hook_rmask_member_one(
    m_ptr: *const crate::cube::abi::SiftScopeMetaC,
    key: i64,
    mask_out: *mut CSiftScopeReadMask,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_rs_f2a_scope_rmask_members(
            m_ptr,
            &key,
            1,
            ptr::null(),
            0,
            ptr::null(),
            mask_out.cast::<SiftScopeReadMaskC>(),
            err,
        )
    }
}

pub(crate) unsafe fn sift_f2b_hook_ocr_key_chunks(
    ocr_ptr: *const CScopeChunkReader,
    nchunks_out: &mut u16,
    nkey_chunks_out: &mut u16,
    key_chunks_out: &mut *const u16,
    max_hi_out: &mut *const i64,
    chunks_out: &mut *const CScopeKeyRangeChunk,
) {
    let ocr = unsafe { &*ocr_ptr };
    *nchunks_out = ocr.hdr.nchunks;
    *nkey_chunks_out = ocr.nkey_chunks;
    *key_chunks_out = ocr.key_chunks;
    *max_hi_out = ocr.key_chunk_max_hi;
    *chunks_out = ocr.chunks;
}

pub(crate) unsafe fn open_active_ref_lazy(
    index: *mut HostRel,
    header_blk: u32,
    meta_gen: u64,
    meta: *mut SiftScopeMetaC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sref = CSiftManifestScopeRef {
        scope_ord: 0,
        flags: 1,
        pad: 0,
        header_blk,
        meta_gen,
    };
    // SAFETY: opens active summary ref into `meta` with `SIFT_SMETA_OPEN_LAZY_TOPK`.
    unsafe { sift_rs_f2b_scope_open_ref(index, &sref, meta.cast(), 1, err) }
}

pub(crate) unsafe fn open_desc_lazy(
    index: *mut HostRel,
    header_blk: u32,
    meta_gen: u64,
    err: *mut SiftErrBuf,
) -> Result<SiftScopeMetaC, SiftStatus> {
    let mut meta: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    let st = unsafe { open_active_ref_lazy(index, header_blk, meta_gen, &mut meta, err) };
    if st == SiftStatus::Ok {
        Ok(meta)
    } else {
        Err(st)
    }
}

pub(crate) use super::impact_rt::sift_f2b_hook_impact_plan_run;
