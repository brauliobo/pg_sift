//! Pure-Rust COW object pool, extent open/read/move, and part-blocks runtime
//! helpers (split from `cow_root_rt.rs`).

use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::c::sift_host_free;
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::f2::cube::build_run::sift_rs_f2a_scope_inline_pool_cap;
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::cube::pool::{
    sift_rs_f2a_scpool_append, sift_rs_f2a_scpool_init_blk, sift_rs_f2a_scpool_read,
    sift_scpool_close,
};

use crate::scope::store::SIFT_SCOPE_EXTENT_BIT;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::chunk::tree_types::CScopeChunkTreeHdr;
use crate::scope::store::cow::packed_rt::RootHdr;
use crate::scope::store::cow::packed_rt::part_cost;
use crate::scope::store::cow::packed_rt::read_root_hdr;
use crate::scope::store::cow::root::CScopeChunkExtent;
use crate::scope::store::cow::root::sift_rs_f2b_cow_root_crc;
use crate::scope::store::cow::root::sift_rs_f2b_scope_extent_open;
use crate::scope::store::cow::root::sift_rs_f2b_scope_root_read;
use crate::scope::store::cow::root::sift_rs_f2b_write_object;
use crate::scope::store::cow::root::sift_rs_f2b_write_root_header;
use crate::scope::store::delta::rt::sift_host_pg_mcxt_reset;
use crate::scope::store::hooks_exec2::sift_rs_f2b_cow_unretained_extents;
use crate::scope::store::io_api::sift_f2s_unnamed_written;
use crate::scope::store::pack_open::CSiftManifestScopeRef;
use crate::scope::store::pack_open::sift_rs_f2b_scope_open_part;
use crate::scope::store::pg_leaf::sift_f2b_hook_ctree_packed_read;
use crate::scope::store::pg_leaf::sift_host_current_mcxt;
use crate::scope::store::pg_leaf::sift_host_pg_mcxt_delete;
use crate::scope::store::pg_leaf::sift_pg_manifest_new_gen;
use crate::scope::store::pg_leaf::sift_pg_mcxt_create;
use crate::scope::store::pg_leaf::sift_pg_mcxt_switch;
use crate::scope::store::pg_leaf::sift_pg_part_open;
use crate::scope::store::pg_leaf::sift_pg_part_read_sec_bytes;
use crate::scope::store::pg_leaf::sift_pg_part_section;
use crate::scope::store::pg_leaf::sift_pg_seg_corrupt;
use crate::scope::store::scan_storage::sift_rs_f2b_write_sections;
use crate::scope::store::types::CScopeObjectOutput;
use crate::scope::store::types::CScopeStorageFull;
use crate::scope::store::types::CSecInput;
use crate::scope::store::types::CSiftExtent;
use crate::scope::store::types::CSiftPartMove;
use crate::scope::store::types::sift_pg_fsm_release;
use crate::scope::store::types::sift_pg_horizon_vac_end;
use crate::scope::store::types::sift_pg_maint_step_active;
use crate::scope::store::types::sift_pg_maint_step_can_reserve_since;
use crate::scope::store::types::sift_pg_maint_step_lock_waiter;
use crate::scope::store::types::sift_pg_manifest_commit_scopes;
use crate::scope::store::types::sift_pg_manifest_read_scopes;
use crate::scope::store::types::sift_pg_mem_budget_maint;
use crate::scope::store::types::sift_pg_part_blocks;
use crate::scope::store::types::sift_pg_part_move_tail;
use crate::scope::store::types::sift_pg_tail_write_preferred;
use crate::scope::store::types::sift_pg_transform_part_blocks;
use crate::scope::store::unnamed::sift_f2s_unnamed_named;

use crate::f2::consts::{SEC_SCOPE_ROOT, SIFT_SCOPE_SPILL_BLK, SIFT_SCOPE_SPILL_SLOTS};
use crate::f2::scope::common::{
    SEC_SCOPE_CHUNK, SIFT_SCOPEREF_ACTIVE, SIFT_SEC_FLAG_REQUIRED, SIFT_SMETA_OPEN_LAZY_TOPK,
};

/* ---- Direct Rust implementations of cow_root_ffi hooks ---- */

pub(crate) unsafe fn sift_f2b_hook_cow_obj_init(
    obj: *mut CScopeObjectOutput,
    limit: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *obj };
    o.limit = limit;
    let cx = sift_host_current_mcxt();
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
    obj: *mut CScopeObjectOutput,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *obj };
    unsafe { sift_scpool_close(&mut o.pool) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cow_obj_append(
    arg: *mut CScopeObjectOutput,
    bytes: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *arg };
    unsafe { sift_rs_f2a_scpool_append(&mut o.pool, bytes, len, err) }
}

pub(crate) unsafe fn sift_f2b_hook_cow_obj_read(
    arg: *mut CScopeObjectOutput,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *arg };
    unsafe { sift_rs_f2a_scpool_read(&raw mut o.pool, off, len, dst, err) }
}

pub(crate) fn sift_f2b_hook_cow_obj_limit() -> u64 {
    sift_rs_f2a_scope_inline_pool_cap(sift_pg_mem_budget_maint(8, 1))
}

pub(crate) unsafe fn sift_f2b_hook_cow_reserve_pub(
    st_ptr: *const CScopeStorageFull,
    started: u64,
    ok: &mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { &*st_ptr };
    let res = !sift_pg_maint_step_active()
        || unsafe {
            sift_pg_maint_step_can_reserve_since(
                part_cost(st.summaries.cast(), 1, true) + st.publication_cost,
                true,
                started,
            )
        };
    *ok = res;
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_cow_publish_borrowed_run(
    st_ptr: *const c_void,
    ord: i32,
    old_ptr: *const SiftScopeMetaC,
    out: *mut c_void,
    fl: u32,
    ab: bool,
    sref: *mut CSiftManifestScopeRef,
    sm: *mut c_void,
    started: u64,
    wr: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let old = &*old_ptr;
        let cr = old.chunk_reader.cast::<CScopeChunkReader>();
        let cd_vec = if !cr.is_null() && ab {
            Some(vec![false; usize::from((*cr).hdr.nchunks).max(1)])
        } else {
            None
        };
        if sift_pg_maint_step_lock_waiter() {
            sift_scpool_close(&mut (*out.cast::<CScopeObjectOutput>()).pool);
            *sref = CSiftManifestScopeRef::default();
            *wr = false;

            return SiftStatus::Ok;
        }
        let cd_ptr = cd_vec.as_ref().map_or(ptr::null(), Vec::as_ptr);
        let st = sift_rs_f2b_write_object(
            st_ptr,
            ord,
            out.cast(),
            0,
            old.hdr.nkeys,
            fl,
            old.chunk_reader.cast(),
            cd_ptr,
            false,
            sm,
            started,
            sref,
            err,
        );
        if st == SiftStatus::Ok {
            *wr = true;
        }
        st
    }
}

pub(crate) unsafe fn sift_f2b_hook_cow_root_read_run(
    rel: *mut HostRel,
    pt: *const sift_pg_col::host::types::CSiftPart,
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
    rel: *mut HostRel,
    ex_ptr: *const CScopeChunkExtent,
    out: *mut *mut sift_pg_col::host::types::CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ex = unsafe { &*ex_ptr };
    let mut p_ptr = ptr::null_mut();
    crate::try_status!(unsafe {
        sift_pg_part_open(rel, ex.header_blk, ex.chunk_gen, 0, &mut p_ptr, err)
    });
    let s = unsafe { sift_pg_part_section(p_ptr, SEC_SCOPE_CHUNK) };
    let p = unsafe { &*p_ptr };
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
    r_ptr: *mut CScopeChunkReader,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &mut *r_ptr;
        let sl = ((off & !SIFT_SCOPE_EXTENT_BIT) >> 32) as u32;
        let lc = off as u32;
        let part_gen = (*r.part).hdr.part_gen;
        if sl >= r.nextents {
            return sift_pg_seg_corrupt(
                r.rel,
                part_gen,
                c"Scope extent read out of range.".as_ptr(),
                err,
            );
        }
        let ext = *r.extents.add(sl as usize);
        if ext.len == 0 || u64::from(lc) > ext.len || len > ext.len - u64::from(lc) {
            return sift_pg_seg_corrupt(
                r.rel,
                part_gen,
                c"Scope extent read out of range.".as_ptr(),
                err,
            );
        }
        let rd = &mut r.extent_readers[(sl as usize) % r.extent_readers.len()];
        if rd.part.is_null() || rd.slot != sl {
            if rd.cx.is_null() {
                crate::try_status!(sift_pg_mcxt_create(
                    r.cx,
                    c"sift scope extent reader".as_ptr(),
                    false,
                    &mut rd.cx,
                    err,
                ));
            } else {
                rd.part = ptr::null_mut();
                crate::try_status!(sift_host_pg_mcxt_reset(rd.cx, err));
            }
            let old = sift_pg_mcxt_switch(rd.cx);
            let ex_c = CScopeChunkExtent {
                chunk_gen: ext.chunk_gen,
                len: ext.len,
                header_blk: ext.header_blk,
                extent_count: ext.extent_count,
            };
            let st = sift_rs_f2b_scope_extent_open(r.rel, &ex_c, &mut rd.part, err);
            let _ = sift_pg_mcxt_switch(old);
            sift_pg_base::try_status!(st);
            rd.slot = sl;
        }
        (*rd.part).read_uncached = r.verify;
        let sec = sift_pg_part_section(rd.part, SEC_SCOPE_CHUNK);
        sift_pg_part_read_sec_bytes(r.rel, rd.part, sec, u64::from(lc), len, dst, err)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_cow_write_root_hdr_run(
    rel: *mut HostRel,
    ord: i32,
    old_ptr: *mut CScopeChunkReader,
    tr: *const CScopeChunkTreeHdr,
    hot: *const u8,
    gen_id: u64,
    nk: u32,
    out: *mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (old, tr_r) = (&*old_ptr, &*tr);
        let pfx_len = (old.root_prefix as usize) + (old.hdr.hot_hdr_off as usize);
        let mut im = vec![0u8; pfx_len + (tr_r.hot_hdr_len as usize)];
        crate::try_status!(sift_pg_part_read_sec_bytes(
            rel,
            old.part,
            old.sec.cast(),
            0,
            pfx_len as u64,
            im.as_mut_ptr().cast(),
            err,
        ));
        let mut h = RootHdr::default();

        ptr::copy_nonoverlapping(im.as_ptr(), (&raw mut h).cast::<u8>(), size_of::<RootHdr>());
        h.crc = sift_rs_f2b_cow_root_crc(h.owner_gen, h.first_gen, old.extents, h.nextents);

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

        let sec = CSecInput {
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

        sift_rs_f2b_write_sections(
            rel,
            ord,
            &raw const sec,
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
    rel: *mut HostRel,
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
        crate::pg_status(w.rel, |eb| {
            sift_rs_f2b_write_root_header(
                w.rel,
                w.ord,
                w.r.cast(),
                w.hdr.cast(),
                w.hot,
                w.gen_id,
                w.nr,
                &mut w.upd,
                eb,
            )
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_cow_move_chunk_run(
    rel: *mut HostRel,
    ord: i32,
    sl: u32,
    gen_id: u64,
    hdr: u32,
    cut: u32,
    to: *const c_void,
    nto: i32,
    rto: *const CSiftExtent,
    nrto: i32,
    app_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (cx, old) = match crate::scope::store::types::enter_temp_mcxt_vac(
            rel,
            c"sift scope chunk move".as_ptr(),
            err,
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut m: SiftScopeMetaC = core::mem::zeroed();
        let mut op = false;
        let mut cons = false;
        let mut app = false;
        let mut refs = ptr::null_mut();
        let mut nrefs = 0i32;
        let mut status = sift_pg_manifest_read_scopes(rel, &mut refs, &mut nrefs, err);
        if status == SiftStatus::Ok {
            let rto_sl = if nrto > 0 {
                slice::from_raw_parts(rto, nrto as usize)
            } else {
                &[]
            };
            let rv: u64 = rto_sl.iter().map(|e| u64::from(e.nblocks)).sum();
            for &cur in sift_pg_base::guard::opt_slice(refs, nrefs.max(0) as usize) {
                if i32::from(cur.scope_ord) != ord || (cur.flags & SIFT_SCOPEREF_ACTIVE) == 0 {
                    continue;
                }
                let mut pt_ptr = ptr::null_mut();
                status = sift_pg_part_open(rel, cur.header_blk, cur.meta_gen, 0, &mut pt_ptr, err);
                if status != SiftStatus::Ok {
                    break;
                }
                status = crate::guard::run_ffi(err, || {
                    sift_rs_f2b_scope_open_part(
                        rel,
                        pt_ptr,
                        (&raw mut m).cast(),
                        SIFT_SMETA_OPEN_LAZY_TOPK,
                        &mut op,
                    )
                });
                if status != SiftStatus::Ok || !op {
                    break;
                }
                let r = &mut *m.chunk_reader.cast::<CScopeChunkReader>();
                if sl >= r.nextents {
                    break;
                }
                let pt = &*pt_ptr;
                let rb: u64 = (0..(pt.hdr.total_extents as usize))
                    .map(|j| u64::from((*pt.extents.add(j)).nblocks))
                    .sum();
                let ex = &mut *r.extents.add(sl as usize);
                if ex.chunk_gen != gen_id || ex.header_blk != hdr || rb != rv {
                    break;
                }
                sift_f2s_unnamed_written(rel);
                let ex_c = CScopeChunkExtent {
                    chunk_gen: ex.chunk_gen,
                    len: ex.len,
                    header_blk: ex.header_blk,
                    extent_count: ex.extent_count,
                };
                let mut ep = ptr::null_mut();
                status = sift_rs_f2b_scope_extent_open(rel, &ex_c, &mut ep, err);
                if status != SiftStatus::Ok {
                    break;
                }
                let mut mv = CSiftPartMove::default();
                status = sift_pg_part_move_tail(rel, ep, cut, to, nto, &mut mv, err);
                if status != SiftStatus::Ok {
                    break;
                }
                ex.header_blk = mv.header_blk;
                let mut np_ptr = ptr::null_mut();
                status = sift_pg_part_open(rel, mv.header_blk, gen_id, 0, &mut np_ptr, err);
                if status != SiftStatus::Ok {
                    break;
                }
                ex.extent_count = (*np_ptr).hdr.total_extents;
                let mut hot = vec![0u8; r.hdr.hot_hdr_len as usize];
                status = sift_f2b_hook_ctree_packed_read(
                    core::ptr::from_mut(r).cast(),
                    u64::from(r.hdr.hot_hdr_off),
                    u64::from(r.hdr.hot_hdr_len),
                    hot.as_mut_ptr().cast(),
                    err,
                );
                if status != SiftStatus::Ok {
                    break;
                }
                let mut new_gen = 0u64;
                status = sift_pg_manifest_new_gen(rel, 1, &mut new_gen, err);
                if status != SiftStatus::Ok {
                    break;
                }
                let mut w = RhwArg {
                    rel,
                    ord,
                    r: core::ptr::from_mut(r).cast(),
                    hdr: (&raw const r.hdr).cast(),
                    hot: hot.as_ptr(),
                    gen_id: new_gen,
                    nr: pt.hdr.nrows as u32,
                    upd: CSiftManifestScopeRef::default(),
                };
                status =
                    sift_pg_tail_write_preferred(rel, rto, nrto, rhw_cb, (&raw mut w).cast(), err);
                if status != SiftStatus::Ok {
                    break;
                }
                cons = true;
                let mut pblks = ptr::null_mut();
                let mut npblks = 0i32;
                status = sift_pg_part_blocks(pt_ptr, &mut npblks, &mut pblks, err);
                if status != SiftStatus::Ok {
                    break;
                }
                let mut rl = Vec::with_capacity((npblks.max(0) + mv.nfreed.max(0)) as usize);
                if npblks > 0 {
                    rl.extend_from_slice(slice::from_raw_parts(pblks, npblks as usize));
                }
                if mv.nfreed > 0 {
                    rl.extend_from_slice(slice::from_raw_parts(mv.freed, mv.nfreed as usize));
                }
                status = sift_pg_manifest_commit_scopes(
                    rel,
                    &mut w.upd,
                    1,
                    &cur,
                    rl.as_ptr(),
                    rl.len() as i32,
                    &mut app,
                    ptr::null_mut(),
                    err,
                );
                if status != SiftStatus::Ok {
                    break;
                }
                if !app {
                    let mut up_ptr = ptr::null_mut();
                    if sift_pg_part_open(rel, w.upd.header_blk, w.upd.meta_gen, 0, &mut up_ptr, err)
                        == SiftStatus::Ok
                    {
                        let mut md = ptr::null_mut();
                        let mut nm = 0i32;
                        if sift_pg_part_blocks(up_ptr, &mut nm, &mut md, err) == SiftStatus::Ok {
                            let _ = sift_pg_fsm_release(rel, md, nm, 0, err);
                        }
                    }
                    let _ = sift_pg_fsm_release(rel, mv.made, mv.nmade, 0, err);
                }
                sift_f2s_unnamed_named(rel);
                break;
            }
        }
        let _ = sift_pg_mcxt_switch(old);
        if op {
            let _ = sift_rs_f2a_scope_meta_close(&mut m, err);
        }
        let _ = sift_host_pg_mcxt_delete(cx, err);
        sift_pg_horizon_vac_end(rel);
        if status != SiftStatus::Ok {
            return status;
        }
        if !cons {
            if nto > 0 {
                crate::try_status!(sift_pg_fsm_release(rel, to.cast(), nto, 0, err));
            }
            if nrto > 0 {
                crate::try_status!(sift_pg_fsm_release(rel, rto, nrto, 0, err));
            }
        }
        *app_out = app;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_f2b_hook_cow_part_blocks_run(
    rel: *mut HostRel,
    part_ptr: *const sift_pg_col::host::types::CSiftPart,
    keep: *const sift_pg_col::host::types::CSiftPart,
    oo: bool,
    n_out: *mut i32,
    ext_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !oo {
            let mut xe = ptr::null_mut();
            let mut xn = 0i32;
            let mut handled = false;
            crate::try_status!(sift_pg_transform_part_blocks(
                rel,
                part_ptr,
                keep,
                &mut xe,
                &mut xn,
                &mut handled,
                err
            ));
            if handled {
                *n_out = xn;
                *ext_out = xe.cast();

                return SiftStatus::Ok;
            }
        }
        let mut blks = ptr::null_mut();
        let mut nb = 0i32;
        let st = sift_pg_part_blocks(part_ptr, &mut nb, &mut blks, err);
        sift_pg_base::try_status!(st);
        let sec = sift_pg_part_section(part_ptr, SEC_SCOPE_ROOT);
        if sec.is_null() {
            *n_out = nb;
            *ext_out = blks.cast();

            return SiftStatus::Ok;
        }
        let ns = if keep.is_null() {
            ptr::null()
        } else {
            sift_pg_part_section(keep, SEC_SCOPE_ROOT)
        };
        let mut ex = ptr::null_mut();
        let h = match read_root_hdr(rel, part_ptr, sec, &mut ex, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut kp = ptr::null_mut();
        let mut nk = 0u32;
        if !ns.is_null() {
            let mut bo = 0u32;
            let st =
                sift_rs_f2b_scope_root_read(rel, keep, ns.cast(), &mut kp, &mut nk, &mut bo, err);
            if st != SiftStatus::Ok {
                sift_host_free(ex);
                return st;
            }
        }
        let part_gen = (*part_ptr).hdr.part_gen;
        let mut drop_idx = ptr::null_mut();
        let mut ndrop = 0u32;
        let st = crate::guard::run_ffi(err, || {
            sift_rs_f2b_cow_unretained_extents(
                ex,
                h.nextents,
                kp,
                nk,
                oo,
                h.owner_gen,
                part_gen,
                h.first_gen,
                &mut drop_idx,
                &mut ndrop,
            )
        });
        if st != SiftStatus::Ok {
            sift_host_free(ex);
            sift_pg_base::guard::free_opt(kp);

            return st;
        }
        let mut all = Vec::with_capacity(nb.max(0) as usize);
        if nb > 0 {
            all.extend_from_slice(slice::from_raw_parts(blks, nb as usize));
        }
        let parent_cx = sift_host_current_mcxt();
        let mut cx = ptr::null_mut();
        let mut status = sift_pg_mcxt_create(
            parent_cx,
            c"sift scope extent blocks".as_ptr(),
            false,
            &mut cx,
            err,
        );
        if status == SiftStatus::Ok {
            for k in 0..(ndrop as usize) {
                let idx = (*drop_idx.add(k)) as usize;
                let pv = sift_pg_mcxt_switch(cx);
                let mut ep = ptr::null_mut();
                let mut dt = ptr::null_mut();
                let mut dnb = 0i32;
                status = sift_rs_f2b_scope_extent_open(rel, ex.add(idx), &mut ep, err);
                if status == SiftStatus::Ok {
                    status = sift_pg_part_blocks(ep, &mut dnb, &mut dt, err);
                }
                let _ = sift_pg_mcxt_switch(pv);
                if status != SiftStatus::Ok {
                    break;
                }
                if dnb > 0 {
                    all.extend_from_slice(slice::from_raw_parts(dt, dnb as usize));
                }
                status = sift_host_pg_mcxt_reset(cx, err);
                if status != SiftStatus::Ok {
                    break;
                }
            }
            let _ = sift_host_pg_mcxt_delete(cx, err);
        }

        sift_pg_base::guard::free_opt(drop_idx);
        sift_host_free(ex);
        sift_pg_base::guard::free_opt(kp);

        if status != SiftStatus::Ok {
            return status;
        }
        let out_bytes = all.len() * size_of::<CSiftExtent>();
        let out_ptr = crate::f2::scope::store::common::host_alloc_cur(out_bytes.max(1), false, err)
            .cast::<CSiftExtent>();
        if out_ptr.is_null() {
            return SiftStatus::ErrOom;
        }
        sift_pg_base::guard::write_slice(out_ptr, all.as_ref());

        sift_host_free(blks);
        *n_out = all.len() as i32;
        *ext_out = out_ptr.cast();

        SiftStatus::Ok
    }
}
