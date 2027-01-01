use crate::c::sift_host_free;
use crate::f2::consts::{SEC_SCOPE_ROOT, SIFT_SCOPE_SPILL_BLK, SIFT_SCOPE_SPILL_SLOTS};
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::f2::cube::build_run::sift_rs_f2a_scope_inline_pool_cap;
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::cube::pool::{sift_rs_f2a_scpool_init_blk, sift_scpool_close};
use crate::f2::scope::common::{
    SEC_SCOPE_CHUNK, SIFT_SCOPEREF_ACTIVE, SIFT_SEC_FLAG_REQUIRED, SIFT_SMETA_OPEN_LAZY_TOPK,
};
use crate::scope::store::SIFT_SCOPE_EXTENT_BIT;
use crate::scope::store::chunk::tree_types::{CScopeChunkReader, CScopeChunkTreeHdr};
use crate::scope::store::cow::packed_rt::{RootHdr, part_cost, read_root_hdr};
use crate::scope::store::cow::root::{
    CScopeChunkExtent, sift_rs_f2b_cow_root_crc, sift_rs_f2b_scope_extent_open, sift_rs_f2b_scope_root_read,
    sift_rs_f2b_write_root_header,
};
use crate::scope::store::hooks_exec2::sift_rs_f2b_cow_unretained_extents;
use crate::scope::store::io_api::sift_f2s_unnamed_written;
use crate::scope::store::pack_open::CSiftManifestScopeRef;
use crate::scope::store::pg_leaf::{
    ctree_packed_read, sift_host_current_mcxt, sift_pg_manifest_new_gen, sift_pg_mcxt_create, sift_pg_part_open,
    sift_pg_part_read_sec_bytes, sift_pg_part_section, sift_pg_seg_corrupt,
};
use crate::scope::store::scan_storage::sift_rs_f2b_write_sections;
use crate::scope::store::types::{
    CScopeObjectOutput, CScopeStorageFull, CSecInput, CSiftExtent, CSiftPartMove, sift_pg_fsm_release,
    sift_pg_horizon_vac_end, sift_pg_maint_step_active, sift_pg_maint_step_can_reserve_since,
    sift_pg_maint_step_lock_waiter, sift_pg_manifest_commit_scopes, sift_pg_manifest_read_scopes,
    sift_pg_mem_budget_maint, sift_pg_part_blocks, sift_pg_part_move_tail, sift_pg_tail_write_preferred,
    sift_pg_transform_part_blocks,
};
use crate::scope::store::unnamed::sift_f2s_unnamed_named;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt::host_mcxt_reset;
pub(crate) fn sift_f2s_obj_limit() -> u64 {
    sift_rs_f2a_scope_inline_pool_cap(sift_pg_mem_budget_maint(8, 1))
}
impl CScopeObjectOutput {
    pub(crate) unsafe fn init(&mut self, limit: u64) -> Result<(), sift_host::SiftError> {
        self.limit = limit;
        unsafe {
            sift_rs_f2a_scpool_init_blk(
                &mut self.pool,
                sift_pg_base::pg::context(sift_host_current_mcxt()),
                limit,
                SIFT_SCOPE_SPILL_BLK,
                SIFT_SCOPE_SPILL_SLOTS,
            )
        }
    }
    pub(crate) unsafe fn close(&mut self) {
        sift_scpool_close(&mut self.pool)
    }
}
impl CScopeStorageFull {
    pub(crate) unsafe fn reserve_publication(&self, started: u64) -> bool {
        unsafe {
            !sift_pg_maint_step_active()
                || sift_pg_maint_step_can_reserve_since(
                    part_cost(&*self.summaries.cast::<sift_abi::HostRel>(), 1, true) + self.publication_cost,
                    true,
                    started,
                )
        }
    }

    pub(crate) unsafe fn publish_borrowed(
        &self,
        ord: i32,
        old: &SiftScopeMetaC,
        out: &mut CScopeObjectOutput,
        flags: u32,
        allow_borrow: bool,
        sref: &mut CSiftManifestScopeRef,
        summary: Option<&mut sift_pg_base::abi::sift_types::CSiftPartDesc>,
        started: u64,
    ) -> Result<bool, sift_host::SiftError> {
        unsafe {
            if sift_pg_maint_step_lock_waiter() {
                out.close();
                *sref = CSiftManifestScopeRef::default();
                return Ok(false);
            }
            let reader = old.chunk_reader.cast::<CScopeChunkReader>();
            let dirty = if !reader.is_null() && allow_borrow {
                Some(vec![false; usize::from((*reader).hdr.nchunks).max(1)])
            } else {
                None
            };
            *sref = self.write_object(
                ord,
                out,
                0,
                old.hdr.nkeys,
                flags,
                reader,
                dirty.as_ref().map_or(ptr::null(), Vec::as_ptr),
                false,
                summary.map_or(ptr::null_mut(), ptr::from_mut),
                started,
            )?;
            Ok(true)
        }
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_root_read_run(
    rel: Option<&HostRel>,
    pt: &sift_pg_col::host::types::CSiftPart,
    sec: &sift_abi::ffi::CSiftSecDirEntry,
    out: *mut *mut CScopeChunkExtent,
    cnt: &mut u32,
    bo: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = read_root_hdr(rel, pt, sec, out)?;
        *cnt = h.nextents;
        *bo = (size_of::<RootHdr>() as u32) + h.nextents * (size_of::<CScopeChunkExtent>() as u32);
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_extent_open_run(
    rel: &HostRel,
    ex_ptr: *const CScopeChunkExtent,
    out: *mut *mut sift_pg_col::host::types::CSiftPart,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (ex, mut p_ptr) = (&*ex_ptr, ptr::null_mut());
        sift_pg_part_open(Some(rel), ex.header_blk, ex.chunk_gen, 0, &mut p_ptr)?;
        let s = sift_pg_part_section(&*p_ptr, SEC_SCOPE_CHUNK);
        let p = &*p_ptr;
        if s.is_null() || { (*s).len } != ex.len || p.hdr().total_extents != ex.extent_count {
            return sift_pg_seg_corrupt(rel.as_ptr(), ex.chunk_gen, c"Invalid scope chunk extent.".as_ptr());
        }
        *out = p_ptr;
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_extent_read_run(
    r: &mut CScopeChunkReader,
    off: u64,
    dst: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let len = dst.len() as u64;
        let sl = ((off & !SIFT_SCOPE_EXTENT_BIT) >> 32) as u32;
        let (lc, part_gen) = (off as u32, (*r.part).hdr().part_gen);
        if sl >= r.nextents {
            return sift_pg_seg_corrupt(r.rel, part_gen, c"Scope extent read out of range.".as_ptr());
        }
        let ext = *r.extents.add(sl as usize);
        if ext.len == 0 || u64::from(lc) > ext.len || len > ext.len - u64::from(lc) {
            return sift_pg_seg_corrupt(r.rel, part_gen, c"Scope extent read out of range.".as_ptr());
        }
        let rd = &mut r.extent_readers[(sl as usize) % r.extent_readers.len()];
        if rd.part.is_null() || rd.slot != sl {
            if rd.cx.is_null() {
                crate::call_host_ptr(|err| {
                    sift_pg_mcxt_create(
                        sift_pg_base::pg::context(r.cx),
                        c"sift scope extent reader".as_ptr(),
                        false,
                        &mut rd.cx,
                        err,
                    )
                })?;
            } else {
                rd.part = ptr::null_mut();
                host_mcxt_reset(rd.cx)?;
            }
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(rd.cx);
            let ex_c = CScopeChunkExtent {
                chunk_gen: ext.chunk_gen,
                len: ext.len,
                header_blk: ext.header_blk,
                extent_count: ext.extent_count,
            };
            let st = sift_rs_f2b_scope_extent_open(&*r.rel, &ex_c, &mut rd.part);
            drop(_mcxt);
            st?;
            rd.slot = sl;
        }
        (*rd.part).read_uncached = r.verify;
        let sec = sift_pg_part_section(&*rd.part, SEC_SCOPE_CHUNK);
        sift_pg_part_read_sec_bytes(
            r.rel.cast::<sift_abi::HostRel>().as_ref(),
            rd.part,
            sec,
            u64::from(lc),
            len,
            dst.as_mut_ptr(),
        )
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_write_root_hdr_run(
    rel: &HostRel,
    ord: i32,
    old_ptr: &mut CScopeChunkReader,
    tr: *const CScopeChunkTreeHdr,
    hot: *const u8,
    gen_id: u64,
    nk: u32,
    out: &mut CSiftManifestScopeRef,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (old, tr_r) = (old_ptr, &*tr);
        let pfx_len = (old.root_prefix as usize) + (old.hdr.hot_hdr_off as usize);
        let mut im = vec![0u8; pfx_len + (tr_r.hot_hdr_len as usize)];
        sift_pg_part_read_sec_bytes(Some(rel), old.part, old.sec.cast(), 0, pfx_len as u64, im.as_mut_ptr().cast())?;
        let mut h = RootHdr::default();
        sift_pg_base::guard::copy_opt(im.as_ptr(), (&raw mut h).cast::<u8>(), size_of::<RootHdr>());
        h.crc = sift_rs_f2b_cow_root_crc(h.owner_gen, h.first_gen, old.extents, h.nextents);
        sift_pg_base::guard::copy_opt((&raw const h).cast::<u8>(), im.as_mut_ptr(), size_of::<RootHdr>());
        sift_pg_base::guard::copy_opt(
            old.extents.cast::<u8>(),
            im.as_mut_ptr().add(size_of::<RootHdr>()),
            (h.nextents as usize) * size_of::<CScopeChunkExtent>(),
        );
        sift_pg_base::guard::copy_opt(
            tr.cast::<u8>(),
            im.as_mut_ptr().add(old.root_prefix as usize),
            size_of::<CScopeChunkTreeHdr>(),
        );
        if tr_r.hot_hdr_len > 0 {
            sift_pg_base::guard::copy_opt(hot, im.as_mut_ptr().add(pfx_len), tr_r.hot_hdr_len as usize);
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
        sift_rs_f2b_write_sections(rel, ord, &raw const sec, 1, gen_id, nk, ptr::null_mut(), out)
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
    unsafe {
        let w = &mut *a.cast::<RhwArg>();
        crate::pg_try_fn(w.rel, || {
            sift_rs_f2b_write_root_header(
                &*w.rel,
                w.ord,
                &mut *w.r.cast(),
                w.hdr.cast(),
                w.hot,
                w.gen_id,
                w.nr,
                &mut w.upd,
            )
        });
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_move_chunk_run(
    rel: &HostRel,
    ord: i32,
    sl: u32,
    gen_id: u64,
    hdr: u32,
    cut: u32,
    to: *const c_void,
    nto: i32,
    rto: *const CSiftExtent,
    nrto: i32,
    app_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (cx, old) = match crate::scope::store::types::enter_temp_mcxt_vac(rel, c"sift scope chunk move".as_ptr()) {
            Ok(v) => v,
            Err(e) => return Err(e),
        };
        let mut m: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut op = false;
        let mut cons = false;
        let mut app = false;
        let mut refs = ptr::null_mut();
        let mut nrefs = 0i32;
        let mut status = sift_pg_manifest_read_scopes(rel, &mut refs, &mut nrefs);
        if status.is_ok() {
            let rto_sl = if nrto > 0 { sift_pg_base::guard::opt_slice(rto, nrto.max(0) as usize) } else { &[] };
            let rv: u64 = rto_sl.iter().map(|e| u64::from(e.nblocks)).sum();
            for &cur in opt_slice(refs, nrefs.max(0) as usize) {
                if i32::from(cur.scope_ord) != ord || (cur.flags & SIFT_SCOPEREF_ACTIVE) == 0 {
                    continue;
                }
                let mut pt_ptr = ptr::null_mut();
                status = sift_pg_part_open(Some(rel), cur.header_blk, cur.meta_gen, 0, &mut pt_ptr);
                if status.is_err() {
                    break;
                }
                status = super::super::ctree_open_rt::open_summary_part(
                    Some(rel),
                    crate::scope::store::ctree_open_rt::SummaryPart::Borrowed(&*pt_ptr),
                    &mut m,
                    SIFT_SMETA_OPEN_LAZY_TOPK,
                )
                .map(|opened| op = opened);
                if status.is_err() || !op {
                    break;
                }
                let r = &mut *m.chunk_reader.cast::<CScopeChunkReader>();
                if sl >= r.nextents {
                    break;
                }
                let pt = &*pt_ptr;
                let rb: u64 =
                    (0..(pt.hdr().total_extents as usize)).map(|j| u64::from((*pt.extents_ptr().add(j)).nblocks)).sum();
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
                status = sift_rs_f2b_scope_extent_open(rel, &ex_c, &mut ep);
                if status.is_err() {
                    break;
                }
                let mut mv = CSiftPartMove::default();
                status = sift_pg_part_move_tail(rel, ep, cut, to, nto, &mut mv);
                if status.is_err() {
                    break;
                }
                ex.header_blk = mv.header_blk;
                let mut np_ptr = ptr::null_mut();
                status = sift_pg_part_open(Some(rel), mv.header_blk, gen_id, 0, &mut np_ptr);
                if status.is_err() {
                    break;
                }
                ex.extent_count = (*np_ptr).hdr().total_extents;
                let mut hot = vec![0u8; r.hdr.hot_hdr_len as usize];
                status = ctree_packed_read(r, u64::from(r.hdr.hot_hdr_off), &mut hot);
                if status.is_err() {
                    break;
                }
                let mut new_gen = 0u64;
                status = sift_pg_manifest_new_gen(rel.as_ptr(), 1, &mut new_gen);
                if status.is_err() {
                    break;
                }
                let mut w = RhwArg {
                    rel: rel.as_ptr(),
                    ord,
                    r: core::ptr::from_mut(r).cast(),
                    hdr: (&raw const r.hdr).cast(),
                    hot: hot.as_ptr(),
                    gen_id: new_gen,
                    nr: pt.hdr().nrows as u32,
                    upd: CSiftManifestScopeRef::default(),
                };
                status = sift_pg_tail_write_preferred(rel.as_ptr(), rto, nrto, rhw_cb, (&raw mut w).cast());
                if status.is_err() {
                    break;
                }
                cons = true;
                let mut pblks = ptr::null_mut();
                let mut npblks = 0i32;
                status = sift_pg_part_blocks(pt_ptr, &mut npblks, &mut pblks);
                if status.is_err() {
                    break;
                }
                let mut rl = Vec::with_capacity((npblks.max(0) + mv.nfreed.max(0)) as usize);
                if npblks > 0 {
                    rl.extend_from_slice(sift_pg_base::guard::opt_slice(pblks, npblks.max(0) as usize));
                }
                if mv.nfreed > 0 {
                    rl.extend_from_slice(sift_pg_base::guard::opt_slice(mv.freed, mv.nfreed.max(0) as usize));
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
                );
                if status.is_err() {
                    break;
                }
                if !app {
                    let mut up_ptr = ptr::null_mut();
                    if sift_pg_part_open(Some(rel), w.upd.header_blk, w.upd.meta_gen, 0, &mut up_ptr) == Ok(()) {
                        let mut md = ptr::null_mut();
                        let mut nm = 0i32;
                        if sift_pg_part_blocks(up_ptr, &mut nm, &mut md) == Ok(()) {
                            let _ = sift_pg_fsm_release(rel.as_ptr(), md, nm, 0);
                        }
                    }
                    let _ = sift_pg_fsm_release(rel.as_ptr(), mv.made, mv.nmade, 0);
                }
                sift_f2s_unnamed_named(rel.as_ptr());
                break;
            }
        }
        drop(old);
        if op {
            let _ = sift_rs_f2a_scope_meta_close(&mut m);
        }
        sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
        sift_pg_horizon_vac_end(rel.as_ptr());
        status?;
        if !cons {
            if nto > 0 {
                sift_pg_fsm_release(rel.as_ptr(), to.cast(), nto, 0)?;
            }
            if nrto > 0 {
                sift_pg_fsm_release(rel.as_ptr(), rto, nrto, 0)?;
            }
        }
        *app_out = app;
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_part_blocks_run(
    rel: &HostRel,
    part_ptr: &sift_pg_col::host::types::CSiftPart,
    keep: *const sift_pg_col::host::types::CSiftPart,
    oo: bool,
    n_out: &mut i32,
    ext_out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !oo {
            let (mut xe, mut xn) = (ptr::null_mut(), 0i32);
            let handled = sift_pg_transform_part_blocks(rel, part_ptr, keep, &mut xe, &mut xn)?;
            if handled {
                *n_out = xn;
                *ext_out = xe.cast();
                return Ok(());
            }
        }
        let (mut blks, mut nb) = (ptr::null_mut(), 0i32);
        sift_pg_part_blocks(part_ptr, &mut nb, &mut blks)?;
        let sec = sift_pg_part_section(part_ptr, SEC_SCOPE_ROOT);
        if sec.is_null() {
            *n_out = nb;
            *ext_out = blks.cast();
            return Ok(());
        }

        let mut ex = ptr::null_mut();
        let h = read_root_hdr(Some(rel), part_ptr, &*sec, &mut ex)?;
        let (mut kp, mut nk) = (ptr::null_mut(), 0u32);
        if let Some(keep) = keep.as_ref()
            && let Some(ns) = sift_pg_part_section(keep, SEC_SCOPE_ROOT).as_ref()
        {
            let mut bo = 0u32;
            if let Err(e) = sift_rs_f2b_scope_root_read(Some(rel), keep, ns, &mut kp, &mut nk, &mut bo) {
                sift_host_free(ex);
                return Err(e);
            }
        }
        let part_gen = (*part_ptr).hdr().part_gen;
        let drop_idx = sift_rs_f2b_cow_unretained_extents(
            opt_slice(ex, h.nextents as usize),
            opt_slice(kp, nk as usize),
            oo,
            h.owner_gen,
            part_gen,
            h.first_gen,
        );
        let mut all = Vec::with_capacity(nb.max(0) as usize);
        if nb > 0 {
            all.extend_from_slice(sift_pg_base::guard::opt_slice(blks, nb.max(0) as usize));
        }
        let parent_cx = sift_host_current_mcxt();
        let mut cx = ptr::null_mut();
        let mut status = crate::call_host_ptr(|err| {
            sift_pg_mcxt_create(
                sift_pg_base::pg::context(parent_cx),
                c"sift scope extent blocks".as_ptr(),
                false,
                &mut cx,
                err,
            )
        });
        if status.is_ok() {
            for i in drop_idx {
                let idx = i as usize;
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                let (mut ep, mut dt, mut dnb) = (ptr::null_mut(), ptr::null_mut(), 0i32);
                status = sift_rs_f2b_scope_extent_open(rel, ex.add(idx), &mut ep);
                if status.is_ok() {
                    status = sift_pg_part_blocks(ep, &mut dnb, &mut dt);
                }
                drop(_mcxt);
                if status.is_err() {
                    break;
                }
                if dnb > 0 {
                    all.extend_from_slice(sift_pg_base::guard::opt_slice(dt, dnb.max(0) as usize));
                }
                status = host_mcxt_reset(cx);
                if status.is_err() {
                    break;
                }
            }
            sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
        }
        sift_host_free(ex);
        sift_pg_base::guard::free_opt(kp);
        status?;
        let out_bytes = all.len() * size_of::<CSiftExtent>();
        let out_ptr = crate::f2::scope::store::common::host_palloc(out_bytes.max(1), false)?.cast::<CSiftExtent>();
        sift_pg_base::guard::write_slice(out_ptr, all.as_ref());
        sift_host_free(blks);
        *n_out = all.len() as i32;
        *ext_out = out_ptr.cast();
        Ok(())
    }
}
