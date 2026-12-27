//! Pure-Rust `ctree_open` / `scope_open_part` / `scope_pack_flat` orchestration
//! (split from `cow_rt.rs`, replacing `f2_scope_pg_cow.c`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::ffi::CSiftManifestScopeRef;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::c::sift_host_free;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeSectionC};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_open_range;
use crate::host::sift_scope_spans_valid;

use super::SEC_SCOPE_HDR;
use super::ctree_flip::{sift_rs_f2b_ctree_populate_reader, sift_rs_f2b_ctree_validate_hdr};
use super::pack_open::sift_rs_f2b_ctree_open;
use super::pg_leaf::{
    sift_f2b_hook_ctree_packed_read, sift_host_current_mcxt, sift_host_pg_mcxt_delete,
    sift_pg_corrupt, sift_pg_mcxt_switch, sift_pg_part_open, sift_pg_part_section,
    sift_pg_part_set_read_page_if_unset, sift_pg_rel_locator_hash,
};
use crate::scope::store::chunk::cow::CScopeCowSpan;
use crate::scope::store::chunk::cow::sift_rs_f2b_cow_open;
use crate::scope::store::chunk::tree_opt::sift_rs_f2b_ctree_read_em_dir;
use crate::scope::store::chunk::tree_opt::sift_scope_ctree_opt_blob_valid;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::chunk::tree_types::CScopeChunkTreeHdr;
use crate::scope::store::chunk::tree_types::CScopeSubLruSlot;
use crate::scope::store::chunk::tree_types::SIFT_SCOPE_SUB_LRU_SLOTS;
use crate::scope::store::cow::api::sift_ctree_read;
use crate::scope::store::cow::root::sift_rs_f2b_scope_root_read;
use crate::scope::store::delta::journal::sift_rs_f2b_dj_open;

use crate::f2::consts::{SEC_SCOPE_COW_DIR, SEC_SCOPE_ROOT, SIFT_SMETA_OPEN_NO_CACHE_PUT};
use crate::f2::scope::common::{SEC_SCOPE_DELTA_JOURNAL, SIFT_PART_READ_PAGE_SIZE};

use crate::host::maxalign64 as maxalign;

/* ---- pack & chunk_tree_open ---- */

unsafe extern "C" fn ctree_close_cb(_arg: *mut c_void) {}

unsafe extern "C" fn ctree_trim_cb(arg: *mut c_void) {
    let r = unsafe { &mut *arg.cast::<CScopeChunkReader>() };
    if r.lru_clock.wrapping_sub(r.trim_clock) < (SIFT_SCOPE_SUB_LRU_SLOTS as u64) {
        return;
    }
    for slot in &mut r.lru {
        if !slot.bytes.is_null() && slot.used <= r.trim_clock {
            unsafe { sift_host_free(slot.bytes) };
            *slot = CScopeSubLruSlot {
                stream_id: 0,
                sub_idx: 0,
                len: 0,
                pad: 0,
                used: 0,
                bytes: ptr::null_mut(),
            };
        }
    }
    r.trim_clock = r.lru_clock;
}

unsafe extern "C" fn ctree_set_rel_cb(arg: *mut c_void, rel: *mut HostRel) {
    if !arg.is_null() {
        let r = unsafe { &mut *arg.cast::<CScopeChunkReader>() };
        r.rel = rel;
        if !rel.is_null() {
            unsafe { sift_pg_rel_locator_hash(rel, &mut r.locator, &mut r.relhash) };
        }
    }
}

pub(crate) unsafe fn sift_f2b_hook_scope_open_part_run(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    m: *mut c_void,
    flags: u32,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *ok_out = false;
    let cx = match unsafe {
        crate::f2::scope::store::common::mcxt_create_child(c"sift scope summary", false, err)
    } {
        Ok(c) => c,
        Err(st) => return st,
    };
    let old = unsafe { sift_pg_mcxt_switch(cx) };
    let mut ok = false;
    let is_dj = unsafe { !sift_pg_part_section(part, SEC_SCOPE_DELTA_JOURNAL).is_null() };
    let st = if is_dj {
        unsafe { crate::guard::run_ffi(err, || sift_rs_f2b_dj_open(rel, part, m, flags, &mut ok)) }
    } else {
        unsafe { sift_rs_f2b_ctree_open(rel, part, m, flags, &mut ok, err) }
    };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    if st != SiftStatus::Ok {
        let _ = unsafe { sift_host_pg_mcxt_delete(cx, err) };
        return st;
    }
    if ok {
        unsafe { (*m.cast::<SiftScopeMetaC>()).owner = cx };
    } else {
        crate::try_status!(unsafe { sift_host_pg_mcxt_delete(cx, err) });
    }
    *ok_out = ok;
    SiftStatus::Ok
}

pub(crate) unsafe fn open_part_then(
    rel: *mut HostRel,
    blk: u32,
    gen_id: u64,
    err: *mut SiftErrBuf,
    opener: impl FnOnce(*const sift_pg_col::host::types::CSiftPart) -> SiftStatus,
) -> SiftStatus {
    let mut part = ptr::null_mut();
    // SAFETY: opens part at `(blk, gen_id)`.
    crate::try_status!(unsafe { sift_pg_part_open(rel, blk, gen_id, 0, &mut part, err) });
    opener(part)
}

pub(crate) unsafe fn sift_f2b_hook_scope_open_ref_run(
    rel: *mut HostRel,
    sref_ptr: *const CSiftManifestScopeRef,
    m: *mut c_void,
    flags: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sref = unsafe { &*sref_ptr };
    let mut ok = false;
    crate::try_status!(unsafe {
        open_part_then(rel, sref.header_blk, sref.meta_gen, err, |part| {
            sift_f2b_hook_scope_open_part_run(rel, part, m, flags, &mut ok, err)
        })
    });
    if !ok {
        let msg = format!("The summary of scope {} is damaged.", sref.scope_ord);
        let cmsg = CString::new(msg).unwrap_or_default();
        return unsafe { sift_pg_corrupt(rel, cmsg.as_ptr(), err) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_ctree_open_run(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    m_ptr: *mut c_void,
    flags: u32,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *ok_out = false;
        let mut sec = sift_pg_part_section(part, SEC_SCOPE_HDR);
        let mut cow = ptr::null();
        if !sift_pg_part_section(part, SEC_SCOPE_COW_DIR).is_null() {
            crate::try_status!(sift_rs_f2b_cow_open(rel, part, sec.cast(), &mut cow, err));
        }
        let mut root_prefix = 0u32;
        let mut nextents = 0u32;
        let mut extents = ptr::null_mut();
        let root = sift_pg_part_section(part, SEC_SCOPE_ROOT);
        if !root.is_null() {
            sec = root;
            crate::try_status!(sift_rs_f2b_scope_root_read(
                rel,
                part,
                sec.cast(),
                &raw mut extents,
                &mut nextents,
                &mut root_prefix,
                err,
            ));
        }
        let packed_len = if !cow.is_null() {
            (*cow).len
        } else if !sec.is_null() {
            (*sec).len - u64::from(root_prefix)
        } else {
            0
        };
        if packed_len < (size_of::<CScopeChunkTreeHdr>() as u64) {
            return SiftStatus::Ok;
        }
        let want_cache = (flags & SIFT_SMETA_OPEN_NO_CACHE_PUT) != 0;
        let r_aligned = maxalign(size_of::<CScopeChunkReader>() as u64) as usize;
        let alloc_sz = if want_cache {
            r_aligned + 16 * SIFT_PART_READ_PAGE_SIZE
        } else {
            size_of::<CScopeChunkReader>()
        };
        let r_raw = crate::f2::scope::store::common::host_alloc_cur(alloc_sz, true, err);
        if r_raw.is_null() {
            return SiftStatus::ErrOom;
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
            r.cow_read_page = r_raw.byte_add(r_aligned);
            sift_pg_part_set_read_page_if_unset(part.cast_mut(), r.cow_read_page, 15);
        }
        if !cow.is_null() {
            let cn = (*cow).n as usize;
            let cp = crate::f2::scope::store::common::host_alloc_cur(
                cn.max(1) * size_of::<*mut c_void>(),
                true,
                err,
            );
            let ce = crate::f2::scope::store::common::host_alloc_cur(
                cn.max(1) * size_of::<u64>(),
                false,
                err,
            );
            if cp.is_null() || ce.is_null() {
                return SiftStatus::ErrOom;
            }
            r.cow_parts = cp.cast();
            r.cow_ends = ce.cast();
            let mut end = 0u64;
            for i in 0..cn {
                end += (*cow.add(1).cast::<CScopeCowSpan>().add(i)).len;
                *r.cow_ends.add(i) = end;
            }
        }
        let mut first = [0u8; 4096];
        let head_n = packed_len.min(4096);
        crate::try_status!(sift_f2b_hook_ctree_packed_read(
            r_raw,
            0,
            head_n,
            first.as_mut_ptr().cast(),
            err
        ));
        let mut hdr = CScopeChunkTreeHdr::default();
        let mut nspans_i = 0u32;
        if !sift_rs_f2b_ctree_validate_hdr(
            first.as_ptr(),
            packed_len,
            !cow.is_null(),
            nextents,
            &mut hdr,
            &mut nspans_i,
        ) {
            return SiftStatus::Ok;
        }
        let mut halloc: Vec<u8> = Vec::new();
        let hbuf_ptr = if u64::from(hdr.hot_hdr_off) > head_n {
            halloc.resize(hdr.hot_hdr_off as usize, 0);
            halloc[..head_n as usize].copy_from_slice(&first[..head_n as usize]);
            crate::try_status!(sift_f2b_hook_ctree_packed_read(
                r_raw,
                head_n,
                u64::from(hdr.hot_hdr_off) - head_n,
                halloc.as_mut_ptr().add(head_n as usize).cast(),
                err,
            ));
            halloc.as_ptr()
        } else {
            first.as_ptr()
        };
        sift_pg_rel_locator_hash(rel, &mut r.locator, &mut r.relhash);
        r.hdr = hdr;
        let mut pop_ok = false;
        crate::try_status!(sift_rs_f2b_ctree_populate_reader(
            r_raw.cast(),
            hbuf_ptr,
            nspans_i,
            packed_len,
            !cow.is_null(),
            &mut pop_ok,
            err,
        ));
        if !pop_ok {
            return SiftStatus::Ok;
        }
        let spans_ok = sift_scope_spans_valid(r.spans.as_ptr().cast(), r.nspans, r.rawlen)
            && sift_scope_ctree_opt_blob_valid(r, &r.monthmap, r.cold_end, packed_len)
            && sift_scope_ctree_opt_blob_valid(r, &r.dset_stream, r.tail_start, packed_len)
            && sift_scope_ctree_opt_blob_valid(r, &r.lazy_groups, r.tail_start, packed_len)
            && sift_scope_ctree_opt_blob_valid(r, &r.opt_dir, r.tail_start, packed_len);
        if !spans_ok {
            return SiftStatus::Ok;
        }
        if !cow.is_null() && r.em_start < r.route_start {
            let mut em_ok = false;
            crate::try_status!(sift_rs_f2b_ctree_read_em_dir(
                r, packed_len, &mut em_ok, err
            ));
            if !em_ok {
                return SiftStatus::Ok;
            }
        }
        let obj = SiftScopeSectionC {
            p: ptr::null(),
            off: 0,
            len: r.rawlen,
            read: sift_ctree_read as *const c_void,
            arg: r_raw,
        };
        let mut opened = false;
        crate::try_status!(sift_rs_f2a_scope_meta_open_range(
            m_ptr.cast::<SiftScopeMetaC>(),
            &obj,
            flags,
            &mut opened,
            err,
        ));
        if opened {
            let m = &mut *m_ptr.cast::<SiftScopeMetaC>();
            m.chunk_reader = r_raw;
            m.chunk_close = ctree_close_cb as *const c_void;
            m.chunk_rebind = ctree_set_rel_cb as *const c_void;
            m.chunk_trim = ctree_trim_cb as *const c_void;
            *ok_out = true;
        }
        SiftStatus::Ok
    }
}
