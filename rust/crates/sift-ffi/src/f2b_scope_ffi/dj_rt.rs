//! Pure-Rust delta-journal, route-meta-secs, pck2/rmask, chunk-part preserve,
//! and OCR key-chunk helpers (replaces non-leaf C hooks of `f2_scope_pg_dj.c`).

pub(crate) use super::pg_host::{
    sift_pg_bridge_pin_rel, sift_pg_bridge_register_cbs, sift_pg_bridge_register_mcxt,
    sift_pg_bridge_unpin_lockrel, sift_pg_col_meta_upgrade_minor, sift_pg_delta_stats_merge,
    sift_pg_key_members_run, sift_pg_meta_probe_step, sift_pg_par_bg_env, sift_pg_par_maint_ok,
    sift_pg_scope_key_datum, sift_pg_spool_read_row, sift_pg_spool_rewind, sift_pg_spool_write_row,
    sift_pg_unnamed_register, sift_pg_unnamed_rel_info, sift_pg_unnamed_xact_touch,
    sift_pg_xs_explain_info, sift_pg_xs_group, sift_pg_xs_prop_text, sift_pg_xs_prop_u64,
};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::ffi::{CRelFileLocator, CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{
    SiftPairCkptV2HdrC, SiftScopeMetaC, SiftScopePoolC, SiftScopeReadMaskC, SiftScopeSectionC,
    sift_f2a_scpool_read_fn,
};
use crate::f2a_cube_ffi::mask::sift_rs_f2a_scope_rmask_members;
use crate::f2a_cube_ffi::object::{
    sift_rs_f2a_scope_meta_close, sift_rs_f2a_scope_meta_open_range,
};
use crate::f2a_cube_ffi::pair_ckpt::sift_rs_f2a_pck2_read_hdr;
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;

use super::chunk_planes_io::sift_rs_f2b_ctree_verify;
use super::chunk_tree_types::CScopeChunkReader;
use super::impact_members::{CScopeKeyRangeChunk, CSiftF2MemberRow, CSiftScopeMembers};
use super::misc_utils::CParBgPolicyEnv;
use super::pack_open::{sift_rs_f2b_ctree_open, sift_rs_f2b_scope_open_ref};
use super::pg_leaf::{
    PartHdrPrefix, sift_pg_col_meta_caps, sift_pg_invariant_fail, sift_pg_maint_can_write_since,
    sift_pg_manifest_new_gen, sift_pg_part_header_blk, sift_pg_part_open,
    sift_pg_part_read_sec_bytes, sift_pg_part_section, sift_pg_part_write_cost,
    sift_pg_seg_corrupt,
};
use super::route_members::{CSiftPairCkptV2Hdr, CSiftScopeReadMask};
use super::scan_storage_ffi::{CSiftScopeStorage, sift_rs_f2b_write_sections};
use super::{CScopeDeltaJournalHdr, CSiftScopeSection, SIFT_SMETA_DICT64};

const SEC_SCOPE_DELTA_JOURNAL: u16 = 1062;
const SIFT_SEC_FLAG_REQUIRED: u16 = 1;
const SIFT_F25_SCOPE_OPT_SPLIT: u64 = 1u64 << 56;
const SIFT_SMETA_NATIVE_V3: u32 = 1 << 24;

#[repr(C)]
struct CSiftSecInput {
    tag: u16,
    flags: u16,
    pad0: u32,
    data: *const c_void,
    len: u64,
    inline_in_header: bool,
    pad1: [u8; 7],
    fill: *const c_void,
    fill_arg: *mut c_void,
}

#[inline]
pub(crate) unsafe fn sift_pg_mem_would_exceed(mem: *mut c_void, bytes: usize) -> bool {
    unsafe { crate::r3_core_ffi::memtrack::sift_mem_would_exceed(mem.cast(), bytes) }
}

pub(crate) use sift_fsm_note_orphans as sift_pg_unnamed_note_orphans;

#[allow(dead_code)]
unsafe extern "C" {
    pub(crate) fn sift_fsm_note_orphans(loc: *const CRelFileLocator);

}

/* ---- delta_journal pure-Rust hooks ---- */

pub(crate) unsafe fn sift_f2b_hook_dj_sec_info(
    part: *const c_void,
    sec_len_out: *mut u64,
    has_sec_out: *mut bool,
) {
    // SAFETY: queries section directory of `part`.
    let sec = unsafe { sift_pg_part_section(part, SEC_SCOPE_DELTA_JOURNAL) };
    // SAFETY: output pointers are writable.
    unsafe {
        *has_sec_out = !sec.is_null();
        *sec_len_out = if sec.is_null() { 0 } else { (*sec).len };
    }
}

pub(crate) unsafe fn sift_f2b_hook_dj_read_sec(
    rel: *mut c_void,
    part: *const c_void,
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
    rel: *mut c_void,
    hdr_ptr: *const CScopeDeltaJournalHdr,
    raw: *mut u8,
    m_ptr: *mut c_void,
    flags: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ok_out` and `hdr_ptr` are valid.
    unsafe { *ok_out = false };
    let hdr = unsafe { &*hdr_ptr };
    let mut ctree_ok = false;
    let st = unsafe {
        super::ctree_open_rt::open_part_then(
            rel,
            hdr.base_header_blk,
            hdr.base_part_gen,
            m_ptr,
            flags,
            &mut ctree_ok,
            err,
            sift_rs_f2b_ctree_open,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if !ctree_ok {
        unsafe { sift_host_free(raw.cast()) };
        return SiftStatus::Ok;
    }
    let dm_raw = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            size_of::<SiftScopeMetaC>(),
            0,
            true,
            err,
        )
    };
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
    let st = unsafe { sift_rs_f2a_scope_meta_open_range(dm, &dsec, flags, &mut dm_ok, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let m = unsafe { &mut *m_ptr.cast::<SiftScopeMetaC>() };
    if !dm_ok {
        let _ = unsafe { sift_rs_f2a_scope_meta_close(m, err) };
        unsafe {
            sift_host_free(dm_raw);
            sift_host_free(raw.cast());
        }
        return SiftStatus::Ok;
    }
    let dmr = unsafe { &mut *dm };
    let m_v3 = (m.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0;
    let dm_v3 = (dmr.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0;
    if m_v3 != dm_v3 {
        let _ = unsafe { sift_rs_f2a_scope_meta_close(dm, err) };
        let _ = unsafe { sift_rs_f2a_scope_meta_close(m, err) };
        unsafe {
            sift_host_free(dm_raw);
            sift_host_free(raw.cast());
        }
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
    m.delta_journal_bytes = (size_of::<CScopeDeltaJournalHdr>() as u64) + u64::from(hdr.comp_len);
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
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_dj_verify_finish(
    rel: *mut c_void,
    part: *const c_void,
    hdr_ptr: *const CScopeDeltaJournalHdr,
    raw: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let hdr = unsafe { &*hdr_ptr };
    let mut dm: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    let dsec = SiftScopeSectionC {
        p: raw.cast::<c_char>(),
        off: 0,
        len: u64::from(hdr.raw_len),
        read: ptr::null(),
        arg: ptr::null_mut(),
    };
    let mut ok = false;
    let st = unsafe { sift_rs_f2a_scope_meta_open_range(&mut dm, &dsec, 0, &mut ok, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !ok {
        let pgen = unsafe { (*part.cast::<PartHdrPrefix>()).part_gen };
        return unsafe {
            sift_pg_seg_corrupt(
                rel,
                pgen,
                c"Invalid scope delta journal object.".as_ptr(),
                err,
            )
        };
    }
    let st = unsafe { sift_rs_f2a_scope_meta_close(&mut dm, err) };
    unsafe { sift_host_free(raw.cast()) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut base_part: *mut c_void = ptr::null_mut();
    let st = unsafe {
        sift_pg_part_open(
            rel,
            hdr.base_header_blk,
            hdr.base_part_gen,
            0,
            &mut base_part,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { sift_rs_f2b_ctree_verify(rel, base_part, err) }
}

pub(crate) unsafe fn sift_f2b_hook_dj_corrupt(
    rel: *mut c_void,
    part: *const c_void,
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pgen = unsafe { (*part.cast::<PartHdrPrefix>()).part_gen };
    unsafe { sift_pg_seg_corrupt(rel, pgen, msg, err) }
}

pub(crate) unsafe fn sift_f2b_hook_dj_write_base_info(
    old_ptr: *const c_void,
    base_gen: *mut u64,
    base_blk: *mut u32,
    base_nbytes: *mut u32,
    ok_out: *mut bool,
) {
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let ocr_ptr = old.chunk_reader.cast::<CScopeChunkReader>();
    if ocr_ptr.is_null() || unsafe { (*ocr_ptr).part.is_null() } {
        unsafe { *ok_out = false };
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
    storage_ptr: *const c_void,
    ord: i32,
    buf: *const u8,
    sec_len: u64,
    mut gen_id: u64,
    total_nkeys: u32,
    ref_out: *mut c_void,
    summary: *mut c_void,
    started: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let storage = unsafe { &*storage_ptr.cast::<CSiftScopeStorage>() };
    let rel = storage.summaries;
    let pub_cost = storage.rest[1];
    let cost = unsafe { sift_pg_part_write_cost(rel, 0, 1) } + pub_cost;
    if !unsafe { sift_pg_maint_can_write_since(cost, true, started) } {
        unsafe { ptr::write_bytes(ref_out.cast::<CSiftManifestScopeRef>(), 0, 1) };
        return SiftStatus::Ok;
    }
    let (mut _is_am, mut _minor, mut _ext, mut f25_ok) = (false, 0u16, false, false);
    unsafe {
        sift_pg_col_meta_caps(rel, &mut _is_am, &mut _minor, &mut _ext, &mut f25_ok);
        sift_pg_col_meta_upgrade_minor(
            rel,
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
        let st = unsafe { sift_pg_manifest_new_gen(rel, 1, &mut gen_id, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let sec = CSiftSecInput {
        tag: SEC_SCOPE_DELTA_JOURNAL,
        flags: SIFT_SEC_FLAG_REQUIRED,
        pad0: 0,
        data: buf.cast(),
        len: sec_len,
        inline_in_header: false,
        pad1: [0; 7],
        fill: ptr::null(),
        fill_arg: ptr::null_mut(),
    };
    let mut desc: CSiftPartDesc = unsafe { core::mem::zeroed() };
    let st = unsafe {
        sift_rs_f2b_write_sections(
            rel,
            ord,
            (&raw const sec).cast(),
            1,
            gen_id,
            total_nkeys,
            (&raw mut desc).cast(),
            ref_out.cast::<CSiftManifestScopeRef>(),
            err,
        )
    };
    if st == SiftStatus::Ok && !summary.is_null() {
        unsafe { ptr::write(summary.cast::<CSiftPartDesc>(), desc) };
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
    if sr.read != unsafe { sift_f2a_scpool_read_fn() } {
        return false;
    }
    let p = unsafe { &*sr.arg.cast::<SiftScopePoolC>() };
    p.borrow_source == old
}

pub(crate) unsafe fn sift_f2b_hook_pck2_read_hdr(
    s: *const CSiftScopeSection,
    h_out: *mut CSiftPairCkptV2Hdr,
    ok_out: *mut bool,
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
    m_ptr: *const c_void,
    member_keys_out: *mut *const CSiftScopeSection,
    pair_ckpt_v2_out: *mut *const CSiftScopeSection,
) {
    let m = unsafe { &*m_ptr.cast::<SiftScopeMetaC>() };
    unsafe {
        *member_keys_out = (&raw const m.member_keys).cast::<CSiftScopeSection>();
        *pair_ckpt_v2_out = (&raw const m.pair_ckpt_v2).cast::<CSiftScopeSection>();
    }
}

pub(crate) unsafe fn sift_f2b_hook_rmask_member_one(
    m_ptr: *const c_void,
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
    ocr_ptr: *const c_void,
    nchunks_out: *mut u16,
    nkey_chunks_out: *mut u16,
    key_chunks_out: *mut *const u16,
    max_hi_out: *mut *const i64,
    chunks_out: *mut *const CScopeKeyRangeChunk,
) {
    let ocr = unsafe { &*ocr_ptr.cast::<CScopeChunkReader>() };
    unsafe {
        *nchunks_out = ocr.hdr.nchunks;
        *nkey_chunks_out = ocr.nkey_chunks;
        *key_chunks_out = ocr.key_chunks;
        *max_hi_out = ocr.key_chunk_max_hi;
        *chunks_out = ocr.chunks;
    }
}

pub(crate) unsafe fn open_active_ref_lazy(
    index: *mut c_void,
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
    index: *mut c_void,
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
