//! Pure-Rust COW object pool, extent open/read/move, and part-blocks runtime
//! helpers (split from `cow_root_rt.rs`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_free;
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::f2::cube::build_run::sift_rs_f2a_scope_inline_pool_cap;
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::cube::pool::{
    sift_rs_f2a_scpool_append, sift_rs_f2a_scpool_init_blk, sift_rs_f2a_scpool_read,
    sift_scpool_close,
};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::SIFT_SCOPE_EXTENT_BIT;
use super::chunk_tree_types::{CScopeChunkReader, CScopeChunkTreeHdr};
use super::cow_packed_rt::{RootHdr, part_cost, read_root_hdr};
use super::cow_root::{
    CScopeChunkExtent, sift_rs_f2b_cow_root_crc, sift_rs_f2b_scope_extent_open,
    sift_rs_f2b_scope_root_read, sift_rs_f2b_write_object, sift_rs_f2b_write_root_header,
};
use super::delta_rt::sift_host_pg_mcxt_reset;
use super::hooks_exec2::sift_rs_f2b_cow_unretained_extents;
use super::io_api::sift_f2s_unnamed_written;
use super::misc_utils::sift_f2s_unnamed_named;
use super::pack_open::{CSiftManifestScopeRef, sift_rs_f2b_scope_open_part};
use super::pg_leaf::{
    sift_f2b_hook_ctree_packed_read, sift_host_current_mcxt, sift_host_pg_mcxt_delete,
    sift_pg_manifest_new_gen, sift_pg_mcxt_create, sift_pg_mcxt_switch, sift_pg_part_open,
    sift_pg_part_read_sec_bytes, sift_pg_part_section, sift_pg_seg_corrupt,
};
use super::scan_storage::sift_rs_f2b_write_sections;
use super::store_structs::{
    CScopeObjectOutput, CScopeStorageFull, CSiftExtent, CSiftPart, CSiftPartMove, CSiftSecInput,
    sift_pg_fsm_release, sift_pg_horizon_vac_end, sift_pg_maint_step_active,
    sift_pg_maint_step_can_reserve_since, sift_pg_maint_step_lock_waiter,
    sift_pg_manifest_commit_scopes, sift_pg_manifest_read_scopes, sift_pg_mem_budget_maint,
    sift_pg_part_blocks, sift_pg_part_move_tail, sift_pg_tail_write_preferred,
    sift_pg_transform_part_blocks,
};

#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_ROOT;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SCOPE_SPILL_BLK;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SCOPE_SPILL_SLOTS;
use crate::f2::scope::common::SEC_SCOPE_CHUNK;
use crate::f2::scope::common::SIFT_SCOPEREF_ACTIVE;
use crate::f2::scope::common::SIFT_SEC_FLAG_REQUIRED;
use crate::f2::scope::common::SIFT_SMETA_OPEN_LAZY_TOPK;

/* ---- Direct Rust implementations of cow_root_ffi hooks ---- */

pub(crate) unsafe fn sift_f2b_hook_cow_obj_init(
    obj: *mut c_void,
    limit: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *obj.cast::<CScopeObjectOutput>() };
    o.limit = limit;
    let cx = unsafe { sift_host_current_mcxt() };
    unsafe {
        sift_rs_f2a_scpool_init_blk(
            &mut o.pool,
            cx,
            limit,
            SIFT_SCOPE_SPILL_BLK,
            SIFT_SCOPE_SPILL_SLOTS,
            err,
        )
    }
}

pub(crate) unsafe fn sift_f2b_hook_cow_obj_close(
    obj: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *obj.cast::<CScopeObjectOutput>() };
    unsafe { sift_scpool_close(&mut o.pool) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cow_obj_append(
    arg: *mut c_void,
    bytes: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *arg.cast::<CScopeObjectOutput>() };
    unsafe { sift_rs_f2a_scpool_append(&mut o.pool, bytes, len, err) }
}

pub(crate) unsafe fn sift_f2b_hook_cow_obj_read(
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *arg.cast::<CScopeObjectOutput>() };
    unsafe { sift_rs_f2a_scpool_read((&raw mut o.pool).cast(), off, len, dst, err) }
}

pub(crate) unsafe fn sift_f2b_hook_cow_obj_limit() -> u64 {
    unsafe { sift_rs_f2a_scope_inline_pool_cap(sift_pg_mem_budget_maint(8, 1)) }
}

pub(crate) unsafe fn sift_f2b_hook_cow_reserve_pub(
    st_ptr: *const c_void,
    started: u64,
    ok: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { &*st_ptr.cast::<CScopeStorageFull>() };
    let res = !unsafe { sift_pg_maint_step_active() }
        || unsafe {
            sift_pg_maint_step_can_reserve_since(
                part_cost(st.summaries, 1, true) + st.publication_cost,
                true,
                started,
            )
        };
    unsafe { *ok = res };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_cow_publish_borrowed_run(
    st_ptr: *const c_void,
    ord: i32,
    old_ptr: *const c_void,
    out: *mut c_void,
    fl: u32,
    ab: bool,
    sref: *mut CSiftManifestScopeRef,
    sm: *mut c_void,
    started: u64,
    wr: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let cr = old.chunk_reader.cast::<CScopeChunkReader>();
    let cd_vec = if !cr.is_null() && ab {
        Some(vec![
            false;
            usize::from(unsafe { (*cr).hdr.nchunks }).max(1)
        ])
    } else {
        None
    };
    if unsafe { sift_pg_maint_step_lock_waiter() } {
        unsafe {
            sift_scpool_close(&mut (*out.cast::<CScopeObjectOutput>()).pool);
            *sref = CSiftManifestScopeRef::default();
            *wr = false;
        }
        return SiftStatus::Ok;
    }
    let cd_ptr = cd_vec.as_ref().map_or(ptr::null(), Vec::as_ptr);
    let st = unsafe {
        sift_rs_f2b_write_object(
            st_ptr,
            ord,
            out,
            0,
            old.hdr.nkeys,
            fl,
            old.chunk_reader,
            cd_ptr,
            false,
            sm,
            started,
            sref,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *wr = true };
    }
    st
}

pub(crate) unsafe fn sift_f2b_hook_cow_root_read_run(
    rel: *mut c_void,
    pt: *const c_void,
    sec: *const c_void,
    out: *mut *mut CScopeChunkExtent,
    cnt: *mut u32,
    bo: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { read_root_hdr(rel, pt, sec.cast(), out, err) } {
        Ok(h) => {
            unsafe {
                *cnt = h.nextents;
                *bo = (size_of::<RootHdr>() as u32)
                    + h.nextents * (size_of::<CScopeChunkExtent>() as u32);
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_f2b_hook_cow_extent_open_run(
    rel: *mut c_void,
    ex_ptr: *const CScopeChunkExtent,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ex = unsafe { &*ex_ptr };
    let mut p_ptr: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_part_open(rel, ex.header_blk, ex.chunk_gen, 0, &mut p_ptr, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let s = unsafe { sift_pg_part_section(p_ptr, SEC_SCOPE_CHUNK) };
    let p = unsafe { &*p_ptr.cast::<CSiftPart>() };
    if s.is_null() || unsafe { (*s).len } != ex.len || p.hdr.total_extents != ex.extent_count {
        return unsafe {
            sift_pg_seg_corrupt(
                rel,
                ex.chunk_gen,
                c"Invalid scope chunk extent.".as_ptr(),
                err,
            )
        };
    }
    unsafe { *out = p_ptr };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cow_extent_read_run(
    r_ptr: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let r = unsafe { &mut *r_ptr.cast::<CScopeChunkReader>() };
    let sl = ((off & !SIFT_SCOPE_EXTENT_BIT) >> 32) as u32;
    let lc = off as u32;
    let part_gen = unsafe { (*r.part.cast::<CSiftPart>()).hdr.part_gen };
    if sl >= r.nextents {
        return unsafe {
            sift_pg_seg_corrupt(
                r.rel,
                part_gen,
                c"Scope extent read out of range.".as_ptr(),
                err,
            )
        };
    }
    let ext = unsafe { *r.extents.add(sl as usize) };
    if ext.len == 0 || u64::from(lc) > ext.len || len > ext.len - u64::from(lc) {
        return unsafe {
            sift_pg_seg_corrupt(
                r.rel,
                part_gen,
                c"Scope extent read out of range.".as_ptr(),
                err,
            )
        };
    }
    let rd = &mut r.extent_readers[(sl as usize) % r.extent_readers.len()];
    if rd.part.is_null() || rd.slot != sl {
        if rd.cx.is_null() {
            let st = unsafe {
                sift_pg_mcxt_create(
                    r.cx,
                    c"sift scope extent reader".as_ptr(),
                    false,
                    &mut rd.cx,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
        } else {
            rd.part = ptr::null_mut();
            let st = unsafe { sift_host_pg_mcxt_reset(rd.cx.cast(), err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        let old = unsafe { sift_pg_mcxt_switch(rd.cx) };
        let ex_c = CScopeChunkExtent {
            chunk_gen: ext.chunk_gen,
            len: ext.len,
            header_blk: ext.header_blk,
            extent_count: ext.extent_count,
        };
        let st = unsafe { sift_rs_f2b_scope_extent_open(r.rel, &ex_c, &mut rd.part, err) };
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        if st != SiftStatus::Ok {
            return st;
        }
        rd.slot = sl;
    }
    unsafe { (*rd.part.cast::<CSiftPart>()).read_uncached = r.verify };
    let sec = unsafe { sift_pg_part_section(rd.part, SEC_SCOPE_CHUNK) };
    unsafe { sift_pg_part_read_sec_bytes(r.rel, rd.part, sec, u64::from(lc), len, dst, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_cow_write_root_hdr_run(
    rel: *mut c_void,
    ord: i32,
    old_ptr: *mut c_void,
    tr: *const c_void,
    hot: *const u8,
    gen_id: u64,
    nk: u32,
    out: *mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { &*old_ptr.cast::<CScopeChunkReader>() };
    let tr_r = unsafe { &*tr.cast::<CScopeChunkTreeHdr>() };
    let pfx_len = (old.root_prefix as usize) + (old.hdr.hot_hdr_off as usize);
    let mut im = vec![0u8; pfx_len + (tr_r.hot_hdr_len as usize)];
    let st = unsafe {
        sift_pg_part_read_sec_bytes(
            rel,
            old.part,
            old.sec.cast(),
            0,
            pfx_len as u64,
            im.as_mut_ptr().cast(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut h = RootHdr::default();
    unsafe {
        ptr::copy_nonoverlapping(im.as_ptr(), (&raw mut h).cast::<u8>(), size_of::<RootHdr>())
    };
    h.crc = unsafe {
        sift_rs_f2b_cow_root_crc(h.owner_gen, h.first_gen, old.extents.cast(), h.nextents)
    };
    unsafe {
        ptr::copy_nonoverlapping(
            (&raw const h).cast::<u8>(),
            im.as_mut_ptr(),
            size_of::<RootHdr>(),
        );
        ptr::copy_nonoverlapping(
            old.extents.cast::<u8>(),
            im.as_mut_ptr().add(size_of::<RootHdr>()),
            (h.nextents as usize) * size_of::<CScopeChunkExtent>(),
        );
        ptr::copy_nonoverlapping(
            tr.cast::<u8>(),
            im.as_mut_ptr().add(old.root_prefix as usize),
            size_of::<CScopeChunkTreeHdr>(),
        );
        if tr_r.hot_hdr_len > 0 {
            ptr::copy_nonoverlapping(hot, im.as_mut_ptr().add(pfx_len), tr_r.hot_hdr_len as usize);
        }
    }
    let sec = CSiftSecInput {
        tag: SEC_SCOPE_ROOT,
        flags: SIFT_SEC_FLAG_REQUIRED,
        _pad0: 0,
        data: im.as_ptr().cast(),
        len: im.len() as u64,
        inline_in_header: false,
        _pad1: [0; 7],
        fill: None,
        fill_arg: ptr::null_mut(),
    };
    unsafe {
        sift_rs_f2b_write_sections(
            rel,
            ord,
            (&raw const sec).cast(),
            1,
            gen_id,
            nk,
            ptr::null_mut(),
            out,
            err,
        )
    }
}

#[repr(C)]
struct RhwArg {
    rel: *mut c_void,
    ord: i32,
    r: *mut c_void,
    hdr: *const c_void,
    hot: *const u8,
    gen_id: u64,
    nr: u32,
    upd: CSiftManifestScopeRef,
}

unsafe extern "C" fn rhw_cb(a: *mut c_void) {
    let w = unsafe { &mut *a.cast::<RhwArg>() };
    unsafe {
        pg_rs_call(w.rel, |eb| {
            sift_rs_f2b_write_root_header(
                w.rel, w.ord, w.r, w.hdr, w.hot, w.gen_id, w.nr, &mut w.upd, eb,
            )
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_cow_move_chunk_run(
    rel: *mut c_void,
    ord: i32,
    sl: u32,
    gen_id: u64,
    hdr: u32,
    cut: u32,
    to: *const c_void,
    nto: i32,
    rto: *const c_void,
    nrto: i32,
    app_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (cx, old) = match unsafe {
        super::store_structs::enter_temp_mcxt_vac(rel, c"sift scope chunk move".as_ptr(), err)
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut m: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    let mut op = false;
    let mut cons = false;
    let mut app = false;
    let mut refs: *mut CSiftManifestScopeRef = ptr::null_mut();
    let mut nrefs = 0i32;
    let mut status = unsafe { sift_pg_manifest_read_scopes(rel, &mut refs, &mut nrefs, err) };
    if status == SiftStatus::Ok {
        let rto_sl = if nrto > 0 {
            unsafe { slice::from_raw_parts(rto.cast::<CSiftExtent>(), nrto as usize) }
        } else {
            &[]
        };
        let rv: u64 = rto_sl.iter().map(|e| u64::from(e.nblocks)).sum();
        for i in 0..(nrefs.max(0) as usize) {
            let cur = unsafe { *refs.add(i) };
            if i32::from(cur.scope_ord) != ord || (cur.flags & SIFT_SCOPEREF_ACTIVE) == 0 {
                continue;
            }
            let mut pt_ptr: *mut c_void = ptr::null_mut();
            status = unsafe {
                sift_pg_part_open(rel, cur.header_blk, cur.meta_gen, 0, &mut pt_ptr, err)
            };
            if status != SiftStatus::Ok {
                break;
            }
            status = unsafe {
                sift_rs_f2b_scope_open_part(
                    rel,
                    pt_ptr,
                    (&raw mut m).cast(),
                    SIFT_SMETA_OPEN_LAZY_TOPK,
                    &mut op,
                    err,
                )
            };
            if status != SiftStatus::Ok || !op {
                break;
            }
            let r = unsafe { &mut *m.chunk_reader.cast::<CScopeChunkReader>() };
            if sl >= r.nextents {
                break;
            }
            let pt = unsafe { &*pt_ptr.cast::<CSiftPart>() };
            let rb: u64 = (0..(pt.hdr.total_extents as usize))
                .map(|j| u64::from(unsafe { (*pt.extents.add(j)).nblocks }))
                .sum();
            let ex = unsafe { &mut *r.extents.add(sl as usize) };
            if ex.chunk_gen != gen_id || ex.header_blk != hdr || rb != rv {
                break;
            }
            unsafe { sift_f2s_unnamed_written(rel) };
            let ex_c = CScopeChunkExtent {
                chunk_gen: ex.chunk_gen,
                len: ex.len,
                header_blk: ex.header_blk,
                extent_count: ex.extent_count,
            };
            let mut ep: *mut c_void = ptr::null_mut();
            status = unsafe { sift_rs_f2b_scope_extent_open(rel, &ex_c, &mut ep, err) };
            if status != SiftStatus::Ok {
                break;
            }
            let mut mv = CSiftPartMove::default();
            status = unsafe { sift_pg_part_move_tail(rel, ep, cut, to.cast(), nto, &mut mv, err) };
            if status != SiftStatus::Ok {
                break;
            }
            ex.header_blk = mv.header_blk;
            let mut np_ptr: *mut c_void = ptr::null_mut();
            status = unsafe { sift_pg_part_open(rel, mv.header_blk, gen_id, 0, &mut np_ptr, err) };
            if status != SiftStatus::Ok {
                break;
            }
            ex.extent_count = unsafe { (*np_ptr.cast::<CSiftPart>()).hdr.total_extents };
            let mut hot = vec![0u8; r.hdr.hot_hdr_len as usize];
            status = unsafe {
                sift_f2b_hook_ctree_packed_read(
                    (r as *mut CScopeChunkReader).cast(),
                    u64::from(r.hdr.hot_hdr_off),
                    u64::from(r.hdr.hot_hdr_len),
                    hot.as_mut_ptr().cast(),
                    err,
                )
            };
            if status != SiftStatus::Ok {
                break;
            }
            let mut new_gen = 0u64;
            status = unsafe { sift_pg_manifest_new_gen(rel, 1, &mut new_gen, err) };
            if status != SiftStatus::Ok {
                break;
            }
            let mut w = RhwArg {
                rel,
                ord,
                r: (r as *mut CScopeChunkReader).cast(),
                hdr: (&raw const r.hdr).cast(),
                hot: hot.as_ptr(),
                gen_id: new_gen,
                nr: pt.hdr.nrows as u32,
                upd: CSiftManifestScopeRef::default(),
            };
            status = unsafe {
                sift_pg_tail_write_preferred(
                    rel,
                    rto.cast(),
                    nrto,
                    rhw_cb,
                    (&raw mut w).cast(),
                    err,
                )
            };
            if status != SiftStatus::Ok {
                break;
            }
            cons = true;
            let mut pblks: *mut CSiftExtent = ptr::null_mut();
            let mut npblks = 0i32;
            status = unsafe { sift_pg_part_blocks(pt_ptr, &mut npblks, &mut pblks, err) };
            if status != SiftStatus::Ok {
                break;
            }
            let mut rl = Vec::with_capacity((npblks.max(0) + mv.nfreed.max(0)) as usize);
            if npblks > 0 {
                rl.extend_from_slice(unsafe { slice::from_raw_parts(pblks, npblks as usize) });
            }
            if mv.nfreed > 0 {
                rl.extend_from_slice(unsafe {
                    slice::from_raw_parts(mv.freed, mv.nfreed as usize)
                });
            }
            status = unsafe {
                sift_pg_manifest_commit_scopes(
                    rel,
                    &mut w.upd,
                    1,
                    &cur,
                    rl.as_ptr(),
                    rl.len() as i32,
                    &mut app,
                    ptr::null_mut(),
                    err,
                )
            };
            if status != SiftStatus::Ok {
                break;
            }
            if !app {
                let mut up_ptr: *mut c_void = ptr::null_mut();
                if unsafe {
                    sift_pg_part_open(rel, w.upd.header_blk, w.upd.meta_gen, 0, &mut up_ptr, err)
                } == SiftStatus::Ok
                {
                    let mut md: *mut CSiftExtent = ptr::null_mut();
                    let mut nm = 0i32;
                    if unsafe { sift_pg_part_blocks(up_ptr, &mut nm, &mut md, err) }
                        == SiftStatus::Ok
                    {
                        let _ = unsafe { sift_pg_fsm_release(rel, md, nm, 0, err) };
                    }
                }
                let _ = unsafe { sift_pg_fsm_release(rel, mv.made, mv.nmade, 0, err) };
            }
            unsafe { sift_f2s_unnamed_named(rel) };
            break;
        }
    }
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    if op {
        let _ = unsafe { sift_rs_f2a_scope_meta_close(&mut m, err) };
    }
    let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), err) };
    unsafe { sift_pg_horizon_vac_end(rel) };
    if status != SiftStatus::Ok {
        return status;
    }
    if !cons {
        if nto > 0 {
            let st = unsafe { sift_pg_fsm_release(rel, to.cast(), nto, 0, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        if nrto > 0 {
            let st = unsafe { sift_pg_fsm_release(rel, rto.cast(), nrto, 0, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    unsafe { *app_out = app };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cow_part_blocks_run(
    rel: *mut c_void,
    part_ptr: *const c_void,
    keep: *const c_void,
    oo: bool,
    n_out: *mut i32,
    ext_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !oo {
        let mut xe: *mut CSiftExtent = ptr::null_mut();
        let mut xn = 0i32;
        let mut handled = false;
        let st = unsafe {
            sift_pg_transform_part_blocks(rel, part_ptr, keep, &mut xe, &mut xn, &mut handled, err)
        };
        if st != SiftStatus::Ok {
            return st;
        }
        if handled {
            unsafe {
                *n_out = xn;
                *ext_out = xe.cast();
            }
            return SiftStatus::Ok;
        }
    }
    let mut blks: *mut CSiftExtent = ptr::null_mut();
    let mut nb = 0i32;
    let st = unsafe { sift_pg_part_blocks(part_ptr, &mut nb, &mut blks, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let sec = unsafe { sift_pg_part_section(part_ptr, SEC_SCOPE_ROOT) };
    if sec.is_null() {
        unsafe {
            *n_out = nb;
            *ext_out = blks.cast();
        }
        return SiftStatus::Ok;
    }
    let ns = if keep.is_null() {
        ptr::null()
    } else {
        unsafe { sift_pg_part_section(keep, SEC_SCOPE_ROOT) }
    };
    let mut ex: *mut CScopeChunkExtent = ptr::null_mut();
    let h = match unsafe { read_root_hdr(rel, part_ptr, sec, &mut ex, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut kp: *mut CScopeChunkExtent = ptr::null_mut();
    let mut nk = 0u32;
    if !ns.is_null() {
        let mut bo = 0u32;
        let st = unsafe {
            sift_rs_f2b_scope_root_read(rel, keep, ns.cast(), &mut kp, &mut nk, &mut bo, err)
        };
        if st != SiftStatus::Ok {
            unsafe { sift_host_free(ex.cast()) };
            return st;
        }
    }
    let part_gen = unsafe { (*part_ptr.cast::<CSiftPart>()).hdr.part_gen };
    let mut drop_idx: *mut u32 = ptr::null_mut();
    let mut ndrop = 0u32;
    let st = unsafe {
        sift_rs_f2b_cow_unretained_extents(
            ex.cast(),
            h.nextents,
            kp.cast(),
            nk,
            oo,
            h.owner_gen,
            part_gen,
            h.first_gen,
            &mut drop_idx,
            &mut ndrop,
            err,
        )
    };
    if st != SiftStatus::Ok {
        unsafe {
            sift_host_free(ex.cast());
            if !kp.is_null() {
                sift_host_free(kp.cast());
            }
        }
        return st;
    }
    let mut all = Vec::with_capacity(nb.max(0) as usize);
    if nb > 0 {
        all.extend_from_slice(unsafe { slice::from_raw_parts(blks, nb as usize) });
    }
    let parent_cx = unsafe { sift_host_current_mcxt() };
    let mut cx: *mut c_void = ptr::null_mut();
    let mut status = unsafe {
        sift_pg_mcxt_create(
            parent_cx.cast(),
            c"sift scope extent blocks".as_ptr(),
            false,
            &mut cx,
            err,
        )
    };
    if status == SiftStatus::Ok {
        for k in 0..(ndrop as usize) {
            let idx = unsafe { *drop_idx.add(k) } as usize;
            let pv = unsafe { sift_pg_mcxt_switch(cx) };
            let mut ep: *mut c_void = ptr::null_mut();
            let mut dt: *mut CSiftExtent = ptr::null_mut();
            let mut dnb = 0i32;
            status = unsafe { sift_rs_f2b_scope_extent_open(rel, ex.add(idx), &mut ep, err) };
            if status == SiftStatus::Ok {
                status = unsafe { sift_pg_part_blocks(ep, &mut dnb, &mut dt, err) };
            }
            let _ = unsafe { sift_pg_mcxt_switch(pv) };
            if status != SiftStatus::Ok {
                break;
            }
            if dnb > 0 {
                all.extend_from_slice(unsafe { slice::from_raw_parts(dt, dnb as usize) });
            }
            status = unsafe { sift_host_pg_mcxt_reset(cx.cast(), err) };
            if status != SiftStatus::Ok {
                break;
            }
        }
        let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), err) };
    }
    unsafe {
        if !drop_idx.is_null() {
            sift_host_free(drop_idx.cast());
        }
        sift_host_free(ex.cast());
        if !kp.is_null() {
            sift_host_free(kp.cast());
        }
    }
    if status != SiftStatus::Ok {
        return status;
    }
    let out_bytes = all.len() * size_of::<CSiftExtent>();
    let out_ptr =
        unsafe { crate::f2::scope::store::common::host_alloc_cur(out_bytes.max(1), false, err) }
            .cast::<CSiftExtent>();
    if out_ptr.is_null() {
        return SiftStatus::ErrOom;
    }
    if !all.is_empty() {
        unsafe { ptr::copy_nonoverlapping(all.as_ptr(), out_ptr, all.len()) };
    }
    unsafe {
        sift_host_free(blks.cast());
        *n_out = all.len() as i32;
        *ext_out = out_ptr.cast();
    }
    SiftStatus::Ok
}
