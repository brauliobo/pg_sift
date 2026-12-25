//! Pure-Rust COW reader/writer, repack, link, and `ctree_open` orchestration
//! (replaces 100% of `src/host_pg/f2_scope_pg_cow.c` / `f2b_pg_hooks3.c`).

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::ffi::{CSiftExtent, CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::format::SIFT_PART_FLAG_SCOPE;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_alloc;
use crate::f2a_cube_ffi::abi::SiftScopeWriteC;
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::chunk_cow::{
    CScopeCowDir, CScopeCowSpan, sift_rs_f2b_cow_encode, sift_rs_f2b_cow_open, sift_scope_cow_size,
};
use super::chunk_cow_plan::{sift_rs_f2b_cow_needs_repack, sift_rs_f2b_cow_write};
use super::chunk_tree_types::{CScopeChunkReader, range_within};
use super::delta_journal::sift_rs_f2b_dj_read_hdr;
use super::pg_leaf::{
    PartHdrPrefix, sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_call_sec_read_raw,
    sift_pg_chunk_stats_add, sift_pg_derived_append, sift_pg_frozen_fxid,
    sift_pg_maint_can_write_since, sift_pg_maint_objects, sift_pg_manifest_new_gen,
    sift_pg_mcxt_create, sift_pg_mcxt_switch, sift_pg_part_header_blk, sift_pg_part_open,
    sift_pg_part_open_desc, sift_pg_part_read_sec, sift_pg_part_read_sec_bytes,
    sift_pg_part_section, sift_pg_part_set_read_page_if_unset, sift_pg_part_write_cost,
    sift_pg_part_write_one, sift_pg_phase_visit_cow, sift_pg_seg_corrupt,
    sift_pg_uncommitted_track_part,
};
use super::scan_storage_ffi::sift_rs_f2b_write_sections;
use super::{
    CScopeDeltaJournalHdr, INVALID_BLOCK_NUMBER, MAX_ALLOC_SIZE, SEC_SCOPE_HDR, SIFT_PAGE_PAYLOAD,
};

const SEC_SCOPE_COW_DIR: u16 = 1045;
const SIFT_SEC_FLAG_REQUIRED: u16 = 1;
const SIFT_PART_HDR_SIZE: usize = 104;

pub(crate) unsafe fn enter_mcxt(
    name: *const c_char,
    small: bool,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut c_void), SiftStatus> {
    let mut cx: *mut c_void = ptr::null_mut();
    // SAFETY: creates a child MemoryContext under CurrentMemoryContext and switches to it.
    let cur = unsafe { sift_host_current_mcxt() };
    let st = unsafe { sift_pg_mcxt_create(cur.cast(), name, small, &mut cx, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    // SAFETY: switches into `cx`.
    let prev = unsafe { sift_pg_mcxt_switch(cx) };
    Ok((cx, prev))
}

#[repr(C)]
struct CSiftSecInput {
    tag: u16,
    flags: u16,
    pad0: u32,
    data: *const c_void,
    len: u64,
    inline_in_header: bool,
    pad1: [u8; 7],
    fill: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)>,
    fill_arg: *mut c_void,
}

#[inline]
const fn maxalign(n: u64) -> u64 {
    (n + 7) & !7
}

#[inline]
const fn payload_pages(len: u64) -> u64 {
    let p = SIFT_PAGE_PAYLOAD as u64;
    if len == 0 { 0 } else { len.div_ceil(p) }
}

unsafe fn cow_payload_sec(
    rel: *mut c_void,
    part: *const c_void,
    span: &CScopeCowSpan,
    err: *mut SiftErrBuf,
) -> Result<*const CSiftSecDirEntry, SiftStatus> {
    // SAFETY: queries `part`'s section directory.
    let sec = unsafe { sift_pg_part_section(part, span.tag) };
    let len = if span.part_len > 0 {
        u64::from(span.part_len)
    } else {
        span.len
    };
    if sec.is_null() {
        return Err(unsafe {
            sift_pg_seg_corrupt(
                rel,
                span.part_gen,
                c"Invalid scope chunk payload.".as_ptr(),
                err,
            )
        });
    }
    // SAFETY: `sec` is non-null.
    let sec_len = unsafe { (*sec).len };
    if sec_len != len || !range_within(u64::from(span.part_off), span.len, len) {
        return Err(unsafe {
            sift_pg_seg_corrupt(
                rel,
                span.part_gen,
                c"Invalid scope chunk payload.".as_ptr(),
                err,
            )
        });
    }
    Ok(sec)
}

unsafe fn cow_span_part(
    r: &mut CScopeChunkReader,
    s: &CScopeCowSpan,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: `r.cow_parts` covers `s.part_slot`.
    let slot = unsafe { &mut *r.cow_parts.add(s.part_slot as usize) };
    if slot.is_null() {
        // SAFETY: switches into `r.cx` to open and cache `SiftPart`.
        let prev = unsafe { sift_pg_mcxt_switch(r.cx) };
        let mut opened: *mut c_void = ptr::null_mut();
        let st = unsafe { sift_pg_part_open(r.rel, s.header_blk, s.part_gen, 0, &mut opened, err) };
        if st == SiftStatus::Ok && !r.verify && !r.cow_read_page.is_null() {
            // SAFETY: attaches read-page cache if unset.
            unsafe { sift_pg_part_set_read_page_if_unset(opened, r.cow_read_page, 15) };
        }
        let _ = unsafe { sift_pg_mcxt_switch(prev) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        *slot = opened;
    }
    Ok(*slot)
}

pub(crate) unsafe fn sift_f2b_hook_cow_open_raw(
    rel: *mut c_void,
    root: *const c_void,
    data_sec: *const c_void,
    root_gen_out: *mut u64,
    root_blk_out: *mut u32,
    data_len_out: *mut u64,
    sec_len_out: *mut u64,
    raw_out: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `raw_out` is writable.
    unsafe { *raw_out = ptr::null_mut() };
    // SAFETY: queries `SEC_SCOPE_COW_DIR`.
    let sec = unsafe { sift_pg_part_section(root, SEC_SCOPE_COW_DIR) };
    if sec.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `sec` and `root` are valid.
    let (sec_len, root_gen) = unsafe { ((*sec).len, (*root.cast::<PartHdrPrefix>()).part_gen) };
    if sec_len < sift_scope_cow_size(0) || sec_len > (MAX_ALLOC_SIZE as u64) || data_sec.is_null() {
        // SAFETY: raises `SIFT_SEG_CORRUPT`.
        return unsafe {
            sift_pg_seg_corrupt(
                rel,
                root_gen,
                c"Invalid scope chunk directory size.".as_ptr(),
                err,
            )
        };
    }
    let mut bytes = 0u64;
    let mut ptr_c: *mut c_char = ptr::null_mut();
    // SAFETY: reads `SEC_SCOPE_COW_DIR` bytes.
    let st =
        unsafe { sift_pg_part_read_sec(rel, root, SEC_SCOPE_COW_DIR, &mut bytes, &mut ptr_c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: output pointers are writable.
    unsafe {
        *root_gen_out = root_gen;
        *root_blk_out = sift_pg_part_header_blk(root);
        *data_len_out = (*data_sec.cast::<CSiftSecDirEntry>()).len;
        *sec_len_out = sec_len;
        *raw_out = ptr_c.cast::<u8>();
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cow_reader_read(
    r_ptr: *mut c_void,
    mut off: u64,
    mut len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visits and reads `CScopeChunkReader`.
    unsafe {
        sift_pg_phase_visit_cow(0);
        sift_pg_phase_visit_cow(1);
    }
    let r = unsafe { &mut *r_ptr.cast::<CScopeChunkReader>() };
    let dir = unsafe { &*r.cow };
    // SAFETY: `CScopeCowSpan` array immediately follows `CScopeCowDir` header.
    let spans =
        unsafe { slice::from_raw_parts(r.cow.add(1).cast::<CScopeCowSpan>(), dir.n as usize) };
    if !range_within(off, len, dir.len) {
        let part_gen = unsafe { (*r.part.cast::<PartHdrPrefix>()).part_gen };
        return unsafe {
            sift_pg_seg_corrupt(
                r.rel,
                part_gen,
                c"Scope chunk read out of range.".as_ptr(),
                err,
            )
        };
    }
    let lo = spans.partition_point(|s| s.off + s.len <= off);
    let mut external = if lo > 0 {
        // SAFETY: `r.cow_ends` has `dir.n` entries.
        unsafe { *r.cow_ends.add(lo - 1) }
    } else {
        0
    };
    let mut to = dst.cast::<u8>();
    for (i, s) in spans.iter().enumerate().skip(lo) {
        if len == 0 {
            break;
        }
        if off < s.off {
            let n = len.min(s.off - off);
            // SAFETY: reads inline payload from root part.
            let st = unsafe {
                sift_pg_part_read_sec_bytes(
                    r.rel,
                    r.part,
                    r.sec.cast::<CSiftSecDirEntry>(),
                    off - external,
                    n,
                    to.cast(),
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            off += n;
            len -= n;
            to = unsafe { to.add(n as usize) };
        }
        if len > 0 && off < s.off + s.len {
            let n = len.min(s.off + s.len - off);
            let part = match unsafe { cow_span_part(r, s, err) } {
                Ok(p) => p,
                Err(st) => return st,
            };
            let sec = match unsafe { cow_payload_sec(r.rel, part, s, err) } {
                Ok(sc) => sc,
                Err(st) => return st,
            };
            let st = unsafe {
                sift_pg_part_read_sec_bytes(
                    r.rel,
                    part,
                    sec,
                    u64::from(s.part_off) + (off - s.off),
                    n,
                    to.cast(),
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            off += n;
            len -= n;
            to = unsafe { to.add(n as usize) };
        }
        external = unsafe { *r.cow_ends.add(i) };
    }
    if len > 0 {
        return unsafe {
            sift_pg_part_read_sec_bytes(
                r.rel,
                r.part,
                r.sec.cast::<CSiftSecDirEntry>(),
                off - external,
                len,
                to.cast(),
                err,
            )
        };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cow_plan_read_packed(
    packed: *const c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `packed` is a valid `SiftScopeWriteC` with non-null `read` callback.
    let w = unsafe { &*packed.cast::<SiftScopeWriteC>() };
    // SAFETY: invokes `w.read(w.arg, off, len, dst)` inside `SIFT_HOST_TRY`.
    unsafe { sift_pg_call_sec_read_raw(w.read, w.arg, off, len, dst.cast(), err) }
}

pub(crate) unsafe fn sift_f2b_hook_cow_same_payload(
    old_ptr: *mut c_void,
    s_ptr: *const CScopeCowSpan,
    packed: *const c_void,
    packed_off: u64,
    same_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `same_out` is writable.
    unsafe { *same_out = true };
    let old = unsafe { &mut *old_ptr.cast::<CScopeChunkReader>() };
    let s = unsafe { &*s_ptr };
    let rel = old.rel;
    let part = match unsafe { cow_span_part(old, s, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    let sec = match unsafe { cow_payload_sec(rel, part, s, err) } {
        Ok(sc) => sc,
        Err(st) => return st,
    };
    let mut a = [0u8; BLCKSZ];
    let mut b = [0u8; BLCKSZ];
    let mut off = 0u64;
    while off < s.len {
        let n = (s.len - off).min(BLCKSZ as u64);
        let st = unsafe {
            sift_pg_part_read_sec_bytes(
                rel,
                part,
                sec,
                u64::from(s.part_off) + off,
                n,
                a.as_mut_ptr().cast(),
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        let st2 = unsafe {
            sift_f2b_hook_cow_plan_read_packed(packed, packed_off + off, n, b.as_mut_ptr(), err)
        };
        if st2 != SiftStatus::Ok {
            return st2;
        }
        if a[..n as usize] != b[..n as usize] {
            unsafe { *same_out = false };
            break;
        }
        off += n;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cow_batch_cost(rel: *mut c_void, len: u64) -> u64 {
    let room = (SIFT_PAGE_PAYLOAD as u64)
        - maxalign((SIFT_PART_HDR_SIZE + size_of::<CSiftSecDirEntry>()) as u64);
    let npages = if maxalign(len) <= room {
        0
    } else {
        payload_pages(len)
    };
    let ninline = (room / (size_of::<CSiftExtent>() as u64)) as u32;
    // SAFETY: pure cost calculation.
    unsafe { sift_pg_part_write_cost(rel, npages, ninline) }
}

struct CowBatchIn {
    packed: *const c_void,
    rel: *mut c_void,
    src_dir: *const CScopeCowDir,
    parts: *mut *mut c_void,
    idxs: *const u32,
    cur: u32,
    cur_off: u64,
}

unsafe fn read_batch_into(
    b: &mut CowBatchIn,
    mut off: u64,
    mut len: u64,
    mut to: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if off < b.cur_off {
        b.cur = 0;
        b.cur_off = 0;
    }
    // SAFETY: `b.src_dir` and `b.idxs` are valid for the duration of `sift_f2b_hook_cow_flush_batch`.
    let spans = unsafe { b.src_dir.add(1).cast::<CScopeCowSpan>() };
    while len > 0 {
        // SAFETY: `b.cur` indexes a valid entry in `b.idxs` and `spans`.
        let mut s = unsafe { &*spans.add(*b.idxs.add(b.cur as usize) as usize) };
        while b.cur_off + s.len <= off {
            b.cur_off += s.len;
            b.cur += 1;
            // SAFETY: advancing within batch spans.
            s = unsafe { &*spans.add(*b.idxs.add(b.cur as usize) as usize) };
        }
        let in_span = off - b.cur_off;
        let take = len.min(s.len - in_span);
        let st = if s.part_gen == 0 {
            // SAFETY: reads packed stream range.
            unsafe { sift_f2b_hook_cow_plan_read_packed(b.packed, s.off + in_span, take, to, err) }
        } else {
            // SAFETY: `b.parts` covers `s.part_slot`.
            let slot = unsafe { &mut *b.parts.add(s.part_slot as usize) };
            let st_o = if slot.is_null() {
                // SAFETY: opens source part on demand.
                unsafe { sift_pg_part_open(b.rel, s.header_blk, s.part_gen, 0, slot, err) }
            } else {
                SiftStatus::Ok
            };
            if st_o != SiftStatus::Ok {
                st_o
            } else {
                // SAFETY: validates and reads source span section bytes.
                match unsafe { cow_payload_sec(b.rel, *slot, s, err) } {
                    Ok(sec) => unsafe {
                        sift_pg_part_read_sec_bytes(
                            b.rel,
                            *slot,
                            sec,
                            u64::from(s.part_off) + in_span,
                            take,
                            to.cast(),
                            err,
                        )
                    },
                    Err(e) => e,
                }
            }
        };
        if st != SiftStatus::Ok {
            return st;
        }
        off += take;
        len -= take;
        // SAFETY: advances output pointer by `take` within caller buffer.
        to = unsafe { to.add(take as usize) };
    }
    SiftStatus::Ok
}

unsafe extern "C" fn cow_read_batch_cb(arg: *mut c_void, off: u64, len: u64, dst: *mut c_char) {
    // SAFETY: `arg` points to stack-allocated `CowBatchIn` during `sift_part_write`.
    let b = unsafe { &mut *arg.cast::<CowBatchIn>() };
    let rel = b.rel;
    // SAFETY: runs `read_batch_into` inside `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| read_batch_into(b, off, len, dst.cast::<u8>(), eb)) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_cow_flush_batch(
    rel: *mut c_void,
    build: *mut c_void,
    packed: *const c_void,
    src_dir: *const CScopeCowDir,
    parts_cache: *mut *mut c_void,
    dir: *mut CScopeCowDir,
    tag: u16,
    idxs: *const u32,
    nb: u32,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut part_gen = 0u64;
    // SAFETY: allocates next generation id.
    let st = unsafe { sift_pg_manifest_new_gen(rel, 1, &mut part_gen, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut input = CowBatchIn {
        packed,
        rel,
        src_dir,
        parts: parts_cache,
        idxs,
        cur: 0,
        cur_off: 0,
    };
    let room = (SIFT_PAGE_PAYLOAD as u64)
        - maxalign((SIFT_PART_HDR_SIZE + size_of::<CSiftSecDirEntry>()) as u64);
    let mut inline_buf: Vec<u8> = Vec::new();
    let (data_ptr, fill_fn): (
        *const c_void,
        Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)>,
    ) = if maxalign(len) <= room {
        inline_buf.resize(len as usize, 0);
        // SAFETY: fills `inline_buf` via `read_batch_into` without longjmp.
        let st_r = unsafe { read_batch_into(&mut input, 0, len, inline_buf.as_mut_ptr(), err) };
        if st_r != SiftStatus::Ok {
            return st_r;
        }
        (inline_buf.as_ptr().cast(), None)
    } else {
        (ptr::null(), Some(cow_read_batch_cb))
    };
    let mut desc: CSiftPartDesc = unsafe { core::mem::zeroed() };
    // SAFETY: writes one COW batch part via thin leaf primitive.
    let st = unsafe {
        sift_pg_part_write_one(
            rel,
            part_gen,
            tag,
            SIFT_SEC_FLAG_REQUIRED,
            data_ptr,
            len,
            fill_fn,
            (&raw mut input).cast(),
            (&raw mut desc).cast(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: tracks uncommitted part and updates maintenance/test counters.
    let st = unsafe { sift_pg_uncommitted_track_part(build, (&raw const desc).cast(), 0, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        sift_pg_maint_objects(desc.nbytes);
        sift_pg_chunk_stats_add(7, desc.nbytes);
    }
    let mut part_off = 0u64;
    let first_idx = unsafe { *idxs };
    for k in 0..(nb as usize) {
        // SAFETY: `idxs[k]` is a valid span index in `dir`.
        let s = unsafe {
            &mut *dir
                .add(1)
                .cast::<CScopeCowSpan>()
                .add(*idxs.add(k) as usize)
        };
        s.part_gen = desc.part_gen;
        s.part_bytes = desc.nbytes;
        s.header_blk = desc.header_blk;
        s.part_off = part_off as u32;
        s.part_slot = first_idx;
        s.part_len = len as u32;
        part_off += s.len;
    }
    SiftStatus::Ok
}

struct OldHdrSrc {
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSiftSecDirEntry,
}

unsafe extern "C" fn fill_old_hdr_cb(arg: *mut c_void, off: u64, len: u64, dst: *mut c_char) {
    // SAFETY: `arg` points to `OldHdrSrc` during `sift_f2s_write_sections`.
    let src = unsafe { &*arg.cast::<OldHdrSrc>() };
    unsafe {
        pg_rs_call(src.rel, |eb| {
            sift_pg_part_read_sec_bytes(src.rel, src.part, src.sec, off, len, dst.cast(), eb)
        });
    }
}

pub(crate) unsafe fn sift_f2b_hook_cow_repack_run(
    rel: *mut c_void,
    build: *mut c_void,
    root: *mut c_void,
    publication_cost: u64,
    started: u64,
    done_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *done_out = true };
    let (cx, prev) = match unsafe { enter_mcxt(c"sift scope cow repack".as_ptr(), false, err) } {
        Ok(pair) => pair,
        Err(st) => return st,
    };
    let mut old_part: *mut c_void = ptr::null_mut();
    let mut status = unsafe { sift_pg_part_open_desc(rel, root, 0, &mut old_part, err) };
    if status == SiftStatus::Ok {
        let hdr_sec = unsafe { sift_pg_part_section(old_part, SEC_SCOPE_HDR) };
        let mut old_dir: *const CScopeCowDir = ptr::null();
        status = unsafe { sift_rs_f2b_cow_open(rel, old_part, hdr_sec.cast(), &mut old_dir, err) };
        if status == SiftStatus::Ok && !old_dir.is_null() && !hdr_sec.is_null() {
            let n = unsafe { (*old_dir).n };
            let mut need = false;
            if n > 0 {
                status = unsafe { sift_rs_f2b_cow_needs_repack(rel, root, &mut need, err) };
            }
            if status == SiftStatus::Ok && n > 0 && need {
                let dir_size = sift_scope_cow_size(n);
                let hdr_len = unsafe { (*hdr_sec).len };
                let ninline =
                    ((SIFT_PAGE_PAYLOAD - SIFT_PART_HDR_SIZE - 2 * size_of::<CSiftSecInput>())
                        / size_of::<CSiftExtent>()) as u32;
                let cost = publication_cost
                    + unsafe {
                        sift_pg_part_write_cost(
                            rel,
                            payload_pages(hdr_len + maxalign(dir_size)),
                            ninline,
                        )
                    };
                if !unsafe { sift_pg_maint_can_write_since(cost, true, started) } {
                    unsafe { *done_out = false };
                } else {
                    let dir = unsafe {
                        sift_host_alloc(
                            ptr::null_mut(),
                            ptr::null_mut(),
                            dir_size as usize,
                            0,
                            false,
                            err,
                        )
                    }
                    .cast::<CScopeCowDir>();
                    if dir.is_null() {
                        status = SiftStatus::ErrOom;
                    } else {
                        unsafe {
                            ptr::copy_nonoverlapping(
                                old_dir.cast::<u8>(),
                                dir.cast::<u8>(),
                                dir_size as usize,
                            );
                        }
                        status =
                            unsafe { sift_rs_f2b_cow_write(rel, build, ptr::null(), dir, err) };
                        let mut enc_ptr: *mut c_void = ptr::null_mut();
                        let mut enc_len = 0u64;
                        if status == SiftStatus::Ok {
                            status = unsafe {
                                sift_rs_f2b_cow_encode(dir, &mut enc_len, &mut enc_ptr, err)
                            };
                        }
                        let mut new_gen = 0u64;
                        if status == SiftStatus::Ok {
                            status = unsafe { sift_pg_manifest_new_gen(rel, 1, &mut new_gen, err) };
                        }
                        if status == SiftStatus::Ok {
                            let mut hdr_src = OldHdrSrc {
                                rel,
                                part: old_part,
                                sec: hdr_sec,
                            };
                            let secs = [
                                CSiftSecInput {
                                    tag: SEC_SCOPE_HDR,
                                    flags: SIFT_SEC_FLAG_REQUIRED,
                                    pad0: 0,
                                    data: ptr::null(),
                                    len: hdr_len,
                                    inline_in_header: false,
                                    pad1: [0; 7],
                                    fill: Some(fill_old_hdr_cb),
                                    fill_arg: (&raw mut hdr_src).cast(),
                                },
                                CSiftSecInput {
                                    tag: SEC_SCOPE_COW_DIR,
                                    flags: SIFT_SEC_FLAG_REQUIRED,
                                    pad0: 0,
                                    data: enc_ptr,
                                    len: enc_len,
                                    inline_in_header: false,
                                    pad1: [0; 7],
                                    fill: None,
                                    fill_arg: ptr::null_mut(),
                                },
                            ];
                            let nrows = unsafe { (*old_part.cast::<PartHdrPrefix>()).nrows as u32 };
                            let mut sref: CSiftManifestScopeRef = unsafe { core::mem::zeroed() };
                            status = unsafe {
                                sift_rs_f2b_write_sections(
                                    rel,
                                    0,
                                    secs.as_ptr().cast(),
                                    2,
                                    new_gen,
                                    nrows,
                                    root,
                                    &mut sref,
                                    err,
                                )
                            };
                        }
                    }
                }
            }
        }
    }
    let _ = unsafe { sift_pg_mcxt_switch(prev) };
    let st_del = unsafe { sift_host_pg_mcxt_delete(cx.cast::<HostMemCtx>(), err) };
    if status != SiftStatus::Ok {
        status
    } else {
        st_del
    }
}

pub(crate) unsafe fn sift_f2b_hook_cow_link_run(
    rel: *mut c_void,
    root: *const c_void,
    staging: *const c_void,
    build: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut p1: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_part_open_desc(rel, root, 0, &mut p1, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut dj = CScopeDeltaJournalHdr::default();
    let mut is_dj = false;
    let st = unsafe { sift_rs_f2b_dj_read_hdr(rel, p1, &mut dj, &mut is_dj, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let frozen = unsafe { sift_pg_frozen_fxid() };
    if is_dj {
        let mut base_rec: SiftDerivedRecord = unsafe { core::mem::zeroed() };
        base_rec.link.src_gen = dj.base_part_gen + 1;
        base_rec.link.derived_gen = dj.base_part_gen;
        base_rec.part.part_gen = dj.base_part_gen;
        base_rec.part.header_blk = dj.base_header_blk;
        base_rec.part.nbytes = u64::from(dj.base_nbytes);
        base_rec.part.flags = SIFT_PART_FLAG_SCOPE as u16;
        base_rec.part.dv_blk = INVALID_BLOCK_NUMBER;
        base_rec.part.col_delta_blk = INVALID_BLOCK_NUMBER;
        base_rec.part.min_xid = frozen;
        base_rec.part.max_xid = frozen;
        let st = unsafe { sift_pg_derived_append(build, (&raw const base_rec).cast(), err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let st = unsafe {
            sift_pg_part_open(rel, dj.base_header_blk, dj.base_part_gen, 0, &mut p1, err)
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut d1: *const CScopeCowDir = ptr::null();
    let st = unsafe {
        sift_rs_f2b_cow_open(
            rel,
            p1,
            sift_pg_part_section(p1, SEC_SCOPE_HDR).cast(),
            &mut d1,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut d2: *const CScopeCowDir = ptr::null();
    if !staging.is_null() {
        let mut p2: *mut c_void = ptr::null_mut();
        let st = unsafe { sift_pg_part_open_desc(rel, staging, 0, &mut p2, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let st = unsafe {
            sift_rs_f2b_cow_open(
                rel,
                p2,
                sift_pg_part_section(p2, SEC_SCOPE_HDR).cast(),
                &mut d2,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut all_spans: Vec<CScopeCowSpan> = Vec::new();
    if !d1.is_null() {
        let n1 = unsafe { (*d1).n as usize };
        all_spans.extend_from_slice(unsafe {
            slice::from_raw_parts(d1.add(1).cast::<CScopeCowSpan>(), n1)
        });
    }
    if !d2.is_null() {
        let n2 = unsafe { (*d2).n as usize };
        all_spans.extend_from_slice(unsafe {
            slice::from_raw_parts(d2.add(1).cast::<CScopeCowSpan>(), n2)
        });
    }
    all_spans.sort_unstable_by_key(|s| s.part_gen);
    let mut last_gen = 0u64;
    for s in &all_spans {
        if s.part_gen == last_gen {
            continue;
        }
        last_gen = s.part_gen;
        let mut rec: SiftDerivedRecord = unsafe { core::mem::zeroed() };
        rec.link.src_gen = s.part_gen + 1;
        rec.link.derived_gen = s.part_gen;
        rec.part.part_gen = s.part_gen;
        rec.part.header_blk = s.header_blk;
        rec.part.nbytes = s.part_bytes;
        rec.part.dv_blk = INVALID_BLOCK_NUMBER;
        rec.part.col_delta_blk = INVALID_BLOCK_NUMBER;
        rec.part.min_xid = frozen;
        rec.part.max_xid = frozen;
        let st = unsafe { sift_pg_derived_append(build, (&raw const rec).cast(), err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cow_root_open_dir(
    rel: *mut c_void,
    root: *const c_void,
    dir_out: *mut *const CScopeCowDir,
    cx_out: *mut *mut c_void,
    prev_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *dir_out = ptr::null();
        *cx_out = ptr::null_mut();
        *prev_out = ptr::null_mut();
    }
    let (cx, prev) = match unsafe { enter_mcxt(c"sift scope cow inspect".as_ptr(), false, err) } {
        Ok(pair) => pair,
        Err(st) => return st,
    };
    let mut part: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_part_open_desc(rel, root, 0, &mut part, err) };
    if st != SiftStatus::Ok {
        let _ = unsafe { sift_pg_mcxt_switch(prev) };
        let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast::<HostMemCtx>(), err) };
        return st;
    }
    let mut dir: *const CScopeCowDir = ptr::null();
    let st = unsafe {
        sift_rs_f2b_cow_open(
            rel,
            part,
            sift_pg_part_section(part, SEC_SCOPE_HDR).cast(),
            &mut dir,
            err,
        )
    };
    if st != SiftStatus::Ok {
        let _ = unsafe { sift_pg_mcxt_switch(prev) };
        let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast::<HostMemCtx>(), err) };
        return st;
    }
    unsafe {
        *dir_out = dir;
        *cx_out = cx;
        *prev_out = prev;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cow_root_close_cx(cx: *mut c_void, prev: *mut c_void) {
    if !prev.is_null() {
        let _ = unsafe { sift_pg_mcxt_switch(prev) };
    }
    if !cx.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast::<HostMemCtx>(), &mut eb) };
    }
}

pub(crate) unsafe fn sift_f2b_hook_cow_stats_add(kind: u32) {
    if kind == 1 || kind == 2 {
        unsafe { sift_pg_chunk_stats_add(kind + 4, 1) };
    }
}

pub(crate) unsafe fn sift_f2b_phase_visit_cow_span_index() {
    unsafe { sift_pg_phase_visit_cow(0) };
}

pub(crate) use super::ctree_open_rt::{
    sift_f2b_hook_ctree_open_run, sift_f2b_hook_scope_open_part_run,
    sift_f2b_hook_scope_open_ref_run, sift_f2b_hook_scope_pack_flat,
};
