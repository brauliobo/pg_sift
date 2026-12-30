use super::collect::{
    admit_holder, inline_extents_of, movable_part, part_blocks_try, part_open_try, tail_add,
};
use super::prims::{
    CTail, CTailItem, SIFT_SCOPE_LINEAGE_ORD, SIFT_SCOPEREF_HELD, SIFT_SCOPEREF_LINEAGE,
    SIFT_SCOPEREF_LIVE, TAIL_SCOPE, TAIL_SCOPE_CHUNK, sift_f2s3_chk_mcxt_create_try,
    sift_f2s3_chk_mcxt_switch, sift_f2s3_tail_mf_scopes_try, sift_f2s3_tail_scope_extent_open_try,
    sift_f2s3_tail_scope_root_read_try, sift_f2s3_tail_xform_root_try,
};
use crate::f2::consts::{SEC_SCOPE_ROOT, SEC_TRANSFORM_EVENT};
use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::structs::CSiftPart;
use crate::f2::storage::common::{err_from_buf, pg_mcxt_delete, pg_mcxt_reset};
use crate::f2::storage::compact::xform::ops::sift_f2_pg_xform_root_free;
use crate::f2::storage::compact::xform::root_cache::CSiftTransformRootView;
use crate::f2::storage::part::base::read::sift_part_section;
use crate::guard::opt_slice;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::tail_plan::Extent;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
pub(super) unsafe fn add_scopes(
    rel: *mut HostRel,
    t: &mut CTail,
    high_water: u32,
) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut nrefs: c_int = 0;
        let mut refs_ptr = ptr::null_mut();
        sift_f2s3_tail_mf_scopes_try(rel, high_water, &mut nrefs, &mut refs_ptr)?;
        let res = (|| -> Result<(), SiftError> {
            let nr = usize::try_from(nrefs).unwrap_or(0);
            let refs = opt_slice(refs_ptr, nr);
            let start_i = if t.resume.is_null() {
                0
            } else {
                usize::try_from((*t.resume).scope).unwrap_or(0)
            };
            for (i, sref) in refs.iter().enumerate().skip(start_i) {
                let resuming = !t.resume.is_null();
                if resuming {
                    let r = &mut *t.resume;
                    r.scope = i as i32;
                    if t.n >= r.limit {
                        break;
                    }
                    r.scope += 1;
                }
                let mask = if resuming {
                    SIFT_SCOPEREF_HELD
                } else {
                    SIFT_SCOPEREF_LIVE
                };
                if (sref.flags & mask) == 0 || sref.header_blk == INVALID_BLOCK_NUMBER {
                    continue;
                }
                let old = sift_f2s3_chk_mcxt_switch(t.scan);
                let open_res =
                (|| -> Result<(*mut CSiftPart, *mut Extent, usize, *const c_void), SiftError> {
                    let part =  part_open_try(rel, sref.header_blk, sref.meta_gen, 0)? ;
                    let (ext, n) = if resuming {
                        (ptr::null_mut(), 0)
                    } else {
                         part_blocks_try(part)?
                    };
                    let root =  sift_part_section(part, SEC_SCOPE_ROOT) ;
                    Ok((part, ext, n, root.cast()))
                })();
                sift_f2s3_chk_mcxt_switch(old);
                let (part, ext, n, root) = open_res?;
                let pr = &*part;
                let mut item = CTailItem {
                    scope_ord: c_int::from(sref.scope_ord),
                    generation: sref.meta_gen,
                    scope_header: sref.header_blk,
                    inline_extents: inline_extents_of(pr),
                    ..CTailItem::default()
                };
                let need_scope_holder = if resuming {
                    (*t.resume).chunk == 0
                } else {
                    true
                };
                if need_scope_holder {
                    if !admit_holder(t, part, 0) {
                        (*t.resume).scope = i as i32;
                        break;
                    }
                    let mv = movable_part(t, part);
                    tail_add(rel, t, TAIL_SCOPE, item, ext, n, mv)?;
                }
                if (sref.flags & SIFT_SCOPEREF_LINEAGE) != 0 {
                    if !sift_part_section(part, SEC_TRANSFORM_EVENT).is_null() {
                        let old2 = sift_f2s3_chk_mcxt_switch(t.scan);
                        let mut paused = false;
                        let xres = (|| -> Result<(), SiftError> {
                            let mut rv: CSiftTransformRootView = FromZeros::new_zeroed();
                            let mut ok = false;
                            sift_f2s3_tail_xform_root_try(rel, part, &mut rv, &mut ok)?;
                            if ok {
                                let lres = (|| -> Result<(), SiftError> {
                                    let ndir = rv.dir_hdr.ndir;
                                    let start_j = if resuming {
                                        (*t.resume).chunk.saturating_sub(1)
                                    } else {
                                        0
                                    };
                                    let extra =
                                        1 + u64::try_from(pr.nextlist_pages).unwrap_or(0);
                                    for j in start_j..ndir {
                                        let at_limit = resuming && t.n == (*t.resume).limit;
                                        let de = *rv.dir.add(j as usize);
                                        let ep = if at_limit {
                                            ptr::null_mut()
                                        } else {
                                            part_open_try(rel, de.header_blk, de.event_gen, 0)?
                                        };
                                        if !admit_holder(t, ep, extra) {
                                            (*t.resume).scope = i as i32;
                                            (*t.resume).chunk = j + 1;
                                            paused = true;
                                            return Ok(());
                                        }
                                        let (cext, cn) = if resuming {
                                            (ptr::null_mut(), 0)
                                        } else {
                                            part_blocks_try(ep)?
                                        };
                                        let mut ci = item;
                                        ci.scope_ord = c_int::from(SIFT_SCOPE_LINEAGE_ORD);
                                        ci.scope_slot = j;
                                        ci.generation = de.event_gen;
                                        ci.scope_header = de.header_blk;
                                        ci.inline_extents = inline_extents_of(&*ep);
                                        let mv = movable_part(t, ep);
                                        tail_add(rel, t, TAIL_SCOPE_CHUNK, ci, cext, cn, mv)?;
                                    }
                                    Ok(())
                                })();
                                sift_f2_pg_xform_root_free(&mut rv);
                                lres?;
                            }
                            Ok(())
                        })();
                        sift_f2s3_chk_mcxt_switch(old2);
                        xres?;
                        if paused {
                            return Ok(());
                        }
                    }
                } else if !root.is_null() {
                    let old2 = sift_f2s3_chk_mcxt_switch(t.scan);
                    let (mut chunks_ptr, mut count) = (ptr::null_mut(), 0u32);
                    let st = sift_f2s3_tail_scope_root_read_try(
                        rel,
                        part,
                        root.cast(),
                        &mut chunks_ptr,
                        &mut count,
                        &mut eb,
                    );
                    if st != SiftStatus::Ok {
                        sift_f2s3_chk_mcxt_switch(old2);
                        return Err(err_from_buf(st, &eb));
                    }
                    let nexts = pr.hdr.total_extents as usize;
                    for ex in opt_slice(pr.extents, nexts) {
                        item.scope_root_blocks += u64::from(ex.nblocks);
                    }
                    let start_j = if resuming {
                        let ch = (*t.resume).chunk;
                        ch.saturating_sub(1)
                    } else {
                        0
                    };
                    let chunks = opt_slice(chunks_ptr, count as usize);
                    for j in start_j..count {
                        let ce = &chunks[j as usize];
                        if ce.len == 0 {
                            continue;
                        }
                        let mut tmp_cx = ptr::null_mut();
                        let st = sift_f2s3_chk_mcxt_create_try(
                            c"sift tail scope chunk".as_ptr(),
                            &mut tmp_cx,
                            &mut eb,
                        );
                        if st != SiftStatus::Ok {
                            sift_f2s3_chk_mcxt_switch(old2);
                            return Err(err_from_buf(st, &eb));
                        }
                        sift_f2s3_chk_mcxt_switch(tmp_cx);
                        let at_limit = resuming && t.n == (*t.resume).limit;
                        let mut chunk = ptr::null_mut();
                        if !at_limit {
                            let st =
                                sift_f2s3_tail_scope_extent_open_try(rel, ce, &mut chunk, &mut eb);
                            if st != SiftStatus::Ok {
                                sift_f2s3_chk_mcxt_switch(old2);
                                pg_mcxt_delete(tmp_cx);
                                return Err(err_from_buf(st, &eb));
                            }
                        }
                        let extra = item.scope_root_blocks
                            + 1
                            + u64::try_from(pr.nextlist_pages).unwrap_or(0);
                        if !admit_holder(t, chunk, extra) {
                            (*t.resume).scope = i as i32;
                            (*t.resume).chunk = j + 1;
                            sift_f2s3_chk_mcxt_switch(old2);
                            pg_mcxt_delete(tmp_cx);
                            return Ok(());
                        }
                        let (cext, cn) = if resuming {
                            (ptr::null_mut(), 0)
                        } else {
                            match part_blocks_try(chunk) {
                                Ok(v) => v,
                                Err(err) => {
                                    sift_f2s3_chk_mcxt_switch(old2);
                                    pg_mcxt_delete(tmp_cx);
                                    return Err(err);
                                }
                            }
                        };
                        let mut ci = item;
                        ci.generation = ce.chunk_gen;
                        ci.scope_header = (*chunk).header_blk;
                        ci.scope_slot = j;
                        ci.inline_extents = inline_extents_of(&*chunk);
                        let mv = movable_part(t, chunk);
                        let add_res = tail_add(rel, t, TAIL_SCOPE_CHUNK, ci, cext, cn, mv);
                        sift_f2s3_chk_mcxt_switch(t.scan);
                        pg_mcxt_delete(tmp_cx);
                        add_res?;
                    }
                    sift_f2s3_chk_mcxt_switch(old2);
                }
                if resuming {
                    (*t.resume).chunk = 0;
                }
                pg_mcxt_reset(t.scan);
            }
            Ok(())
        })();
        if !refs_ptr.is_null() {
            pg_free(refs_ptr);
        }
        res
    }
}
