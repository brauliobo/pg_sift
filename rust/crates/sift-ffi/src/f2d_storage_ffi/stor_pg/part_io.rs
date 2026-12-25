//! Pure-Rust host leaf wrappers and dynamic JSONB/part I/O orchestration,
//! replacing `src/host_pg/f2_storage_pg_part_read.c` and `src/host_pg/f2_storage_pg_part_write.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2_fsm_manifest_ffi::fsm_rt_core::alloc_stream_into_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_release::alloc_meta_page_top_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::new_gen_inner;
use crate::f2_storage::store::store_open_impl;
use crate::f2d_storage_ffi::abi::{CExtent, CGranuleDesc, CPartDesc, CRelFileLocator};
use crate::f2d_storage_ffi::abi_structs::CSiftColSchema;
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::sift_maint_page_write_cost;
use crate::f2d_storage_ffi::granule_abi::{CGranuleView, CStrCell};
use crate::f2d_storage_ffi::part_preferred_ffi::{
    sift_part_preferred_of, sift_part_take_preferred,
};
use crate::f2d_storage_ffi::stor_pg::hooks::sift_f2d_rel_locator;
use crate::f2d_storage_ffi::stor_pg::{
    SiftF2StorReq, sql_err, st_fast, st_op, st_op_res, stor_globals, stor_rel_att, stor_rel_info,
    stor_store_info,
};
use crate::flip3_f2_storage::shred_dyn_ffi::{
    CSiftDynConfig, sift_rs_dyn_builder_begin_row, sift_rs_dyn_builder_end_row,
    sift_rs_dyn_builder_put_bool, sift_rs_dyn_builder_put_f64, sift_rs_dyn_builder_put_i64,
    sift_rs_dyn_builder_put_null, sift_rs_dyn_builder_put_str,
};
use crate::guard::host_try;
use crate::r3_core_ffi::meta_peek::sift_rs_r3_meta_resolve_minor;
use crate::r3_f2_fm_ffi::core_ext_vis::sift_rs_extlist_read;
use crate::r3_f2_fm_ffi::fsm_release_guard::{
    sift_fsm_release_blocks_quiet, sift_fsm_release_quiet, sift_rs_uncommitted_guard_alloc_meta,
};
use crate::r3_f2_gp_ffi::du_pg::{res_to_status, unit_to_status};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_page_block;
use crate::r3_f2_gp_ffi::f2_part_ffi::{
    CBlockReq, CCopySlice, part_header_blk, part_part_gen, part_part_id,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CPartAdmission, CSecInput};

const RELPERSISTENCE_TEMP: i32 = b't' as i32;
const SIFT_EXTLIST_CAP: u64 = 1016;

/* ---- SiftPartReadPage cache helpers (f2_storage_pg_part_read.c) ---- */

#[repr(C)]
struct CPartReadPage {
    part: *const c_void,
    block: u32,
    data: [u8; BLCKSZ],
}

#[inline]
unsafe fn part_rp_slot(part: *const c_void, block: u32) -> *mut CPartReadPage {
    // SiftPart.read_page @224, read_page_mask @232
    let rp = unsafe { *part.cast::<u8>().add(224).cast::<*mut CPartReadPage>() };
    if rp.is_null() {
        return ptr::null_mut();
    }
    let mask = unsafe { *part.cast::<u8>().add(232) } as u32;
    unsafe { rp.add((block & mask) as usize) }
}

unsafe fn rp_find(part: *const c_void, block: u32) -> *const u8 {
    let slot = unsafe { part_rp_slot(part, block) };
    if slot.is_null() {
        return ptr::null();
    }
    let s = unsafe { &*slot };
    if ptr::eq(s.part, part) && s.block == block {
        s.data.as_ptr()
    } else {
        ptr::null()
    }
}

unsafe fn rp_store(part: *const c_void, block: u32, data: *const u8) {
    let slot = unsafe { part_rp_slot(part, block) };
    if slot.is_null() {
        return;
    }
    unsafe {
        (*slot).part = part;
        (*slot).block = block;
        ptr::copy_nonoverlapping(data, (*slot).data.as_mut_ptr(), SIFT_PAGE_PAYLOAD as usize);
    }
}

unsafe fn read_page_cached_into(
    rel: *mut c_void,
    part: *const c_void,
    block: u32,
    buf: &mut [u8; SIFT_PAGE_PAYLOAD as usize],
) -> Result<*const u8, SiftError> {
    let hit = unsafe { rp_find(part, block) };
    if !hit.is_null() {
        return Ok(hit);
    }
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.p[0] = rel;
    r.p[1] = buf.as_mut_ptr().cast();
    r.u32s[0] = block;
    r.u32s[1] = part_part_id(part);
    r.u64s[0] = part_part_gen(part);
    unsafe { st_op_res(3, &mut r)? };
    unsafe { rp_store(part, block, buf.as_ptr()) };
    Ok(buf.as_ptr())
}

pub unsafe fn sift_f2d_phase_visit(which: c_int) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 7;
    r.i32s[1] = which;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_part_read_page_cached_try(
    rel: *mut c_void,
    part: *const c_void,
    blk: u32,
    in_page: u64,
    n: u64,
    out: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut scratch = [0u8; SIFT_PAGE_PAYLOAD as usize];
    let res = (|| -> Result<(), SiftError> {
        let data = unsafe { read_page_cached_into(rel, part, blk, &mut scratch)? };
        unsafe {
            ptr::copy_nonoverlapping(data.add(in_page as usize), out.cast::<u8>(), n as usize)
        };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_part_read_streamed_try(
    rel: *mut c_void,
    part: *const c_void,
    mut off: u64,
    mut len: u64,
    mut out: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let pay = SIFT_PAGE_PAYLOAD as u64;
        let p0 = off / pay;
        let blk0 = unsafe { sift_part_page_block(part.cast(), p0) };
        let hit = unsafe { rp_find(part, blk0) };
        if !hit.is_null() {
            let ip = off % pay;
            let n = len.min(pay - ip);
            unsafe { ptr::copy_nonoverlapping(hit.add(ip as usize), out.cast::<u8>(), n as usize) };
            out = unsafe { out.add(n as usize) };
            off += n;
            len -= n;
            if len == 0 {
                return Ok(());
            }
            if off / pay == (off + len - 1) / pay {
                let mut scratch = [0u8; SIFT_PAGE_PAYLOAD as usize];
                let blk1 = unsafe { sift_part_page_block(part.cast(), off / pay) };
                let data = unsafe { read_page_cached_into(rel, part, blk1, &mut scratch)? };
                unsafe {
                    ptr::copy_nonoverlapping(
                        data.add((off % pay) as usize),
                        out.cast::<u8>(),
                        len as usize,
                    );
                }
                return Ok(());
            }
        }
        // SiftExtentReadStream opaque stack buffer (512 bytes >= sizeof(SiftExtentReadStream))
        let mut ios = [0u64; 64];
        let mut br = SiftF2StorReq::default();
        br.i32s[0] = 9;
        br.i32s[1] = 0;
        br.p[0] = rel;
        br.p[1] = part.cast_mut();
        br.p[2] = ios.as_mut_ptr().cast();
        br.u64s[0] = off / pay;
        br.u64s[1] = (off + len - 1) / pay + 1;
        unsafe { st_op_res(3, &mut br)? };
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD as usize];
        let loop_res = (|| -> Result<(), SiftError> {
            while len > 0 {
                let mut nr = SiftF2StorReq::default();
                nr.i32s[0] = 9;
                nr.i32s[1] = 1;
                nr.p[2] = ios.as_mut_ptr().cast();
                nr.p[3] = page_buf.as_mut_ptr().cast();
                unsafe { st_op_res(3, &mut nr)? };
                if nr.i32s[2] == 0 {
                    break;
                }
                let ip = off % pay;
                let n = len.min(pay - ip);
                unsafe {
                    ptr::copy_nonoverlapping(
                        page_buf.as_ptr().add(ip as usize),
                        out.cast::<u8>(),
                        n as usize,
                    );
                }
                if n == len {
                    unsafe { rp_store(part, nr.u32s[0], page_buf.as_ptr()) };
                }
                out = unsafe { out.add(n as usize) };
                off += n;
                len -= n;
            }
            Ok(())
        })();
        let mut er = SiftF2StorReq::default();
        er.i32s[0] = 9;
        er.i32s[1] = 2;
        er.p[2] = ios.as_mut_ptr().cast();
        let _ = unsafe { st_op_res(3, &mut er) };
        loop_res
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_part_read_single_req_try(
    rel: *mut c_void,
    part: *const c_void,
    req: *const CBlockReq,
    slices: *const CCopySlice,
    dst_base: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut scratch = [0u8; SIFT_PAGE_PAYLOAD as usize];
    let res = (|| -> Result<(), SiftError> {
        let rq = unsafe { &*req };
        let data = unsafe { read_page_cached_into(rel, part, rq.blkno, &mut scratch)? };
        for s in rq.slice_first..rq.slice_first + rq.slice_count {
            let sl = unsafe { &*slices.add(s as usize) };
            unsafe {
                ptr::copy_nonoverlapping(
                    data.add(usize::from(sl.page_off)),
                    dst_base.cast::<u8>().add(sl.dst_off as usize),
                    usize::from(sl.len),
                );
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_part_ios_exec_slices_try(
    rel: *mut c_void,
    reqs: *const CBlockReq,
    nreqs: u32,
    slices: *const CCopySlice,
    dst_base: *mut c_char,
    part_gen: u64,
    part_id: u32,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::f2d_storage_ffi::stor_pg::st_req(10, mode, rel, reqs.cast_mut().cast());
    r.u32s[0] = nreqs;
    r.u32s[1] = part_id;
    r.u64s[0] = part_gen;
    r.p[2] = slices.cast_mut().cast();
    r.p[3] = dst_base.cast();
    unsafe { st_op(3, &mut r, err) }
}

pub unsafe fn sift_r3_wide_note_stream() {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = 1;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_wide_note_disk(bytes: u64) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = 2;
    r.u64s[0] = bytes;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_wide_colz_require_try(alg: c_int, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 12;
    r.i32s[1] = alg;
    unsafe { st_op(3, &mut r, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_wide_read_block_try(
    rel: *mut c_void,
    part: *const c_void,
    stream_id: u32,
    bidx: u32,
    boff: u32,
    take: u32,
    dst: *mut c_char,
    cache_put: bool,
    loader: unsafe extern "C" fn(*mut c_void, *mut c_char, u32) -> u32,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ri = unsafe { stor_rel_info(rel, ptr::null_mut()) };
    let hblk = part_header_blk(part);
    let pgen = part_part_gen(part);
    let cacheable = ri.i32s[1] != RELPERSISTENCE_TEMP && hblk != INVALID_BLOCK_NUMBER && pgen != 0;
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 11;
    r.i32s[1] = i32::from(cacheable);
    r.i32s[2] = i32::from(cache_put);
    r.u32s[0] = hblk;
    r.u32s[1] = part_part_id(part);
    r.u32s[2] = stream_id;
    r.u32s[3] = bidx;
    r.u32s[4] = boff;
    r.u32s[5] = take;
    r.u64s[0] = pgen;
    r.p[0] = rel;
    r.p[1] = dst.cast();
    r.p[2] = loader as *mut c_void;
    r.p[3] = ctx;
    unsafe { st_op(3, &mut r, err) }
}

pub unsafe fn sift_r3_cf_cc_note(tag: u8, handled: bool) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = 0;
    r.i32s[2] = i32::from(handled);
    r.u32s[0] = u32::from(tag);
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_raise_disk_full_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    let s = if msg.is_null() {
        "disk full".to_owned()
    } else {
        unsafe { CStr::from_ptr(msg) }
            .to_string_lossy()
            .into_owned()
    };
    unsafe { unit_to_status(Err(sql_err(b"53100", s, "", "")), err) }
}

pub unsafe fn sift_r3_retry_tries() -> c_int {
    unsafe { stor_globals().i32s[2] }
}

/* ---- Part write & Dyn JSONB hooks (f2_storage_pg_part_write.c) ---- */

pub unsafe fn sift_r3_pf_desc_set_exact_mask(
    d: *mut CPartDesc,
    exc_data: *const c_void,
    exc_len: u64,
    has_exc: bool,
) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = 12;
    r.i32s[2] = i32::from(has_exc);
    r.p[0] = d.cast();
    r.p[1] = exc_data.cast_mut();
    r.u64s[0] = exc_len;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_pf_temp_file_limit() -> c_int {
    unsafe { stor_globals().i32s[1] }
}

pub unsafe fn sift_r3_pf_relname(rel: *mut c_void) -> *const c_char {
    unsafe { stor_rel_info(rel, ptr::null_mut()).p[1].cast() }
}

pub unsafe fn sift_r3_pf_holdoff_count() -> u32 {
    unsafe { stor_globals().u32s[2] }
}

pub unsafe fn sift_r3_pf_point_hit_try(name: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 0;
    r.p[0] = name.cast_mut().cast();
    unsafe { st_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_pf_call_fill_try(
    fill: unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char),
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 1;
    r.p[0] = fill as *mut c_void;
    r.p[1] = arg;
    r.p[2] = dst.cast();
    r.u64s[0] = off;
    r.u64s[1] = len;
    unsafe { st_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_pf_write_hdr_xlog_try(
    rel: *mut c_void,
    hdr_blk: u32,
    page: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = 1;
    r.u32s[0] = hdr_blk;
    r.p[0] = rel;
    r.p[1] = page.cast_mut().cast();
    unsafe { st_op(1, &mut r, err) }
}

pub unsafe fn sift_r3_pf_meta_minor_try(
    rel: *mut c_void,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_r3_meta_resolve_minor(rel, out, err) }
}

pub unsafe fn sift_r3_pf_part_write_cost_try(
    rel: *mut c_void,
    pages: u64,
    ninline: u32,
    out: *mut u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let listed = pages.saturating_sub(u64::from(ninline));
    let total = 1 + pages + listed.div_ceil(SIFT_EXTLIST_CAP);
    unsafe { *out = sift_maint_page_write_cost(rel, total) };
    SiftStatus::Ok
}

pub unsafe fn sift_r3_pf_admission_accept_try(
    rel: *mut c_void,
    adm: *const CPartAdmission,
    bytes: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 2;
    r.p[0] = rel;
    r.p[1] = adm.cast_mut().cast();
    r.u64s[0] = bytes;
    let st = unsafe { st_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.i32s[1] != 0 };
    }
    st
}

pub unsafe fn sift_r3_pf_manifest_new_gen_try(
    rel: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(new_gen_inner(rel, 1), err) };
    if let Some(g) = v {
        unsafe { *out = g };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pf_part_alloc_try(
    rel: *mut c_void,
    bulk_tail: bool,
    npages: u64,
    chunk: u64,
    ext: *mut CExtent,
    next_out: *mut c_int,
    taken_out: *mut c_int,
    pre_ext_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut remaining = npages;
        let mut next: c_int = 0;
        while remaining > 0 && unsafe { sift_part_preferred_of(rel) } {
            let mut want = remaining;
            let got = unsafe {
                sift_part_take_preferred(
                    rel,
                    &mut want,
                    chunk as u64,
                    ext.add(next as usize).cast(),
                )
            };
            next += got;
            unsafe {
                *taken_out = next;
                *next_out = next;
            }
            remaining = want;
        }
        let mut elig = false;
        if remaining > 0 && next == 0 && bulk_tail {
            let mut er = SiftF2StorReq::default();
            er.i32s[0] = 4;
            er.p[0] = rel;
            unsafe { st_op_res(4, &mut er)? };
            elig = er.i32s[1] != 0;
        }
        unsafe { *pre_ext_out = elig };
        while remaining > 0 && unsafe { *pre_ext_out } {
            let want = remaining.min(chunk) as u32;
            let mut tr = SiftF2StorReq::default();
            tr.i32s[0] = 5;
            tr.p[0] = rel;
            tr.p[1] = unsafe { ext.add(next as usize).cast() };
            tr.u32s[0] = want;
            unsafe { st_op_res(4, &mut tr)? };
            let ok = tr.i32s[1] != 0;
            unsafe { *pre_ext_out = ok };
            if ok {
                next += 1;
                unsafe { *next_out = next };
                remaining -= u64::from(want);
            }
        }
        if remaining > 0 {
            unsafe {
                alloc_stream_into_inner(
                    rel,
                    remaining,
                    chunk as u32,
                    ext.cast(),
                    (npages + 1) as c_int,
                    next_out,
                )?;
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_pf_preagg_cell_counts_try(
    hdr_ver: u16,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 3;
    r.u32s[0] = u32::from(hdr_ver);
    r.p[0] = secs.cast();
    r.p[1] = nsec.cast();
    unsafe { st_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_pf_fsm_alloc_meta_try(
    rel: *mut c_void,
    guard: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !guard.is_null() {
        return unsafe { sift_rs_uncommitted_guard_alloc_meta(guard.cast(), rel, out, err) };
    }
    let (v, st) = unsafe { res_to_status(alloc_meta_page_top_inner(rel), err) };
    if let Some(blk) = v {
        unsafe { *out = blk };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pf_abandon_quiet(
    rel: *mut c_void,
    part_gen: u64,
    part_id: u32,
    ext: *const CExtent,
    n: c_int,
    extlist: u32,
    nlisted: c_int,
    hdr_blk: u32,
    note_orphans: bool,
) {
    let mut loc = CRelFileLocator {
        spc_oid: 0,
        db_oid: 0,
        rel_number: 0,
    };
    unsafe { sift_f2d_rel_locator(rel, &mut loc) };
    if extlist == INVALID_BLOCK_NUMBER {
        unsafe { sift_fsm_release_quiet(rel, ext.cast(), n, 0) };
        if hdr_blk != INVALID_BLOCK_NUMBER {
            unsafe { sift_fsm_release_blocks_quiet(rel, &hdr_blk, 1) };
        }
    } else {
        let mut pages: *mut u32 = ptr::null_mut();
        let mut npages: c_int = 0;
        let mut eb = SiftErrBuf::zeroed();
        let mut exts_unused: *mut CExtent = ptr::null_mut();
        let st = unsafe {
            sift_rs_extlist_read(
                rel,
                extlist,
                part_gen,
                part_id,
                nlisted,
                &mut pages,
                &mut npages,
                (&raw mut exts_unused).cast(),
                &mut eb,
            )
        };
        if st == SiftStatus::Ok {
            let mut back: Vec<CExtent> =
                unsafe { core::slice::from_raw_parts(ext, n.max(0) as usize) }.to_vec();
            let pg_sl = if pages.is_null() {
                &[]
            } else {
                unsafe { core::slice::from_raw_parts(pages, npages.max(0) as usize) }
            };
            back.extend(pg_sl.iter().map(|&start| CExtent { start, nblocks: 1 }));
            if hdr_blk != INVALID_BLOCK_NUMBER {
                back.push(CExtent {
                    start: hdr_blk,
                    nblocks: 1,
                });
            }
            if !back.is_empty() {
                unsafe {
                    sift_fsm_release_quiet(rel, back.as_ptr().cast(), back.len() as c_int, 0)
                };
            }
            if !pages.is_null() {
                unsafe { sift_host_free(pages.cast()) };
            }
            if !exts_unused.is_null() {
                unsafe { sift_host_free(exts_unused.cast()) };
            }
        } else {
            unsafe { sift_fsm_note_orphans((&raw const loc).cast()) };
        }
    }
    if note_orphans {
        unsafe { sift_fsm_note_orphans((&raw const loc).cast()) };
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pf_bulk_open_try(
    rel: *mut c_void,
    ext: *const CExtent,
    next: c_int,
    pre_ext: bool,
    bulk_tail: bool,
    bw_out: *mut *mut c_void,
    run_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *bw_out = ptr::null_mut();
        *run_out = ptr::null_mut();
    }
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = next;
    r.i32s[2] = i32::from(pre_ext);
    r.i32s[3] = i32::from(bulk_tail);
    r.p[0] = rel;
    r.p[1] = ext.cast_mut().cast();
    let st = unsafe { st_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *bw_out = r.p[2];
            *run_out = r.p[3];
        }
    }
    st
}

pub unsafe fn sift_r3_pf_bulk_page_try(
    bw: *mut c_void,
    run: *mut c_void,
    blk: u32,
    fresh_out: *mut bool,
    page_out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 7;
    r.u32s[0] = blk;
    r.p[0] = bw;
    r.p[1] = run;
    let st = unsafe { st_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *fresh_out = r.i32s[1] != 0;
            *page_out = r.p[2].cast();
        }
    }
    st
}

pub unsafe fn sift_r3_pf_bulk_run_write_try(
    run: *mut c_void,
    blk: u32,
    page: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.u32s[0] = blk;
    r.p[0] = run;
    r.p[1] = page.cast();
    unsafe { st_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_pf_bulk_n(bw: *const c_void) -> c_int {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = 5;
    r.p[0] = bw.cast_mut();
    unsafe { st_fast(2, &mut r) };
    r.u64s[0] as c_int
}

pub unsafe fn sift_r3_pf_bulk_finish_try(
    bw: *mut c_void,
    run: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 9;
    r.p[0] = bw;
    r.p[1] = run;
    unsafe { st_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_pf_bulk_abort(bw: *mut c_void, run: *mut c_void, holdoff: u32) {
    if !bw.is_null() {
        let mut r = SiftF2StorReq::default();
        r.i32s[0] = 8;
        r.i32s[1] = 3;
        r.u32s[0] = holdoff;
        r.p[0] = bw;
        unsafe {
            st_fast(2, &mut r);
            sift_host_free(bw);
        }
    }
    if !run.is_null() {
        let mut r = SiftF2StorReq::default();
        r.i32s[0] = 8;
        r.i32s[1] = 4;
        r.p[0] = run;
        unsafe { st_fast(2, &mut r) };
    }
}

pub unsafe fn sift_r3_pf_page_expect_try(
    rel: *mut c_void,
    page: *const c_char,
    blk: u32,
    ptype: u16,
    part_gen: u64,
    part_id: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 10;
    r.p[0] = rel;
    r.p[1] = page.cast_mut().cast();
    r.u32s[0] = blk;
    r.u32s[1] = u32::from(ptype);
    r.u32s[2] = part_id;
    r.u64s[0] = part_gen;
    unsafe { st_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_pf_tier_host_open_try(
    rel: *mut c_void,
    d: *const CPartDesc,
    img_out: *mut *mut c_char,
    len_out: *mut u32,
    remote_out: *mut *mut c_void,
    part_id_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 3;
    r.p[0] = rel;
    r.u64s[0] = unsafe { (*d).part_gen };
    let st = unsafe { st_op(5, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *img_out = r.p[1].cast();
            *len_out = r.u32s[0];
            *remote_out = r.p[2];
            *part_id_out = r.u32s[1];
        }
    }
    st
}

pub unsafe fn sift_r3_pf_write_moved_hdr_page_try(
    rel: *mut c_void,
    blk: u32,
    page: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 7;
    r.i32s[1] = 1;
    r.p[0] = rel;
    r.p[1] = page.cast_mut().cast();
    r.u32s[0] = blk;
    unsafe { st_op(1, &mut r, err) }
}

pub unsafe fn sift_r3_pf_buffile_write_try(
    bf: *mut c_void,
    src: *const c_void,
    len: usize,
    fileno: *mut c_int,
    off: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 11;
    r.p[0] = bf;
    r.p[1] = src.cast_mut();
    r.u64s[0] = len as u64;
    let st = unsafe { st_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *fileno = r.i32s[1];
            *off = r.i64s[0];
        }
    }
    st
}
