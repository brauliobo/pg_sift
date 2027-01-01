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
    CScopeChunkExtent, root_crc, sift_rs_f2b_scope_extent_open, sift_rs_f2b_write_root_header,
};
use crate::scope::store::hooks_exec2::sift_rs_f2b_cow_unretained_extents;
use crate::scope::store::pack_open::CSiftManifestScopeRef;
use crate::scope::store::pg_leaf::{
    ctree_packed_read, sift_host_current_mcxt, sift_pg_manifest_new_gen, sift_pg_mcxt_create, sift_pg_part_open,
    sift_pg_part_read_sec_bytes, sift_pg_part_section, sift_pg_seg_corrupt,
};
use crate::scope::store::storage_rt::write_sections;
use crate::scope::store::types::{
    CScopeObjectOutput, CScopeStorageFull, CSecInput, CSiftExtent, move_part_tail, sift_pg_fsm_release,
    sift_pg_horizon_vac_end, sift_pg_maint_step_active, sift_pg_maint_step_can_reserve_since,
    sift_pg_maint_step_lock_waiter, sift_pg_manifest_commit_scopes, sift_pg_manifest_read_scopes,
    sift_pg_mem_budget_maint, sift_pg_part_blocks, sift_pg_tail_write_preferred,
};
use crate::scope::store::unnamed::mark_published;
use crate::scope::store::unnamed::mark_unpublished;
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
                summary,
                started,
            )?;
            Ok(true)
        }
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_extent_open_run(
    rel: &HostRel,
    ex: &CScopeChunkExtent,
) -> Result<ptr::NonNull<sift_pg_col::host::types::CSiftPart>, sift_host::SiftError> {
    unsafe {
        let part = sift_pg_part_open(rel, ex.header_blk, ex.chunk_gen)?;
        let p = part.as_ref();
        let sec = sift_pg_part_section(p, SEC_SCOPE_CHUNK).as_ref();
        if sec.is_none_or(|s| s.len != ex.len) || p.hdr().total_extents != ex.extent_count {
            sift_pg_seg_corrupt(rel.as_ptr(), ex.chunk_gen, c"Invalid scope chunk extent.".as_ptr())?;
            return Err(sift_host::SiftError::invariant("invalid chunk extent was accepted"));
        }
        Ok(part)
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
            rd.part = sift_rs_f2b_scope_extent_open(&*r.rel, &ext)?.as_ptr();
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
        h.crc = root_crc(h.owner_gen, h.first_gen, opt_slice(old.extents, h.nextents as usize));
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
        write_sections(rel, ord, core::slice::from_ref(&sec), gen_id, nk, None, out)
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
pub(crate) unsafe fn move_chunk(
    rel: &HostRel,
    ord: i32,
    sl: u32,
    gen_id: u64,
    hdr: u32,
    cut: u32,
    to: &[CSiftExtent],
    rto: &[CSiftExtent],
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (cx, old) = crate::scope::store::types::enter_temp_mcxt_vac(rel, c"sift scope chunk move".as_ptr())?;
        let mut m: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut op = false;
        let mut cons = false;
        let mut app = false;
        let status = (|| -> Result<(), sift_host::SiftError> {
            let refs = sift_pg_manifest_read_scopes(rel, None)?;
            let rv: u64 = rto.iter().map(|e| u64::from(e.nblocks)).sum();
            for cur in refs {
                if i32::from(cur.scope_ord) != ord || (cur.flags & SIFT_SCOPEREF_ACTIVE) == 0 {
                    continue;
                }
                let pt = sift_pg_part_open(rel, cur.header_blk, cur.meta_gen)?;
                let pt = pt.as_ref();
                op = super::super::ctree_open_rt::open_summary_part(
                    rel,
                    crate::scope::store::ctree_open_rt::SummaryPart::Borrowed(pt),
                    &mut m,
                    SIFT_SMETA_OPEN_LAZY_TOPK,
                )?;
                if !op {
                    break;
                }
                let r = &mut *m.chunk_reader.cast::<CScopeChunkReader>();
                if sl >= r.nextents {
                    break;
                }

                let rb: u64 =
                    (0..(pt.hdr().total_extents as usize)).map(|j| u64::from((*pt.extents_ptr().add(j)).nblocks)).sum();
                let ex = &mut *r.extents.add(sl as usize);
                if ex.chunk_gen != gen_id || ex.header_blk != hdr || rb != rv {
                    break;
                }
                mark_unpublished(rel)?;
                let ep = sift_rs_f2b_scope_extent_open(rel, ex)?;
                let mv = move_part_tail(rel, ep.as_ref(), cut, to, None)?;
                ex.header_blk = mv.header_blk;
                ex.extent_count = sift_pg_part_open(rel, mv.header_blk, gen_id)?.as_ref().hdr().total_extents;
                let mut hot = vec![0u8; r.hdr.hot_hdr_len as usize];
                ctree_packed_read(r, u64::from(r.hdr.hot_hdr_off), &mut hot)?;
                let mut new_gen = 0u64;
                sift_pg_manifest_new_gen(rel.as_ptr(), 1, &mut new_gen)?;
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
                sift_pg_tail_write_preferred(
                    rel.as_ptr(),
                    rto.as_ptr(),
                    rto.len() as i32,
                    rhw_cb,
                    (&raw mut w).cast(),
                )?;
                cons = true;
                let mut rl = sift_pg_part_blocks(pt)?;
                rl.extend_from_slice(opt_slice(mv.freed, mv.nfreed as usize));
                sift_pg_manifest_commit_scopes(
                    rel,
                    core::slice::from_mut(&mut w.upd),
                    Some(core::slice::from_ref(&cur)),
                    &rl,
                    Some(&mut app),
                    None,
                )?;
                if !app {
                    if let Ok(up_ptr) = sift_pg_part_open(rel, w.upd.header_blk, w.upd.meta_gen) {
                        if let Ok(blocks) = sift_pg_part_blocks(up_ptr.as_ref()) {
                            let _ = sift_pg_fsm_release(rel, &blocks, 0);
                        }
                    }
                    let _ = sift_pg_fsm_release(rel, opt_slice(mv.made, mv.nmade as usize), 0);
                }
                mark_published(rel);
                break;
            }
            Ok(())
        })();
        drop(old);
        if op {
            let _ = sift_rs_f2a_scope_meta_close(&mut m);
        }
        sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
        sift_pg_horizon_vac_end(rel.as_ptr());
        status?;
        if !cons {
            for extents in [to, rto] {
                if !extents.is_empty() {
                    sift_pg_fsm_release(rel, extents, 0)?;
                }
            }
        }
        Ok(app)
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_part_blocks_run(
    rel: &HostRel,
    part_ptr: &sift_pg_col::host::types::CSiftPart,
    keep: Option<&sift_pg_col::host::types::CSiftPart>,
    oo: bool,
) -> Result<Vec<CSiftExtent>, sift_host::SiftError> {
    unsafe {
        if !oo
            && let Some(blocks) = crate::host::sift_transform_part_blocks(
                rel,
                sift_pg_col::host::types::OpenPart::borrow(part_ptr)?.into(),
                keep.map(|p| sift_pg_col::host::types::OpenPart::borrow(p).map(Into::into)).transpose()?,
            )?
        {
            return Ok(blocks);
        }
        let mut all = sift_pg_part_blocks(part_ptr)?;
        let Some(sec) = sift_pg_part_section(part_ptr, SEC_SCOPE_ROOT).as_ref() else {
            return Ok(all);
        };
        let root = read_root_hdr(Some(rel), part_ptr, sec)?;
        let h = &root.hdr;
        let kept = if let Some(keep) = keep
            && let Some(sec) = sift_pg_part_section(keep, SEC_SCOPE_ROOT).as_ref()
        {
            Some(read_root_hdr(Some(rel), keep, sec)?)
        } else {
            None
        };
        let part_gen = part_ptr.hdr().part_gen;
        let drop_idx = sift_rs_f2b_cow_unretained_extents(
            &root.extents,
            kept.as_ref().map_or(&[], |k| &k.extents[..]),
            oo,
            h.owner_gen,
            part_gen,
            h.first_gen,
        );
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
                status = sift_rs_f2b_scope_extent_open(rel, &root.extents[idx])
                    .and_then(|part| sift_pg_part_blocks(part.as_ref()))
                    .map(|blocks| all.extend(blocks));
                drop(_mcxt);
                if status.is_err() {
                    break;
                }
                status = host_mcxt_reset(cx);
                if status.is_err() {
                    break;
                }
            }
            sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
        }

        status?;
        Ok(all)
    }
}
