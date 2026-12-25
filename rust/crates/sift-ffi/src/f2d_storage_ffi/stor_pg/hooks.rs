//! Pure-Rust host leaf wrappers replacing `src/host_pg/f2_storage_pg_hooks.c`
//! and `src/host_pg/f2_storage_pg_xform.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLT_NUMERIC};
use sift_abi::pg::{INVALID_BLOCK_NUMBER, JSONBOID, NUMERICOID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::fsm_rt_release::release_inner;
use crate::f2_fsm_manifest_ffi::mf_io::CSiftStructRead;
use crate::f2_fsm_manifest_ffi::mf_rt_read::{struct_read_end_inner, struct_read_push_inner};
use crate::f2_fsm_manifest_ffi::mf_state::sift_mf_blk_add;
use crate::f2d_storage_ffi::abi::{CColDef, CExtent, CRelFileLocator};
use crate::f2d_storage_ffi::abi_structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2d_storage_ffi::f2_meta_plan_ffi::sift_col_meta_plan_put_page;
use crate::f2d_storage_ffi::f2_root_rel_ffi::meta::sift_col_meta_upgrade_minor;
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_row;
use crate::f2d_storage_ffi::part_preferred_ffi::sift_part_take_preferred_page;
use crate::f2d_storage_ffi::stor_pg::{
    SiftF2StorReq, st_fast, st_op, st_op_res, stor_globals, stor_mcxt_alloc_zero, stor_rel_att,
    stor_rel_info,
};
use crate::r3_f2_fm_ffi::col_delta_diff::{
    CSiftF2AttDesc, CSiftF2DiffResult, sift_f2_att_diff, sift_f2_pred_move,
    sift_rs_diff_finish_shred,
};
use crate::r3_f2_gp_ffi::du_pg::{buf_page_and_blk, res_to_status, reset_mcxt, unit_to_status};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::uniq_ffi::api::sift_uniq_shm_reserve;
use crate::r3_f2_gp_ffi::uniq_ffi::shm::sift_uniq_key_begin;
use crate::r3_f2_gp_ffi::uniq_ffi::unique::sift_f2_unique_key_exact;
use crate::r3_f2_gp_ffi::uniq_ffi::{CItemPointerData, CUniqKey};

const INDEX_MAX_KEYS: usize = 32;
const RELKIND_INDEX: i32 = b'i' as i32;
const SIFT_PRED_BOTH: c_int = 3;
const SIFT_CACHE_CLS_ZONE: c_int = 2;
const SIFT_L0_GC_SHARD_MASK: u32 = 255;

/* ---- Core f2d hooks (f2_storage_pg_hooks.c) ---- */

pub unsafe fn sift_f2d_alloc_huge(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = i32::from(zero);
    r.p[0] = cx.cast();
    r.u64s[0] = bytes as u64;
    if unsafe { st_op(1, &mut r, err) } == SiftStatus::Ok {
        r.p[1]
    } else {
        ptr::null_mut()
    }
}

pub unsafe fn sift_f2d_repalloc_huge(
    p: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 1;
    r.p[0] = p;
    r.u64s[0] = bytes as u64;
    if unsafe { st_op(1, &mut r, err) } == SiftStatus::Ok {
        r.p[1]
    } else {
        ptr::null_mut()
    }
}

pub unsafe fn sift_f2d_top_xact_mcxt() -> *mut HostMemCtx {
    unsafe { stor_globals().p[0].cast() }
}

pub unsafe fn sift_f2d_mcxt_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 0;
    r.p[0] = parent.cast();
    r.p[1] = name.cast_mut().cast();
    if unsafe { st_op(1, &mut r, err) } == SiftStatus::Ok {
        r.p[2].cast()
    } else {
        ptr::null_mut()
    }
}

pub unsafe fn sift_f2d_pglz_compress(src: *const c_char, slen: i32, dst: *mut c_char) -> i32 {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = slen;
    r.p[0] = src.cast_mut().cast();
    r.p[1] = dst.cast();
    unsafe { st_fast(1, &mut r) };
    r.i32s[1]
}

pub unsafe fn sift_f2d_pglz_decompress(
    src: *const c_char,
    slen: i32,
    dst: *mut c_char,
    rawsize: i32,
) -> i32 {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = slen;
    r.i32s[2] = rawsize;
    r.p[0] = src.cast_mut().cast();
    r.p[1] = dst.cast();
    unsafe { st_fast(1, &mut r) };
    r.i32s[1]
}

pub unsafe fn sift_f2d_rel_locator(rel: *mut c_void, out: *mut CRelFileLocator) {
    let _ = unsafe { stor_rel_info(rel, out.cast()) };
}

pub unsafe fn sift_f2d_rel_nblocks(rel: *mut c_void) -> u32 {
    unsafe { stor_rel_info(rel, ptr::null_mut()).u32s[0] }
}

pub unsafe fn sift_f2d_snap_info(snap: *const c_void, snap_type: *mut c_int, xmin: *mut u32) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 4;
    r.p[0] = snap.cast_mut();
    unsafe { st_fast(1, &mut r) };
    unsafe {
        *snap_type = r.i32s[1];
        *xmin = r.u32s[0];
    }
}

pub unsafe fn sift_f2d_register_preferred_cbs(
    xact_cb: extern "C" fn(),
    subxact_cb: extern "C" fn(),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 5;
    r.p[0] = xact_cb as *mut c_void;
    r.p[1] = subxact_cb as *mut c_void;
    unsafe { st_op(1, &mut r, err) }
}

pub unsafe fn sift_f2d_xlog_write_packed_try(
    rel: *mut c_void,
    page_img: *const u8,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = 0;
    r.p[0] = rel;
    r.p[1] = page_img.cast_mut().cast();
    let st = unsafe { st_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *blk_out = r.u32s[0] };
    }
    st
}

pub unsafe fn sift_f2d_fsm_release_try(
    rel: *mut c_void,
    exts: *const CExtent,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if n <= 0 || exts.is_null() {
        return SiftStatus::Ok;
    }
    let slice = unsafe {
        core::slice::from_raw_parts(
            exts.cast::<crate::f2_fsm_manifest_ffi::CSiftExtent>(),
            n as usize,
        )
    };
    unsafe { unit_to_status(release_inner(rel, slice, 0), err) }
}

pub unsafe fn sift_f2d_meta_upgrade_minor_try(
    rel: *mut c_void,
    minor: u16,
    bits: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe {
        crate::f2d_storage_ffi::f2_root_rel_ffi::meta::upgrade_minor_inner(rel, minor, bits)
    };
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_f2d_format_version() -> c_int {
    unsafe { crate::f2d_storage_ffi::stor_pg::stor_sift_globals().i32s[0] }
}

pub unsafe fn sift_f2d_pred_i64_set_try(
    ps: *mut c_void,
    pred: *const c_void,
    out_ptr: *mut *const i64,
    out_n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_ptr = ptr::null();
        *out_n = 0;
    }
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.p[0] = ps;
    r.p[1] = pred.cast_mut();
    let st = unsafe { st_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_ptr = r.p[2].cast();
            *out_n = r.u32s[0];
        }
    }
    st
}

pub unsafe fn sift_f2d_cache_stats_zone(hit: bool) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = 11;
    r.i32s[2] = SIFT_CACHE_CLS_ZONE;
    r.i32s[3] = i32::from(hit);
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_f2d_range_zone_read_try(
    rel: *mut c_void,
    part: *const c_void,
    n_out: *mut c_int,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *n_out = 0;
        *out_ptr = ptr::null_mut();
    }
    let mut r = crate::f2d_storage_ffi::stor_pg::st_req(7, 0, rel, part.cast_mut());
    let st = unsafe { st_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *n_out = r.i32s[1];
            *out_ptr = r.p[2];
        }
    }
    st
}

pub unsafe fn sift_f2d_dyn_deserialize_in_try(
    cx: *mut HostMemCtx,
    buf: *const c_void,
    len: u64,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_ptr = ptr::null_mut() };
    let old = unsafe { sift_r3_mcxt_current() };
    unsafe { sift_r3_mcxt_switch(cx.cast()) };
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 12;
    r.i32s[1] = 1;
    r.p[0] = buf.cast_mut();
    r.u64s[0] = len;
    let st = unsafe { st_op(4, &mut r, err) };
    unsafe { sift_r3_mcxt_switch(old) };
    if st == SiftStatus::Ok {
        unsafe { *out_ptr = r.p[1] };
    }
    st
}

pub unsafe fn sift_f2d_xid_snapshot_sees(
    snap: *const c_void,
    xid: u32,
    cid: u32,
    is_ins: bool,
) -> bool {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 2;
    r.i32s[2] = i32::from(is_ins);
    r.p[0] = snap.cast_mut();
    r.u32s[0] = xid;
    r.u32s[1] = cid;
    unsafe { st_fast(1, &mut r) };
    r.i32s[1] != 0
}

pub unsafe fn sift_f2d_xid_visible_cached(
    cache: *mut c_void,
    xid: u32,
    cid: u32,
    is_ins: bool,
) -> bool {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 3;
    r.i32s[2] = i32::from(is_ins);
    r.p[0] = cache;
    r.u32s[0] = xid;
    r.u32s[1] = cid;
    unsafe { st_fast(1, &mut r) };
    r.i32s[1] != 0
}

pub unsafe fn sift_f2d_prefetch_blocks_try(
    rel: *mut c_void,
    blks: *const u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.p[0] = rel;
    r.p[1] = blks.cast_mut().cast();
    r.u32s[0] = n;
    unsafe { st_op(1, &mut r, err) }
}

pub unsafe fn sift_f2d_mf_alloc_meta_try(
    rel: *mut c_void,
    created: *mut c_void,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<u32, SiftError> {
        let mut blk: u32 = INVALID_BLOCK_NUMBER;
        if !unsafe { sift_part_take_preferred_page(rel, &mut blk) } {
            blk = crate::f2_fsm_manifest_ffi::fsm_rt_release::alloc_meta_page_top_inner(rel)?;
        }
        unsafe { sift_mf_blk_add(created.cast(), blk) };
        Ok(blk)
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(b) = v {
        unsafe { *blk_out = b };
    }
    st
}

pub unsafe fn sift_f2d_mf_write_image_try(
    rel: *mut c_void,
    blk: u32,
    image: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 7;
    r.i32s[1] = 0;
    r.p[0] = rel;
    r.p[1] = image.cast_mut().cast();
    r.u32s[0] = blk;
    unsafe { st_op(1, &mut r, err) }
}

pub unsafe fn sift_f2d_inval_and_cid(inval_out: *mut u64, cid_out: *mut u32) {
    let g = unsafe { stor_globals() };
    unsafe {
        *inval_out = g.u64s[0];
        *cid_out = g.u32s[0];
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2d_meta_read_tail_inline_uncached_try(
    rel: *mut c_void,
    inline_entries: *mut *mut c_void,
    n: *mut c_int,
    tail_buf: *mut u8,
    tail_cap: usize,
    tail_len_out: *mut usize,
    meta_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut read = unsafe { core::mem::zeroed::<CSiftStructRead>() };
        struct_read_push_inner(rel, &mut read, true)?;
        struct EndG(*mut CSiftStructRead);
        impl Drop for EndG {
            fn drop(&mut self) {
                let _ = struct_read_end_inner(unsafe { &mut *self.0 });
            }
        }
        let _eg = EndG(&mut read);
        let (pg, _) = unsafe { buf_page_and_blk(read.meta) };
        let meta_ptr = unsafe { pg.add(24) };
        let m = unsafe { &*meta_ptr.cast::<sift_f2_manifest::wire::SiftColMetaPageData>() };
        let base_end = size_of::<sift_f2_manifest::wire::SiftColMetaPageData>()
            + if (m.common.compat_flags & sift_f2_wire::caps::SIFT_COMPAT_PACK_OWNERS) != 0 {
                16
            } else {
                0
            }
            + (m.inline_len as usize);
        let struct_size =
            u32::from_ne_bytes(unsafe { *(meta_ptr.add(20).cast::<[u8; 4]>()) }) as usize;
        if !inline_entries.is_null() && !n.is_null() {
            let mut cr = SiftF2StorReq::default();
            cr.i32s[0] = 9;
            cr.p[0] = pg.cast();
            cr.p[1] = inline_entries.cast();
            cr.p[2] = n.cast();
            unsafe { st_op_res(1, &mut cr)? };
        }
        let mut tlen: usize = 0;
        if !tail_buf.is_null() && struct_size > base_end {
            let avail = struct_size - base_end;
            if avail <= tail_cap {
                unsafe { ptr::copy_nonoverlapping(meta_ptr.add(base_end), tail_buf, avail) };
                tlen = avail;
            }
        }
        let mut loc = CRelFileLocator {
            spc_oid: 0,
            db_oid: 0,
            rel_number: 0,
        };
        unsafe { sift_f2d_rel_locator(rel, &mut loc) };
        unsafe { sift_col_meta_plan_put_page((&raw const loc).cast(), pg.cast()) };
        if !tail_len_out.is_null() {
            unsafe { *tail_len_out = tlen };
        }
        // SiftColMetaPageData is 384 bytes
        unsafe { ptr::copy_nonoverlapping(meta_ptr, meta_out, 384) };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

/* ---- vac_sparse & col_delta/diff ---- */

pub unsafe fn sift_r3_vac_scan_block_cb_try(
    callback: *const c_void,
    callback_state: *mut c_void,
    blk: u32,
    out_tids: *mut u64,
    max_out: c_int,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r =
        crate::f2d_storage_ffi::stor_pg::st_req(0, max_out, callback.cast_mut(), callback_state);
    r.u32s[0] = blk;
    r.p[2] = out_tids.cast();
    let st = unsafe { st_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_n = r.i32s[2] };
    }
    st
}

pub unsafe fn sift_r3_vac_record_tid_try(
    record: *const c_void,
    arg: *mut c_void,
    tid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 1;
    r.p[0] = record.cast_mut();
    r.p[1] = arg;
    r.u64s[0] = tid;
    unsafe { st_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_diff_varlena_fast_equal(a: usize, b: usize) -> bool {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.u64s[0] = a as u64;
    r.u64s[1] = b as u64;
    unsafe { st_fast(1, &mut r) };
    r.i32s[1] != 0
}

#[repr(C)]
struct CDiffEnv {
    range: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    f: *mut CSiftF2Rel,
    direct: bool,
    info: *mut c_void,
    estate: *mut c_void,
    slot: *mut c_void,
    pred: *mut c_void,
    cx: *mut c_void,
}

unsafe fn diff_shred(
    env: &CDiffEnv,
    rowcxt: *mut c_void,
    t: *const c_void,
    v: *const usize,
    isnull: *const bool,
    changed: u64,
    cells: *mut crate::f2_fsm_manifest_ffi::col_delta_types::CSiftCell,
    elem: *mut *mut crate::f2_fsm_manifest_ffi::col_delta_types::CSiftCell,
) -> Result<(), SiftError> {
    let natts = unsafe { stor_rel_info(env.index, ptr::null_mut()).i32s[3] } as usize;
    let mut masked = [false; INDEX_MAX_KEYS];
    let mut key = [0u8; 40];
    for a in 0..natts {
        masked[a] = unsafe { *isnull.add(a) } || ((changed >> a) & 1) == 0;
    }
    let tid_ptr = unsafe { t.cast::<u8>().add(4).cast::<c_void>() };
    unsafe {
        sift_f2_row(
            env.index,
            env.f.cast(),
            rowcxt,
            tid_ptr.cast(),
            v.cast(),
            masked.as_ptr(),
            cells.cast(),
            elem.cast(),
            key.as_mut_ptr(),
        );
    }
    let f = unsafe { &*env.f };
    for c in 0..f.ncols as usize {
        if unsafe { *f.kinds.add(c) } != SIFT_CELL_STR as i32 {
            continue;
        }
        let g = unsafe { *f.parent.add(c) };
        let n = if g < 0 || unsafe { (*cells.add(g as usize)).isnull } {
            0i64
        } else {
            unsafe { (*cells.add(g as usize)).i }
        };
        if g < 0 {
            let cell = unsafe { &mut *cells.add(c) };
            if !cell.s.is_null() && !cell.isnull && cell.xp.is_null() {
                let copy = unsafe { stor_mcxt_alloc_zero(rowcxt, (cell.slen as usize).max(1))? };
                unsafe {
                    ptr::copy_nonoverlapping(
                        cell.s.cast::<u8>(),
                        copy.cast::<u8>(),
                        cell.slen as usize,
                    )
                };
                cell.s = copy.cast();
            }
        }
        for j in 0..n.max(0) as usize {
            let cell = unsafe { &mut *(*elem.add(c)).add(j) };
            if !cell.s.is_null() && !cell.isnull && cell.xp.is_null() {
                let copy = unsafe { stor_mcxt_alloc_zero(rowcxt, (cell.slen as usize).max(1))? };
                unsafe {
                    ptr::copy_nonoverlapping(
                        cell.s.cast::<u8>(),
                        copy.cast::<u8>(),
                        cell.slen as usize,
                    )
                };
                cell.s = copy.cast();
            }
        }
    }
    Ok(())
}

pub unsafe fn sift_r3_diff_update_try(
    env_ptr: *const c_void,
    oldt: *const c_void,
    newt: *const c_void,
    res: *mut CSiftF2DiffResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let run = (|| -> Result<(), SiftError> {
        let env = unsafe { &*env_ptr.cast::<CDiffEnv>() };
        unsafe { ptr::write_bytes(res, 0, 1) };
        let mut ov = [0usize; INDEX_MAX_KEYS];
        let mut nv = [0usize; INDEX_MAX_KEYS];
        let mut on = [false; INDEX_MAX_KEYS];
        let mut nn = [false; INDEX_MAX_KEYS];
        let mut er1 = SiftF2StorReq::default();
        er1.i32s[0] = 2;
        er1.p[0] = env_ptr.cast_mut();
        er1.p[1] = oldt.cast_mut();
        er1.p[2] = ov.as_mut_ptr().cast();
        er1.p[3] = on.as_mut_ptr().cast();
        unsafe { st_op_res(2, &mut er1)? };
        let old_in = er1.i32s[1] != 0;
        let mut er2 = SiftF2StorReq::default();
        er2.i32s[0] = 2;
        er2.p[0] = env_ptr.cast_mut();
        er2.p[1] = newt.cast_mut();
        er2.p[2] = nv.as_mut_ptr().cast();
        er2.p[3] = nn.as_mut_ptr().cast();
        unsafe { st_op_res(2, &mut er2)? };
        let new_in = er2.i32s[1] != 0;
        let pred = sift_f2_pred_move(old_in, new_in);
        unsafe { (*res).pred = pred };
        if pred == SIFT_PRED_BOTH {
            let natts = unsafe { stor_rel_info(env.index, ptr::null_mut()).i32s[3] };
            let mut atts = [CSiftF2AttDesc {
                attlen: 0,
                attbyval: false,
            }; INDEX_MAX_KEYS];
            let mut att_is_jsonb = [false; INDEX_MAX_KEYS];
            for a in 0..natts as usize {
                let ai = unsafe { stor_rel_att(env.index, a as i32) };
                atts[a] = CSiftF2AttDesc {
                    attlen: ai.i32s[2] as i16,
                    attbyval: ai.i32s[3] != 0,
                };
                att_is_jsonb[a] = ai.u32s[0] == JSONBOID;
            }
            let changed = unsafe {
                sift_f2_att_diff(
                    atts.as_ptr(),
                    natts,
                    ov.as_ptr(),
                    on.as_ptr(),
                    nv.as_ptr(),
                    nn.as_ptr(),
                )
            };
            unsafe { (*res).nchanged_atts = changed.count_ones() as c_int };
            if changed != 0 {
                let mut rcr = SiftF2StorReq::default();
                rcr.i32s[0] = 11;
                rcr.p[0] = env.index;
                unsafe { st_op_res(2, &mut rcr)? };
                let rowcxt = rcr.p[2];
                let f = unsafe { &*env.f };
                let nc_n = f.ncols as usize;
                let cell_sz = size_of::<crate::f2_fsm_manifest_ffi::col_delta_types::CSiftCell>();
                let oc = unsafe { stor_mcxt_alloc_zero(rowcxt, nc_n * cell_sz)? }.cast();
                let nc = unsafe { stor_mcxt_alloc_zero(rowcxt, nc_n * cell_sz)? }.cast();
                let oe = unsafe { stor_mcxt_alloc_zero(rowcxt, nc_n * size_of::<*mut c_void>())? }
                    .cast();
                let ne = unsafe { stor_mcxt_alloc_zero(rowcxt, nc_n * size_of::<*mut c_void>())? }
                    .cast();
                let want = unsafe { stor_mcxt_alloc_zero(rowcxt, nc_n)? }.cast::<bool>();
                let schema = unsafe {
                    crate::f2d_storage_ffi::stor_pg::compact_prune::sift_f2d_col_rel_schema(
                        env.index,
                    )
                };
                unsafe {
                    diff_shred(env, rowcxt, oldt, ov.as_ptr(), on.as_ptr(), changed, oc, oe)?;
                    diff_shred(env, rowcxt, newt, nv.as_ptr(), nn.as_ptr(), changed, nc, ne)?;
                }
                let sc = unsafe { &*schema.cast::<CSiftColSchema>() };
                for c in 0..nc_n {
                    let attno = unsafe { (*sc.cols.add(c)).attno };
                    unsafe { *want.add(c) = ((changed >> (attno - 1)) & 1) != 0 };
                }
                let fin_res = crate::guard::host_try(|eb| unsafe {
                    sift_rs_diff_finish_shred(
                        schema.cast(),
                        f.kinds.cast(),
                        f.parent,
                        f.ncols,
                        natts,
                        att_is_jsonb.as_ptr(),
                        f.nkey,
                        f.key_cols.as_ptr(),
                        changed,
                        want,
                        oc,
                        oe.cast(),
                        nc,
                        ne.cast(),
                        env.cx.cast(),
                        res,
                        eb,
                    )
                });
                unsafe { reset_mcxt(rowcxt) };
                fin_res?;
            }
        }
        if !env.direct {
            let mut rr = SiftF2StorReq::default();
            rr.i32s[0] = 3;
            rr.p[0] = env.estate;
            unsafe { st_op_res(2, &mut rr)? };
        }
        Ok(())
    })();
    unsafe { unit_to_status(run, err) }
}
