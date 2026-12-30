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
use crate::c::sift_host_free;
use crate::f2::cube::abi::{
    SiftPairCkptV2HdrC, SiftScopeMetaC, SiftScopePoolC, SiftScopeReadMaskC, SiftScopeSectionC,
    sift_f2a_scpool_read_fn,
};
use crate::f2::cube::mask::sift_rs_f2a_scope_rmask_members;
use crate::f2::cube::object::{sift_rs_f2a_scope_meta_close, sift_rs_f2a_scope_meta_open_range};
use crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_read_hdr;
use crate::f2::scope::common::{
    SEC_SCOPE_DELTA_JOURNAL, SIFT_F25_SCOPE_OPT_SPLIT, SIFT_SEC_FLAG_REQUIRED, SIFT_SMETA_NATIVE_V3,
};
use crate::scope::store::chunk::planes_io::sift_rs_f2b_ctree_verify;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
pub(crate) use crate::scope::store::pg::{
    sift_pg_bridge_pin_rel, sift_pg_bridge_register_cbs, sift_pg_bridge_register_mcxt,
    sift_pg_bridge_unpin_lockrel, sift_pg_col_meta_upgrade_minor, sift_pg_delta_stats_merge,
    sift_pg_key_members_run, sift_pg_meta_probe_step, sift_pg_par_bg_env, sift_pg_par_maint_ok,
    sift_pg_scope_key_datum, sift_pg_spool_read_row, sift_pg_spool_rewind, sift_pg_spool_write_row,
    sift_pg_unnamed_register, sift_pg_unnamed_rel_info, sift_pg_unnamed_xact_touch,
    sift_pg_xs_explain_info, sift_pg_xs_group, sift_pg_xs_prop_text, sift_pg_xs_prop_u64,
};
use crate::shared::CSecInput;
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::{CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::delta_journal::{SIFT_SCOPE_DJ_INLINE_CAP, dj_effective_base_nbytes};
use sift_f2_wire::page::SIFT_PAGE_PAYLOAD;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::zero::FromZeros;
use std::ffi::CString;
#[inline]
pub(crate) unsafe fn sift_pg_mem_would_exceed(mem: *mut u8, bytes: usize) -> bool {
    unsafe { crate::host::sift_mem_would_exceed(mem.cast(), bytes) }
}
pub(crate) use crate::host::sift_fsm_note_orphans;
pub(crate) use sift_fsm_note_orphans as sift_pg_unnamed_note_orphans;
/* ---- delta_journal pure-Rust hooks ---- */
pub(crate) unsafe fn sift_f2b_hook_dj_sec_info(
    part: *const sift_pg_col::host::types::CSiftPart,
    sec_len_out: &mut u64,
    has_sec_out: &mut bool,
) {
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
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sec = sift_pg_part_section(part, SEC_SCOPE_DELTA_JOURNAL);
        sift_pg_part_read_sec_bytes(rel, part, sec, off, len, dst)
    }
}
pub(crate) unsafe fn sift_f2b_hook_dj_open_attach(
    rel: *mut HostRel,
    hdr_ptr: *const CScopeDeltaJournalHdr,
    raw: *mut u8,
    m_ptr: *mut SiftScopeMetaC,
    flags: u32,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *ok_out = false;
        let hdr = &*hdr_ptr;
        let mut ctree_ok = false;
        crate::try_status!(super::ctree_open_rt::open_part_then(
            rel,
            hdr.base_header_blk,
            hdr.base_part_gen,
            err,
            |part| crate::status_of(
                &mut *err,
                sift_rs_f2b_ctree_open(rel, part, m_ptr.cast(), flags, &mut ctree_ok)
            ),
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
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_scope_meta_open_range(dm, &dsec, flags, &mut dm_ok)
        ));
        let m = &mut *m_ptr.cast::<SiftScopeMetaC>();
        if !dm_ok {
            let _ = sift_rs_f2a_scope_meta_close(m);
            sift_host_free(dm_raw);
            sift_host_free(raw);
            return SiftStatus::Ok;
        }
        let dmr = &mut *dm;
        let m_v3 = (m.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0;
        let dm_v3 = (dmr.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0;
        if m_v3 != dm_v3 {
            let _ = sift_rs_f2a_scope_meta_close(dm);
            let _ = sift_rs_f2a_scope_meta_close(m);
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
        let eff_base = dj_effective_base_nbytes(hdr.base_nbytes, hdr.reserved[0], hdr.flags);
        m.delta_base_nbytes = eff_base.min(u64::from(u32::MAX)) as u32;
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
    })
}
pub(crate) unsafe fn sift_f2b_hook_dj_verify_finish(
    rel: *mut HostRel,
    part: *const PartHdrPrefix,
    hdr_ptr: *const CScopeDeltaJournalHdr,
    raw: *mut u8,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let hdr = &*hdr_ptr;
        let mut dm: SiftScopeMetaC = FromZeros::new_zeroed();
        let dsec = SiftScopeSectionC {
            p: raw.cast::<c_char>(),
            off: 0,
            len: u64::from(hdr.raw_len),
            read: ptr::null(),
            arg: ptr::null_mut(),
        };
        let mut ok = false;
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_scope_meta_open_range(&mut dm, &dsec, 0, &mut ok)
        ));
        if !ok {
            let pgen = (*part).part_gen;
            return crate::status_of(
                err,
                sift_pg_seg_corrupt(rel, pgen, c"Invalid scope delta journal object.".as_ptr()),
            );
        }
        let st = crate::status_of(err, sift_rs_f2a_scope_meta_close(&mut dm));
        sift_host_free(raw);
        sift_pg_base::try_status!(st);
        let mut base_part = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_part_open(
                rel,
                hdr.base_header_blk,
                hdr.base_part_gen,
                0,
                &mut base_part
            )
        ));
        sift_rs_f2b_ctree_verify(rel, base_part, err)
    })
}
pub(crate) unsafe fn sift_f2b_hook_dj_corrupt(
    rel: *mut HostRel,
    part: *const PartHdrPrefix,
    msg: *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pgen = (*part).part_gen;
        sift_pg_seg_corrupt(rel, pgen, msg)
    }
}
pub(crate) unsafe fn sift_f2b_hook_dj_write_base_info(
    old_ptr: *const SiftScopeMetaC,
    base_gen: &mut u64,
    base_blk: &mut u32,
    base_nbytes64: &mut u64,
    ok_out: &mut bool,
) {
    unsafe {
        let old = &*old_ptr;
        let ocr_ptr = old.chunk_reader.cast::<CScopeChunkReader>();
        if ocr_ptr.is_null() || { (*ocr_ptr).part.is_null() } {
            *ok_out = false;
            return;
        }
        let ocr = &*ocr_ptr;
        let raw_b = if !ocr.cow.is_null() {
            (*ocr.cow).len
        } else if !ocr.sec.is_null() {
            (*ocr.sec.cast::<CSiftSecDirEntry>()).len
        } else {
            ocr.hdr.raw_total_len
        };
        if old.delta_base_gen != 0 {
            *base_gen = old.delta_base_gen;
            *base_blk = old.delta_base_blk;
            *base_nbytes64 = if raw_b > 0 {
                raw_b
            } else {
                u64::from(old.delta_base_nbytes)
            };
        } else {
            *base_gen = (*ocr.part.cast::<PartHdrPrefix>()).part_gen;
            *base_blk = sift_pg_part_header_blk(ocr.part);
            *base_nbytes64 = raw_b;
        }
        *ok_out = true;
    }
}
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
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let storage = &*storage_ptr;
        let (rel, pub_cost) = (storage.summaries, storage.publication_cost);
        let (pages, ninline) = if sec_len > SIFT_SCOPE_DJ_INLINE_CAP as u64 {
            (sec_len.div_ceil(SIFT_PAGE_PAYLOAD as u64), 0u32)
        } else {
            (0u64, 1u32)
        };
        let cost = sift_pg_part_write_cost(rel.cast(), pages, ninline) + pub_cost;
        if !sift_pg_maint_can_write_since(cost, true, started) {
            *ref_out = sift_pg_base::zero::FromZeros::new_zeroed();
            return SiftStatus::Ok;
        }
        let (mut _is_am, mut _minor, mut _ext, mut f25_ok) = (false, 0u16, false, false);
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
        if gen_id == 0 {
            crate::try_status!(crate::status_of(
                err,
                sift_pg_manifest_new_gen(rel.cast(), 1, &mut gen_id)
            ));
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
        let mut desc: CSiftPartDesc = FromZeros::new_zeroed();
        let st = crate::status_of(
            err,
            sift_rs_f2b_write_sections(
                rel.cast(),
                ord,
                &raw const sec,
                1,
                gen_id,
                total_nkeys,
                &raw mut desc,
                ref_out,
            ),
        );
        if st == SiftStatus::Ok && !summary.is_null() {
            ptr::write(summary, desc);
        }
        st
    })
}
/* ---- unnamed / chunk_part / route_members / ocr pure-Rust hooks ---- */
pub(crate) unsafe fn sift_f2b_hook_unnamed_invariant(
    count: i32,
) -> Result<(), sift_host::SiftError> {
    let msg = format!("scope: summaries of {count} relations unnamed at once");
    let cmsg = CString::new(msg).unwrap_or_default();
    unsafe { sift_pg_invariant_fail(cmsg.as_ptr()) }
}
pub(crate) unsafe fn sift_f2b_hook_preserve_check(
    obj: *const CSiftScopeSection,
    old: *const CScopeChunkReader,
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
    p.borrow_source == old.cast()
}
pub(crate) unsafe fn sift_f2b_hook_pck2_read_hdr(
    s: *const CSiftScopeSection,
    h_out: *mut CSiftPairCkptV2Hdr,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_pck2_read_hdr(
            s.cast::<SiftScopeSectionC>(),
            h_out.cast::<SiftPairCkptV2HdrC>(),
            ok_out,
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_scope_rmask_members(
            m_ptr,
            &key,
            1,
            ptr::null(),
            0,
            ptr::null(),
            mask_out.cast::<SiftScopeReadMaskC>(),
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
) -> Result<(), sift_host::SiftError> {
    let sref = CSiftManifestScopeRef {
        scope_ord: 0,
        flags: 1,
        pad: 0,
        header_blk,
        meta_gen,
    };
    unsafe { sift_rs_f2b_scope_open_ref(index, &sref, meta.cast(), 1) }
}
pub(crate) unsafe fn open_desc_lazy(
    index: *mut HostRel,
    header_blk: u32,
    meta_gen: u64,
    err: &mut SiftErrBuf,
) -> Result<SiftScopeMetaC, SiftStatus> {
    unsafe {
        let mut meta: SiftScopeMetaC = FromZeros::new_zeroed();
        let st = crate::status_of(
            err,
            open_active_ref_lazy(index, header_blk, meta_gen, &mut meta),
        );
        if st == SiftStatus::Ok {
            Ok(meta)
        } else {
            Err(st)
        }
    }
}
pub(crate) use super::impact_rt::sift_f2b_hook_impact_plan_run;
