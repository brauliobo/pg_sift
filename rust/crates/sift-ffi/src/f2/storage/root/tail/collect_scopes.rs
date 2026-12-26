//! Scope holder collection for Format 2 tail rehoming.

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::tags::SiftSectionTag;
use sift_f2_wire::tail_plan::Extent;
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::pg_free;
use crate::f2d_storage_ffi::abi_structs::CSiftPart;
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::xform_ops_ffi::sift_f2_pg_xform_root_free;
use crate::f2d_storage_ffi::xform_root_cache_ffi::CSiftTransformRootView;
use crate::guard::opt_slice;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset};

use super::prims::{
    CTail, CTailItem, SIFT_SCOPE_LINEAGE_ORD, SIFT_SCOPEREF_HELD, SIFT_SCOPEREF_LINEAGE,
    SIFT_SCOPEREF_LIVE, TAIL_SCOPE, TAIL_SCOPE_CHUNK, sift_f2s3_chk_mcxt_create_try,
    sift_f2s3_chk_mcxt_switch, sift_f2s3_tail_mf_scopes_try, sift_f2s3_tail_scope_extent_open_try,
    sift_f2s3_tail_scope_root_read_try, sift_f2s3_tail_xform_root_try,
};

const SEC_SCOPE_ROOT: u16 = SiftSectionTag::SecScopeRoot as u16;
const SEC_TRANSFORM_EVENT: u16 = SiftSectionTag::SecTransformEvent as u16;

use super::collect::{
    admit_holder, inline_extents_of, movable_part, part_blocks_try, part_open_try, tail_add,
};

pub(super) unsafe fn add_scopes(
    rel: *mut c_void,
    t: &mut CTail,
    high_water: u32,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut nrefs: c_int = 0;
    let mut refs_ptr = ptr::null_mut();
    // SAFETY: `sift_f2s3_tail_mf_scopes_try` uses `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2s3_tail_mf_scopes_try(rel, high_water, &mut nrefs, &mut refs_ptr, &mut eb)
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let res = (|| -> Result<(), SiftError> {
        let nr = usize::try_from(nrefs).unwrap_or(0);
        // SAFETY: `refs_ptr` holds `nr` scope refs.
        let refs = unsafe { opt_slice(refs_ptr, nr) };
        let start_i = if t.resume.is_null() {
            0
        } else {
            // SAFETY: `t.resume` is live.
            usize::try_from(unsafe { (*t.resume).scope }).unwrap_or(0)
        };
        for (i, sref) in refs.iter().enumerate().skip(start_i) {
            let resuming = !t.resume.is_null();
            if resuming {
                // SAFETY: `t.resume` is live.
                let r = unsafe { &mut *t.resume };
                r.scope = i as c_int;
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
            // SAFETY: switches into `t.scan` to open scope part.
            let old = unsafe { sift_f2s3_chk_mcxt_switch(t.scan) };
            let open_res =
                (|| -> Result<(*mut CSiftPart, *mut Extent, usize, *const c_void), SiftError> {
                    let part = unsafe { part_open_try(rel, sref.header_blk, sref.meta_gen, 0)? };
                    let (ext, n) = if resuming {
                        (ptr::null_mut(), 0)
                    } else {
                        unsafe { part_blocks_try(part)? }
                    };
                    // SAFETY: `sift_part_section` is non-throwing Rust.
                    let root = unsafe { sift_part_section(part.cast(), SEC_SCOPE_ROOT) };
                    Ok((part, ext, n, root.cast()))
                })();
            // SAFETY: restores caller context.
            unsafe { sift_f2s3_chk_mcxt_switch(old) };
            let (part, ext, n, root) = open_res?;
            // SAFETY: `part` is open in `t.scan`.
            let pr = unsafe { &*part };
            let mut item = CTailItem {
                scope_ord: c_int::from(sref.scope_ord),
                generation: sref.meta_gen,
                scope_header: sref.header_blk,
                inline_extents: inline_extents_of(pr),
                ..CTailItem::default()
            };
            let need_scope_holder = if resuming {
                // SAFETY: `t.resume` is live.
                unsafe { (*t.resume).chunk == 0 }
            } else {
                true
            };
            if need_scope_holder {
                if unsafe { !admit_holder(t, part, 0) } {
                    // SAFETY: `t.resume` is non-null whenever `admit_holder` returns false.
                    unsafe { (*t.resume).scope = i as c_int };
                    break;
                }
                // SAFETY: `part` and `ext` are valid.
                let mv = unsafe { movable_part(t, part) };
                unsafe { tail_add(rel, t, TAIL_SCOPE, item, ext, n, mv)? };
            }
            if (sref.flags & SIFT_SCOPEREF_LINEAGE) != 0 {
                if !resuming
                    && unsafe { !sift_part_section(part.cast(), SEC_TRANSFORM_EVENT).is_null() }
                {
                    // SAFETY: switches into `t.scan`.
                    let old2 = unsafe { sift_f2s3_chk_mcxt_switch(t.scan) };
                    let xres = (|| -> Result<(), SiftError> {
                        // SAFETY: `CSiftTransformRootView` is POD.
                        let mut rv: CSiftTransformRootView = unsafe { zeroed() };
                        let mut ok = false;
                        // SAFETY: `sift_f2s3_tail_xform_root_try` uses `SIFT_HOST_TRY`.
                        let st = unsafe {
                            sift_f2s3_tail_xform_root_try(rel, part, &mut rv, &mut ok, &mut eb)
                        };
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &eb));
                        }
                        if ok {
                            let lres = (|| -> Result<(), SiftError> {
                                let ndir = rv.dir_hdr.ndir;
                                for j in 0..ndir {
                                    // SAFETY: `j < ndir` in `rv.dir`.
                                    let de = unsafe { *rv.dir.add(j as usize) };
                                    let ep = unsafe {
                                        part_open_try(rel, de.header_blk, de.event_gen, 0)?
                                    };
                                    let (cext, cn) = unsafe { part_blocks_try(ep)? };
                                    let mut ci = item;
                                    ci.scope_ord = c_int::from(SIFT_SCOPE_LINEAGE_ORD);
                                    ci.scope_slot = j;
                                    ci.generation = de.event_gen;
                                    ci.scope_header = de.header_blk;
                                    // SAFETY: `ep` is valid.
                                    ci.inline_extents = inline_extents_of(unsafe { &*ep });
                                    let mv = unsafe { movable_part(t, ep) };
                                    unsafe {
                                        tail_add(rel, t, TAIL_SCOPE_CHUNK, ci, cext, cn, mv)?
                                    };
                                }
                                Ok(())
                            })();
                            // SAFETY: frees transform root view.
                            unsafe { sift_f2_pg_xform_root_free(&mut rv) };
                            lres?;
                        }
                        Ok(())
                    })();
                    // SAFETY: restores caller context.
                    unsafe { sift_f2s3_chk_mcxt_switch(old2) };
                    xres?;
                }
            } else if !root.is_null() {
                // SAFETY: switches into `t.scan`.
                let old2 = unsafe { sift_f2s3_chk_mcxt_switch(t.scan) };
                let mut chunks_ptr = ptr::null_mut();
                let mut count = 0u32;
                // SAFETY: `sift_f2s3_tail_scope_root_read_try` uses `SIFT_HOST_TRY`.
                let st = unsafe {
                    sift_f2s3_tail_scope_root_read_try(
                        rel,
                        part,
                        root,
                        &mut chunks_ptr,
                        &mut count,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    // SAFETY: restores caller context before returning error.
                    unsafe { sift_f2s3_chk_mcxt_switch(old2) };
                    return Err(err_from_buf(st, &eb));
                }
                let nexts = pr.hdr.total_extents as usize;
                // SAFETY: `pr.extents` holds `nexts` extents.
                for ex in unsafe { opt_slice(pr.extents, nexts) } {
                    item.scope_root_blocks += u64::from(ex.nblocks);
                }
                let start_j = if resuming {
                    // SAFETY: `t.resume` is live.
                    let ch = unsafe { (*t.resume).chunk };
                    ch.saturating_sub(1)
                } else {
                    0
                };
                // SAFETY: `chunks_ptr` holds `count` entries.
                let chunks = unsafe { opt_slice(chunks_ptr, count as usize) };
                for j in start_j..count {
                    let ce = &chunks[j as usize];
                    if ce.len == 0 {
                        continue;
                    }
                    let mut tmp_cx = ptr::null_mut();
                    // SAFETY: creates scratch context under `t.scan`.
                    let st = unsafe {
                        sift_f2s3_chk_mcxt_create_try(
                            c"sift tail scope chunk".as_ptr(),
                            &mut tmp_cx,
                            &mut eb,
                        )
                    };
                    if st != SiftStatus::Ok {
                        unsafe { sift_f2s3_chk_mcxt_switch(old2) };
                        return Err(err_from_buf(st, &eb));
                    }
                    // SAFETY: switches into `tmp_cx`.
                    unsafe { sift_f2s3_chk_mcxt_switch(tmp_cx) };
                    let at_limit = resuming && t.n == unsafe { (*t.resume).limit };
                    let mut chunk = ptr::null_mut();
                    if !at_limit {
                        let st = unsafe {
                            sift_f2s3_tail_scope_extent_open_try(rel, ce, &mut chunk, &mut eb)
                        };
                        if st != SiftStatus::Ok {
                            unsafe {
                                sift_f2s3_chk_mcxt_switch(old2);
                                pg_mcxt_delete(tmp_cx);
                            }
                            return Err(err_from_buf(st, &eb));
                        }
                    }
                    let extra =
                        item.scope_root_blocks + 1 + u64::try_from(pr.nextlist_pages).unwrap_or(0);
                    if unsafe { !admit_holder(t, chunk, extra) } {
                        // SAFETY: `t.resume` is non-null whenever `admit_holder` returns false.
                        unsafe {
                            (*t.resume).scope = i as c_int;
                            (*t.resume).chunk = j + 1;
                            sift_f2s3_chk_mcxt_switch(old2);
                            pg_mcxt_delete(tmp_cx);
                        }
                        return Ok(());
                    }
                    let (cext, cn) = if resuming {
                        (ptr::null_mut(), 0)
                    } else {
                        match unsafe { part_blocks_try(chunk) } {
                            Ok(v) => v,
                            Err(err) => {
                                unsafe {
                                    sift_f2s3_chk_mcxt_switch(old2);
                                    pg_mcxt_delete(tmp_cx);
                                }
                                return Err(err);
                            }
                        }
                    };
                    let mut ci = item;
                    ci.generation = ce.chunk_gen;
                    // SAFETY: `chunk` is valid because `!at_limit` and admitted.
                    ci.scope_header = unsafe { (*chunk).header_blk };
                    ci.scope_slot = j;
                    // SAFETY: `chunk` is valid.
                    ci.inline_extents = inline_extents_of(unsafe { &*chunk });
                    let mv = unsafe { movable_part(t, chunk) };
                    let add_res = unsafe { tail_add(rel, t, TAIL_SCOPE_CHUNK, ci, cext, cn, mv) };
                    // SAFETY: restores `t.scan` and deletes `tmp_cx`.
                    unsafe {
                        sift_f2s3_chk_mcxt_switch(t.scan);
                        pg_mcxt_delete(tmp_cx);
                    }
                    add_res?;
                }
                // SAFETY: restores caller context.
                unsafe { sift_f2s3_chk_mcxt_switch(old2) };
            }
            if resuming {
                // SAFETY: `t.resume` is live.
                unsafe { (*t.resume).chunk = 0 };
            }
            // SAFETY: resets `t.scan`.
            unsafe { pg_mcxt_reset(t.scan) };
        }
        Ok(())
    })();
    if !refs_ptr.is_null() {
        // SAFETY: frees PG-allocated scope refs array.
        unsafe { pg_free(refs_ptr.cast()) };
    }
    res
}
