//! Pure-Rust L0 slab commit/append and href I/O + heap fetch PG leaf wrappers
//! replacing `src/host_pg/f2_l0_pg_href.c` and `src/host_pg/f2_l0_pg_slab.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_check_interrupts, sift_host_free, sift_host_limit_get};
use crate::f2_fsm_manifest_ffi::CSiftPartTailView;
use crate::f2_fsm_manifest_ffi::fsm_rt_release::release_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::{new_gen_inner, part_tail_commit_heads_inner};
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_write::commit_many_inner;
use crate::f2_part_l0_ffi::delvec_l0_wire::sift_l0_slab_sum_ok;
use crate::f2d_storage_ffi::abi::{CExtent, CPartDesc, CRelFileLocator};
use crate::f2d_storage_ffi::abi_structs::CSiftColSchema;
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_rel;
use crate::f2d_storage_ffi::l0_batch_codec_ffi::sift_l0_encode_batches;
use crate::f2d_storage_ffi::l0_gc_retire_ffi::sift_l0_gc_submit;
use crate::f2d_storage_ffi::stor_pg::{SiftF2StorReq, st_op_res, stor_globals, stor_rel_info};
use crate::guard::host_try;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_core_ffi::xid_cache::{CXidCache, sift_xid_cache_init, sift_xid_cache_status};
use crate::r3_f2_gp_ffi::bl_pg::{SiftF2BlReq, bl_dsm_fail, bl_fast, bl_op, bl_op_res};
use crate::r3_f2_gp_ffi::du_pg::{SiftF2DuReq, du_fast, unit_to_status};
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::{
    sift_r3_pf_page_data, sift_r3_pf_page_get_used, sift_r3_pf_page_init_part,
    sift_r3_pf_page_seal, sift_r3_pf_page_set_used,
};
use crate::r3_f2_gp_ffi::f2d_rust_hooks_c::sift_f2d_pdel_idx_has;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::hot::lock_range_impl;
use crate::r3_f2_gp_ffi::l0_ffi::href::{
    SIFT_L0_APPENDED, SIFT_L0_HEAPREF_HARD_PAGES, SIFT_L0_HEAPREF_HARD_ROWS,
    SIFT_L0_HEAPREF_MAX_PAGES, SIFT_L0_MICRO_MIN, SIFT_L0_MOVED, SIFT_L0_NO_ROOM,
    SIFT_L0_SLAB_FLUSH_ROWS, sift_l0_href_add, sift_l0_href_format, sift_l0_href_seal,
    sift_r3_l0_href_chain_append, sift_r3_l0_href_first, sift_r3_l0h_slab_is_href_try,
};
use crate::r3_f2_gp_ffi::l0_ffi::href_fetch::{
    CHrefHeap, CHrefTuple, CHrefVis, sift_href_prefilter, sift_href_sort_dedup,
    sift_href_unique_blocks, sift_r3_href_resolve,
};
use crate::r3_f2_gp_ffi::l0_ffi::shard_dir::{
    CL0PageIO, sift_l0_page_is_dir, sift_r3_l0_shard_apply,
};
use crate::r3_f2_gp_ffi::l0_ffi::slab::{sift_l0_slab_eff_limits, sift_r3_l0_slab_stamp};
use crate::r3_f2_gp_ffi::l0_ffi::{
    CL0Bounds, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED,
    SIFT_L0_SLAB_SHARD_DIR, SIFT_PT_L0_SLAB, SIZEOF_L0_SLAB_HDR, sift_l0_bounds_contains,
    sift_r3_l0_hot_is_dir_try,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{CCell, CRowBuf, sift_r3_rowbuf_add};
use crate::r3_f2_gp_ffi::uniq_ffi::{
    CChainStamp, CItemPointerData, CL0HeapRef, SIFT_L0_HEAPREF_CAP,
};
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf, scope_alloc};

const SIFT_L0_SLAB_ROOM: usize = 8112;

const SIFT_L0_FRESH_MAX: usize = 12;
const SIFT_PEND_DEL_SETTLED: u16 = 8;
const SIFT_PEND_DEL_WAITING: u16 = 32;
const SIFT_PEND_DEL_WAIT_SLAB: u16 = 128;
const SIFT_PEND_DEL_WAIT_INDEX: u32 = 64;
const RELKIND_INDEX: i32 = b'i' as i32;
const SNAPSHOT_MVCC: i32 = 0;
const SIFT_XSTAT_COMMITTED: c_int = 1;
const SIFT_XSTAT_ABORTED: c_int = 3;
const SIFT_H_ABORTED: c_int = 4;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CMetaNew {
    pub blk: u32,
    pub _pad: u32,
    pub gen_num: u64,
}

/// C-ABI mirror of `SiftXlog` from `src/core/xlog.h` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftXlog {
    pub index: *mut c_void,
    pub state: *mut c_void,
    pub n: c_int,
    pub buf: [c_int; 4],
    pub page: [*mut c_char; 4],
    pub full: [bool; 4],
}

const _: () = assert!(size_of::<CSiftXlog>() == 80);

/// C-ABI mirror of `SiftHrefIo` (632 bytes).
#[repr(C)]
pub struct CHrefIo {
    pub rel: *mut c_void,
    pub part_id: u32,
    pub _pad0: u32,
    pub x: CSiftXlog,
    pub rd: c_int,
    pub _pad1: u32,
    pub fresh: [CMetaNew; SIFT_L0_FRESH_MAX],
    pub nfresh: c_int,
    pub _pad2: u32,
    pub spare: [CMetaNew; SIFT_L0_FRESH_MAX],
    pub nspare: c_int,
    pub bare: [u32; SIFT_L0_FRESH_MAX],
    pub nbare: c_int,
    pub io: CL0PageIO,
}

impl CHrefIo {
    pub fn zeroed() -> Self {
        unsafe { core::mem::zeroed() }
    }
}

const _: () = assert!(size_of::<CHrefIo>() == 632);

/* ---- Rust SiftL0PageIO vtable for SiftHrefIo ---- */

unsafe fn bl_buf_blkno(buf: c_int) -> u32 {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 16;
    r.i32s[2] = buf;
    unsafe { bl_fast(2, &mut r) };
    r.u32s[0]
}

pub(super) unsafe fn bl_unlock_rel_buf(buf: c_int) {
    unsafe { crate::r3_f2_gp_ffi::du_pg::unlock_release_buf(buf) };
}

unsafe fn fresh_idx(h: &CHrefIo, blk: u32) -> usize {
    for i in 0..h.nfresh as usize {
        if h.fresh[i].blk == blk {
            return i;
        }
    }
    panic!("a page of the references was formatted that its writer did not take");
}

unsafe extern "C" fn rs_href_alloc(ctx: *mut c_void) -> u32 {
    let h = unsafe { &mut *ctx.cast::<CHrefIo>() };
    let res = unsafe {
        crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::meta_new_inner(h.rel, ptr::null_mut())
    };
    let m = match res {
        Ok(m) => m,
        Err(e) => {
            unsafe {
                crate::r3_f2_pc_ffi::pg_rs_call(h.rel, |eb| unit_to_status(Err(e.clone()), eb))
            };
            unreachable!()
        }
    };
    let idx = h.nfresh as usize;
    h.fresh[idx] = CMetaNew {
        blk: m.blk,
        _pad: 0,
        gen_num: m.gen_id,
    };
    h.nfresh += 1;
    m.blk
}

unsafe extern "C" fn rs_href_alloc_pooled(ctx: *mut c_void, blks: *mut u32, n: c_int) -> bool {
    let h = unsafe { &mut *ctx.cast::<CHrefIo>() };
    if h.nspare >= n {
        for i in 0..n as usize {
            h.nspare -= 1;
            let f = h.spare[h.nspare as usize];
            h.fresh[h.nfresh as usize] = f;
            h.nfresh += 1;
            unsafe { *blks.add(i) = f.blk };
        }
        return true;
    }
    if (h.nbare + n) as usize > SIFT_L0_FRESH_MAX {
        return false;
    }
    let mut r1 = crate::r3_f2_gp_ffi::bl_pg::bl_req(0, 9, h.rel, blks.cast());
    r1.i32s[2] = n;
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(h.rel, |eb| bl_op(5, &mut r1, eb)) };
    if r1.i32s[3] == 0 {
        return false;
    }
    unsafe {
        ptr::copy_nonoverlapping(blks, h.bare.as_mut_ptr().add(h.nbare as usize), n as usize);
    }
    h.nbare += n;
    let mut r2 = crate::r3_f2_gp_ffi::bl_pg::bl_req(0, 10, h.rel, blks.cast());
    r2.i32s[2] = n;
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(h.rel, |eb| bl_op(5, &mut r2, eb)) };
    if r2.i32s[3] == 0 {
        return false;
    }
    h.nbare -= n;
    let gen0 = r2.u64s[0];
    for i in 0..n as usize {
        h.fresh[h.nfresh as usize] = CMetaNew {
            blk: unsafe { *blks.add(i) },
            _pad: 0,
            gen_num: gen0 + (i as u64),
        };
        h.nfresh += 1;
    }
    true
}

unsafe extern "C" fn rs_href_release(ctx: *mut c_void, blocks: *const u32, n: c_int) {
    let h = unsafe { &*ctx.cast::<CHrefIo>() };
    let mut exts = Vec::with_capacity(n.max(0) as usize);
    for i in 0..n.max(0) as usize {
        exts.push(sift_abi::ffi::CSiftExtent {
            start: unsafe { *blocks.add(i) },
            nblocks: 1,
        });
    }
    let fxid = unsafe { sift_r3_l0h_next_fxid() };
    let res = release_inner(h.rel, &exts, fxid);
    drop(exts);
    if let Err(e) = res {
        unsafe {
            crate::r3_f2_pc_ffi::pg_rs_call(h.rel, |eb| unit_to_status(Err(e.clone()), eb));
        }
    }
}

unsafe extern "C" fn rs_href_begin(ctx: *mut c_void) {
    let h = unsafe { &mut *ctx.cast::<CHrefIo>() };
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 3;
    r.i32s[2] = 0;
    r.p[0] = h.rel;
    r.p[1] = (&raw mut h.x).cast();
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(h.rel, |eb| bl_op(5, &mut r, eb)) };
}

unsafe extern "C" fn rs_href_abort(ctx: *mut c_void) {
    let h = unsafe { &mut *ctx.cast::<CHrefIo>() };
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 8;
    r.p[0] = (&raw mut h.x).cast();
    unsafe { bl_fast(2, &mut r) };
}

unsafe extern "C" fn rs_href_page(
    ctx: *mut c_void,
    blk: u32,
    ptype: u16,
    full: bool,
) -> *mut c_char {
    let h = unsafe { &mut *ctx.cast::<CHrefIo>() };
    let xn = h.x.n.max(0) as usize;
    for i in 0..xn {
        if unsafe { bl_buf_blkno(h.x.buf[i]) } == blk {
            return h.x.page[i];
        }
    }
    let mut br = SiftF2BlReq::default();
    br.i32s[0] = 1;
    br.i32s[1] = 2;
    br.i32s[2] = if full { 0 } else { 2 };
    br.i32s[3] = i32::from(!full);
    br.u32s[0] = blk;
    br.u32s[1] = h.part_id;
    br.u32s[2] = u32::from(ptype);
    br.p[0] = h.rel;
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(h.rel, |eb| bl_op(5, &mut br, eb)) };
    let mut xr = SiftF2BlReq::default();
    xr.i32s[0] = 1;
    xr.i32s[1] = 3;
    xr.i32s[2] = 1;
    xr.i32s[3] = br.i32s[4];
    xr.i32s[4] = i32::from(full);
    xr.p[0] = h.rel;
    xr.p[1] = (&raw mut h.x).cast();
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(h.rel, |eb| bl_op(5, &mut xr, eb)) };
    let pg = xr.p[2].cast::<c_char>();
    if full {
        let idx = unsafe { fresh_idx(h, blk) };
        unsafe { sift_r3_pf_page_init_part(pg, ptype, h.fresh[idx].gen_num, h.part_id) };
    }
    pg
}

unsafe extern "C" fn rs_href_done(ctx: *mut c_void) {
    let h = unsafe { &mut *ctx.cast::<CHrefIo>() };
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 3;
    r.i32s[2] = 3;
    r.p[0] = h.rel;
    r.p[1] = (&raw mut h.x).cast();
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(h.rel, |eb| bl_op(5, &mut r, eb)) };
    let xn = h.x.n.max(0) as usize;
    for i in 0..xn {
        if h.x.full[i] {
            let blk = unsafe { bl_buf_blkno(h.x.buf[i]) };
            let at = unsafe { fresh_idx(h, blk) };
            h.nfresh -= 1;
            h.fresh[at] = h.fresh[h.nfresh as usize];
        }
    }
    let mut r2 = SiftF2BlReq::default();
    r2.i32s[0] = 1;
    r2.i32s[1] = 3;
    r2.i32s[2] = 4;
    r2.p[0] = h.rel;
    r2.p[1] = (&raw mut h.x).cast();
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(h.rel, |eb| bl_op(5, &mut r2, eb)) };
}

unsafe extern "C" fn rs_href_rdlock(ctx: *mut c_void, blk: u32, ptype: u16) -> *const c_char {
    let h = unsafe { &mut *ctx.cast::<CHrefIo>() };
    let mut br = SiftF2BlReq::default();
    br.i32s[0] = 1;
    br.i32s[1] = 2;
    br.i32s[2] = 1;
    br.i32s[3] = 0;
    br.u32s[0] = blk;
    br.u32s[1] = h.part_id;
    br.u32s[2] = u32::from(ptype);
    br.p[0] = h.rel;
    let ho = unsafe { stor_globals().u32s[2] };
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(h.rel, |eb| bl_op(5, &mut br, eb)) };
    let buf = br.i32s[4];
    let pg = br.p[1].cast::<c_char>();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_expect_try(
            h.rel, pg, blk, ptype, 0, h.part_id, &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        let mut z = [0u8; 80];
        let mut cr = SiftF2BlReq::default();
        cr.i32s[0] = 2;
        cr.i32s[1] = 7;
        cr.p[0] = z.as_mut_ptr().cast();
        cr.u32s[0] = ho;
        cr.i32s[2] = buf;
        unsafe { bl_fast(2, &mut cr) };
        let e = err_from_buf(st, &eb);
        unsafe { crate::r3_f2_pc_ffi::pg_rs_call(h.rel, |e2| unit_to_status(Err(e.clone()), e2)) };
    }
    h.rd = buf;
    pg
}

unsafe extern "C" fn rs_href_rdunlock(ctx: *mut c_void, _blk: u32) {
    let h = unsafe { &mut *ctx.cast::<CHrefIo>() };
    unsafe { bl_unlock_rel_buf(h.rd) };
    h.rd = 0;
}

pub unsafe fn sift_r3_l0h_href_io_init(h_raw: *mut c_void, rel: *mut c_void, part_id: u32) {
    let h = unsafe { &mut *h_raw.cast::<CHrefIo>() };
    *h = CHrefIo::zeroed();
    h.rel = rel;
    h.part_id = part_id;
    h.rd = 0;
    h.io = CL0PageIO {
        ctx: h_raw,
        alloc: Some(rs_href_alloc),
        alloc_pooled: Some(rs_href_alloc_pooled),
        release: Some(rs_href_release),
        record_begin: Some(rs_href_begin),
        record_page: Some(rs_href_page),
        record_done: Some(rs_href_done),
        record_abort: Some(rs_href_abort),
        read_lock: Some(rs_href_rdlock),
        read_unlock: Some(rs_href_rdunlock),
    };
}

pub unsafe fn sift_r3_l0h_rel_has_index(rel: *mut c_void) -> bool {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 15;
    r.p[0] = rel;
    unsafe { bl_fast(2, &mut r) };
    r.i32s[2] != 0
}

pub unsafe fn sift_r3_l0h_request_flush_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    wake_backoff: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 5;
    r.i32s[2] = i32::from(wake_backoff);
    r.p[0] = rel;
    r.u64s[0] = part_id;
    r.p[1] = key_lo.cast_mut().cast();
    unsafe { bl_op(5, &mut r, err) }
}

pub unsafe fn sift_r3_l0h_vis_xid_status_try(
    vis: *const CHrefVis,
    xid: u32,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 1;
    r.p[0] = vis.cast_mut().cast();
    r.u32s[0] = xid;
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.i32s[2] };
    }
    st
}

pub unsafe fn sift_r3_l0h_vis_pend_del_try(
    vis: *const CHrefVis,
    href: *const CL0HeapRef,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 2;
    r.p[0] = vis.cast_mut().cast();
    r.p[1] = href.cast_mut().cast();
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.i32s[2] != 0 };
    }
    st
}

pub unsafe fn sift_r3_l0h_heap_fetch_try(
    heap: *const CHrefHeap,
    href: *const CL0HeapRef,
    out: *mut CHrefTuple,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r =
        crate::r3_f2_gp_ffi::bl_pg::bl_req(4, 3, heap.cast_mut().cast(), href.cast_mut().cast());
    r.p[2] = out.cast();
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = r.i32s[2] != 0 };
    }
    st
}

pub unsafe fn sift_r3_l0h_heap_hit_try(
    heap: *const CHrefHeap,
    href: *const CL0HeapRef,
    xmin: u32,
    cmin: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 4;
    r.p[0] = heap.cast_mut().cast();
    r.p[1] = href.cast_mut().cast();
    r.u32s[0] = xmin;
    r.u32s[1] = cmin;
    unsafe { bl_op(4, &mut r, err) }
}

unsafe extern "C" {
    fn sift_r3_host_read_next_fxid() -> u64;
}

pub unsafe fn sift_r3_l0h_next_fxid() -> u64 {
    unsafe { sift_r3_host_read_next_fxid() }
}

pub unsafe fn sift_r3_l0h_xid_fxid_at(next: u64, xid: u32) -> u64 {
    if xid < 3 {
        return 2;
    }
    let next_xid = next as u32;
    let mut epoch = next >> 32;
    let precedes_or_eq = (xid.wrapping_sub(next_xid) as i32) <= 0;
    if precedes_or_eq {
        if xid > next_xid {
            epoch = epoch.wrapping_sub(1);
        }
    } else if xid < next_xid {
        epoch = epoch.wrapping_add(1);
    }
    (epoch << 32) | u64::from(xid)
}

pub unsafe fn sift_r3_l0h_io_alloc_try(
    io: *const CL0PageIO,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 6;
    r.p[0] = io.cast_mut().cast();
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.u32s[0] };
    }
    st
}

pub unsafe fn sift_r3_l0h_io_rec_begin_try(
    io: *const CL0PageIO,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 8;
    r.p[0] = io.cast_mut().cast();
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0h_io_rec_page_try(
    io: *const CL0PageIO,
    blk: u32,
    ptype: u16,
    full: bool,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(4, 9, io.cast_mut().cast(), ptr::null_mut());
    r.i32s[2] = i32::from(full);
    r.u32s[0] = blk;
    r.u32s[1] = u32::from(ptype);
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[1].cast() };
    }
    st
}

pub unsafe fn sift_r3_l0h_io_rec_done_try(
    io: *const CL0PageIO,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 10;
    r.p[0] = io.cast_mut().cast();
    unsafe { bl_op(4, &mut r, err) }
}

pub unsafe fn sift_r3_l0h_io_rdlock_try(
    io: *const CL0PageIO,
    blk: u32,
    ptype: u16,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 12;
    r.u32s[0] = blk;
    r.u32s[1] = u32::from(ptype);
    r.p[0] = io.cast_mut().cast();
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[1].cast() };
    }
    st
}

pub unsafe fn sift_r3_l0h_io_rdunlock(io: *const CL0PageIO, blk: u32) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 4;
    r.p[0] = io.cast_mut().cast();
    r.u32s[0] = blk;
    unsafe { bl_fast(2, &mut r) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0h_gc_submit_href_try(
    gc: *mut c_void,
    ctx: *const c_void,
    loc: *const CRelFileLocator,
    part_id: u64,
    shard_id: u16,
    anchor: u32,
    refs: *const CL0HeapRef,
    bytes: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = err;
    #[repr(C)]
    struct GcReq {
        locator: CRelFileLocator,
        _p0: u32,
        part_id: u64,
        shard_id: u16,
        _p1: u16,
        expect_slab_blk: u32,
        expect_pd_blk: u32,
        _p2: u32,
        rec: *const c_void,
        rec_bytes: u32,
        _p3: [u32; 5],
    }
    let req = GcReq {
        locator: unsafe { *loc },
        _p0: 0,
        part_id,
        shard_id,
        _p1: 0,
        expect_slab_blk: anchor,
        expect_pd_blk: INVALID_BLOCK_NUMBER,
        _p2: 0,
        rec: refs.cast(),
        rec_bytes: bytes,
        _p3: [0; 5],
    };
    unsafe extern "C" fn apply_cb(c: *mut c_void, items: *const *mut c_void, n: u32) {
        unsafe {
            crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
                sift_r3_l0_shard_apply(c, items, n, eb)
            });
        }
    }
    let rv = unsafe {
        sift_l0_gc_submit(
            gc,
            (&raw const req).cast(),
            apply_cb as *const c_void,
            ctx.cast_mut(),
        )
    };
    unsafe { *out = rv };
    SiftStatus::Ok
}
