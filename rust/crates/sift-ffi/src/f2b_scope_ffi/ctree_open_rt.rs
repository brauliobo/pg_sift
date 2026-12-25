//! Pure-Rust `ctree_open` / `scope_open_part` / `scope_pack_flat` orchestration
//! (split from `cow_rt.rs`, replacing `f2_scope_pg_cow.c`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::ffi::CSiftManifestScopeRef;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_stringinfo_append};
use crate::f2_derived_compact_ffi::scope::sift_scope_spans_valid;
use crate::f2a_cube_ffi::abi::{
    SiftScopeMetaC, SiftScopeSectionC, SiftScopeWriteC, StringInfoDataC,
};
use crate::f2a_cube_ffi::object::sift_rs_f2a_scope_meta_open_range;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::chunk_cow::{CScopeCowDir, CScopeCowSpan, sift_rs_f2b_cow_open};
use super::chunk_pack_main::sift_rs_f2b_ctree_pack_impl;
use super::chunk_tree_opt::{sift_rs_f2b_ctree_read_em_dir, sift_scope_ctree_opt_blob_valid};
use super::chunk_tree_types::{
    CScopeChunkExtent, CScopeChunkReader, CScopeChunkTreeHdr, CScopeSubLruSlot,
    SIFT_SCOPE_SUB_LRU_SLOTS,
};
use super::cow_root_ffi::sift_rs_f2b_scope_root_read;
use super::ctree_flip_ffi::{sift_rs_f2b_ctree_populate_reader, sift_rs_f2b_ctree_validate_hdr};
use super::delta_journal::sift_rs_f2b_dj_open;
use super::pack_open::{sift_rs_f2b_ctree_open, sift_rs_f2b_scope_open_part};
use super::pg_leaf::{
    sift_f2b_hook_ctree_packed_read, sift_host_current_mcxt, sift_host_pg_mcxt_delete,
    sift_pg_corrupt, sift_pg_mcxt_create, sift_pg_mcxt_switch, sift_pg_part_open,
    sift_pg_part_section, sift_pg_part_set_read_page_if_unset, sift_pg_rel_locator_hash,
    sift_pg_stringinfo_init,
};
use super::scope_cow_api::sift_ctree_read;
use super::{CSiftScopeSection, SEC_SCOPE_HDR};

const SEC_SCOPE_COW_DIR: u16 = 1045;
const SEC_SCOPE_DELTA_JOURNAL: u16 = 1062;
const SEC_SCOPE_ROOT: u16 = 1043;
const SIFT_SMETA_OPEN_NO_CACHE_PUT: u32 = 1 << 1;
const SIFT_PART_READ_PAGE_SIZE: usize = 8208;

#[inline]
const fn maxalign(n: u64) -> u64 {
    (n + 7) & !7
}

/* ---- pack & chunk_tree_open ---- */

unsafe extern "C" fn flat_append_cb(arg: *mut c_void, bytes: *const c_void, n: u64) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_host_stringinfo_append(arg, bytes.cast::<u8>(), n as usize, eb)
        });
    }
}

unsafe extern "C" fn flat_write_at_cb(arg: *mut c_void, off: u64, bytes: *const c_void, n: u64) {
    // SAFETY: `arg` is `StringInfoDataC` with sufficient capacity.
    unsafe {
        let si = &*arg.cast::<StringInfoDataC>();
        ptr::copy_nonoverlapping(
            bytes.cast::<u8>(),
            si.data.cast::<u8>().add(off as usize),
            n as usize,
        );
    }
}

unsafe extern "C" fn ctree_close_cb(_arg: *mut c_void) {}

unsafe extern "C" fn ctree_trim_cb(arg: *mut c_void) {
    let r = unsafe { &mut *arg.cast::<CScopeChunkReader>() };
    if r.lru_clock.wrapping_sub(r.trim_clock) < (SIFT_SCOPE_SUB_LRU_SLOTS as u64) {
        return;
    }
    for slot in &mut r.lru {
        if !slot.bytes.is_null() && slot.used <= r.trim_clock {
            unsafe { sift_host_free(slot.bytes.cast()) };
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

unsafe extern "C" fn ctree_set_rel_cb(arg: *mut c_void, rel: *mut c_void) {
    if !arg.is_null() {
        let r = unsafe { &mut *arg.cast::<CScopeChunkReader>() };
        r.rel = rel;
        if !rel.is_null() {
            unsafe { sift_pg_rel_locator_hash(rel, &mut r.locator, &mut r.relhash) };
        }
    }
}

pub(crate) unsafe fn sift_f2b_hook_scope_pack_flat(
    obj_ptr: *const c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let obj = unsafe { &*obj_ptr.cast::<StringInfoDataC>() };
    let raw = CSiftScopeSection {
        p: obj.data.cast::<u8>(),
        off: 0,
        len: obj.len as u64,
        read: None,
        arg: ptr::null_mut(),
    };
    let mut wr = SiftScopeWriteC {
        append: flat_append_cb as *const c_void,
        arg: out,
        len: 0,
        read: ptr::null(),
        write_at: flat_write_at_cb as *const c_void,
        mark: ptr::null(),
        mark_reused: ptr::null(),
        reference_reused: false,
        pad0: [0; 7],
        borrow: ptr::null(),
        borrow_source: ptr::null(),
        stop: ptr::null(),
    };
    let st = unsafe { sift_pg_stringinfo_init(out, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut ok = false;
    unsafe {
        sift_rs_f2b_ctree_pack_impl(
            &raw,
            (&raw mut wr).cast(),
            ptr::null_mut(),
            ptr::null(),
            sift_f2_scope_store::chunk_wire::SIFT_SCOPE_CHUNK_MAX_RAW,
            false,
            &mut ok,
            err,
        )
    }
}

pub(crate) unsafe fn sift_f2b_hook_scope_open_part_run(
    rel: *mut c_void,
    part: *const c_void,
    m: *mut c_void,
    flags: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = false };
    let cur = unsafe { sift_host_current_mcxt() };
    let mut cx: *mut c_void = ptr::null_mut();
    let st = unsafe {
        sift_pg_mcxt_create(
            cur.cast(),
            c"sift scope summary".as_ptr(),
            false,
            &mut cx,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let old = unsafe { sift_pg_mcxt_switch(cx) };
    let mut ok = false;
    let is_dj = unsafe { !sift_pg_part_section(part, SEC_SCOPE_DELTA_JOURNAL).is_null() };
    let st = if is_dj {
        unsafe { sift_rs_f2b_dj_open(rel, part, m, flags, &mut ok, err) }
    } else {
        unsafe { sift_rs_f2b_ctree_open(rel, part, m, flags, &mut ok, err) }
    };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    if st != SiftStatus::Ok {
        let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast::<HostMemCtx>(), err) };
        return st;
    }
    if ok {
        unsafe { (*m.cast::<SiftScopeMetaC>()).owner = cx.cast::<HostMemCtx>() };
    } else {
        let st_del = unsafe { sift_host_pg_mcxt_delete(cx.cast::<HostMemCtx>(), err) };
        if st_del != SiftStatus::Ok {
            return st_del;
        }
    }
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

pub(crate) unsafe fn open_part_then(
    rel: *mut c_void,
    blk: u32,
    gen_id: u64,
    m: *mut c_void,
    flags: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
    opener: unsafe fn(
        *mut c_void,
        *const c_void,
        *mut c_void,
        u32,
        *mut bool,
        *mut SiftErrBuf,
    ) -> SiftStatus,
) -> SiftStatus {
    let mut part: *mut c_void = ptr::null_mut();
    // SAFETY: opens part at `(blk, gen_id)`.
    let st = unsafe { sift_pg_part_open(rel, blk, gen_id, 0, &mut part, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: invokes `opener` on opened `part`.
    unsafe { opener(rel, part, m, flags, ok_out, err) }
}

pub(crate) unsafe fn sift_f2b_hook_scope_open_ref_run(
    rel: *mut c_void,
    sref_ptr: *const CSiftManifestScopeRef,
    m: *mut c_void,
    flags: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sref = unsafe { &*sref_ptr };
    let mut ok = false;
    let st = unsafe {
        open_part_then(
            rel,
            sref.header_blk,
            sref.meta_gen,
            m,
            flags,
            &mut ok,
            err,
            sift_rs_f2b_scope_open_part,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if !ok {
        let msg = format!("The summary of scope {} is damaged.", sref.scope_ord);
        let cmsg = CString::new(msg).unwrap_or_default();
        return unsafe { sift_pg_corrupt(rel, cmsg.as_ptr(), err) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_ctree_open_run(
    rel: *mut c_void,
    part: *const c_void,
    m_ptr: *mut c_void,
    flags: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = false };
    let mut sec = unsafe { sift_pg_part_section(part, SEC_SCOPE_HDR) };
    let mut cow: *const CScopeCowDir = ptr::null();
    if unsafe { !sift_pg_part_section(part, SEC_SCOPE_COW_DIR).is_null() } {
        let st = unsafe { sift_rs_f2b_cow_open(rel, part, sec.cast(), &mut cow, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut root_prefix = 0u32;
    let mut nextents = 0u32;
    let mut extents: *mut CScopeChunkExtent = ptr::null_mut();
    let root = unsafe { sift_pg_part_section(part, SEC_SCOPE_ROOT) };
    if !root.is_null() {
        sec = root;
        let st = unsafe {
            sift_rs_f2b_scope_root_read(
                rel,
                part,
                sec.cast(),
                (&raw mut extents).cast(),
                &mut nextents,
                &mut root_prefix,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let packed_len = if !cow.is_null() {
        unsafe { (*cow).len }
    } else if !sec.is_null() {
        unsafe { (*sec).len - u64::from(root_prefix) }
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
    let r_raw =
        unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), alloc_sz, 0, true, err) };
    if r_raw.is_null() {
        return SiftStatus::ErrOom;
    }
    let r = unsafe { &mut *r_raw.cast::<CScopeChunkReader>() };
    r.rel = rel;
    r.part = part;
    r.sec = sec.cast();
    r.cow = cow;
    r.root_prefix = root_prefix;
    r.nextents = nextents;
    r.extents = extents;
    r.cx = unsafe { sift_host_current_mcxt().cast() };
    r.no_put = want_cache;
    r.nlru = SIFT_SCOPE_SUB_LRU_SLOTS as u32;
    if want_cache {
        r.cow_read_page = unsafe { r_raw.cast::<u8>().add(r_aligned).cast() };
        unsafe { sift_pg_part_set_read_page_if_unset(part.cast_mut(), r.cow_read_page, 15) };
    }
    if !cow.is_null() {
        let cn = unsafe { (*cow).n as usize };
        let cp = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                cn.max(1) * size_of::<*mut c_void>(),
                0,
                true,
                err,
            )
        };
        let ce = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                cn.max(1) * size_of::<u64>(),
                0,
                false,
                err,
            )
        };
        if cp.is_null() || ce.is_null() {
            return SiftStatus::ErrOom;
        }
        r.cow_parts = cp.cast();
        r.cow_ends = ce.cast();
        let mut end = 0u64;
        for i in 0..cn {
            end += unsafe { (*cow.add(1).cast::<CScopeCowSpan>().add(i)).len };
            unsafe { *r.cow_ends.add(i) = end };
        }
    }
    let mut first = [0u8; 4096];
    let head_n = packed_len.min(4096);
    let st = unsafe {
        sift_f2b_hook_ctree_packed_read(r_raw, 0, head_n, first.as_mut_ptr().cast(), err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut hdr = CScopeChunkTreeHdr::default();
    let mut nspans_i = 0u32;
    if !unsafe {
        sift_rs_f2b_ctree_validate_hdr(
            first.as_ptr(),
            packed_len,
            !cow.is_null(),
            nextents,
            &mut hdr,
            &mut nspans_i,
        )
    } {
        return SiftStatus::Ok;
    }
    let mut halloc: Vec<u8> = Vec::new();
    let hbuf_ptr = if u64::from(hdr.hot_hdr_off) > head_n {
        halloc.resize(hdr.hot_hdr_off as usize, 0);
        halloc[..head_n as usize].copy_from_slice(&first[..head_n as usize]);
        let st = unsafe {
            sift_f2b_hook_ctree_packed_read(
                r_raw,
                head_n,
                u64::from(hdr.hot_hdr_off) - head_n,
                halloc.as_mut_ptr().add(head_n as usize).cast(),
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        halloc.as_ptr()
    } else {
        first.as_ptr()
    };
    unsafe { sift_pg_rel_locator_hash(rel, &mut r.locator, &mut r.relhash) };
    r.hdr = hdr;
    let mut pop_ok = false;
    let st = unsafe {
        sift_rs_f2b_ctree_populate_reader(
            r_raw.cast(),
            hbuf_ptr,
            nspans_i,
            packed_len,
            !cow.is_null(),
            &mut pop_ok,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if !pop_ok {
        return SiftStatus::Ok;
    }
    let spans_ok = unsafe {
        sift_scope_spans_valid(r.spans.as_ptr().cast(), r.nspans, r.rawlen)
            && sift_scope_ctree_opt_blob_valid(r, &r.monthmap, r.cold_end, packed_len)
            && sift_scope_ctree_opt_blob_valid(r, &r.dset_stream, r.tail_start, packed_len)
            && sift_scope_ctree_opt_blob_valid(r, &r.lazy_groups, r.tail_start, packed_len)
            && sift_scope_ctree_opt_blob_valid(r, &r.opt_dir, r.tail_start, packed_len)
    };
    if !spans_ok {
        return SiftStatus::Ok;
    }
    if !cow.is_null() && r.em_start < r.route_start {
        let mut em_ok = false;
        let st = unsafe { sift_rs_f2b_ctree_read_em_dir(r, packed_len, &mut em_ok, err) };
        if st != SiftStatus::Ok {
            return st;
        }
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
    let st = unsafe {
        sift_rs_f2a_scope_meta_open_range(
            m_ptr.cast::<SiftScopeMetaC>(),
            &obj,
            flags,
            &mut opened,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if opened {
        let m = unsafe { &mut *m_ptr.cast::<SiftScopeMetaC>() };
        m.chunk_reader = r_raw;
        m.chunk_close = ctree_close_cb as *const c_void;
        m.chunk_rebind = ctree_set_rel_cb as *const c_void;
        m.chunk_trim = ctree_trim_cb as *const c_void;
        unsafe { *ok_out = true };
    }
    SiftStatus::Ok
}
